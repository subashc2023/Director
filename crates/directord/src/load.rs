//! What the server carries, as one `load` line at `info` once a minute: turns running and waiting
//! for a slot, event streams open, machines linked, requests by status class, and how long calls
//! waited for the database's writer and reads for a read connection (`Db::read`). On a server,
//! `journalctl -u directord | grep load`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::http::StatusCode;

use crate::chat::Chat;
use crate::db::Db;
use crate::machines::Machines;

/// How often the line is logged.
const EVERY: Duration = Duration::from_secs(60);

/// Requests answered since the last line, by status class, 1xx to 5xx (a machine's link is a
/// 101).
#[derive(Default)]
pub struct Requests([AtomicU64; 5]);

impl Requests {
    pub fn count(&self, status: StatusCode) {
        // A status outside 100 to 599 isn't sent by anything here; it counts with its nearest.
        let class = usize::from(status.as_u16() / 100).clamp(1, 5) - 1;
        self.0[class].fetch_add(1, Ordering::Relaxed);
    }

    /// The counts since the last `take`, which starts them again.
    pub fn take(&self) -> [u64; 5] {
        std::array::from_fn(|class| self.0[class].swap(0, Ordering::Relaxed))
    }
}

/// What the line reads its numbers from.
pub struct Sources {
    pub db: Db,
    pub chat: Arc<Chat>,
    pub machines: Arc<Machines>,
    pub requests: Arc<Requests>,
}

/// Logs the line every `EVERY`, from a minute after it starts, for as long as it runs: the
/// process's end stops it.
pub async fn every_minute(sources: Sources) {
    let mut ticks = tokio::time::interval(EVERY);
    // The first tick is at once.
    ticks.tick().await;
    loop {
        ticks.tick().await;
        log(&sources);
    }
}

/// Logs the line, and starts the counts of requests and waits again.
fn log(sources: &Sources) {
    let (turns_running, turns_waiting) = sources.chat.turns_now();
    let [informational, ok, redirected, refused, failed] = sources.requests.take();
    let waits = sources.db.take_waits();
    let read_waits = sources.db.take_read_waits();
    tracing::info!(
        turns_running,
        turns_waiting,
        streams = sources.chat.streams_open(),
        machines = sources.machines.linked(),
        requests_1xx = informational,
        requests_2xx = ok,
        requests_3xx = redirected,
        requests_4xx = refused,
        requests_5xx = failed,
        db_calls = waits.calls(),
        db_wait_p50_ms = %at_most(waits.percentile(50)),
        db_wait_p99_ms = %at_most(waits.percentile(99)),
        db_read_calls = read_waits.calls(),
        db_read_wait_p50_ms = %at_most(read_waits.percentile(50)),
        db_read_wait_p99_ms = %at_most(read_waits.percentile(99)),
        "load"
    );
}

/// A wait's bucket bound as the line shows it: `-` without calls, `>1000` over a second.
fn at_most(ms: Option<f64>) -> String {
    match ms {
        None => "-".to_owned(),
        Some(ms) if ms.is_infinite() => ">1000".to_owned(),
        Some(ms) => ms.to_string(),
    }
}

/// Test support: the log lines `f` writes, without colors, as `fmt` writes them.
#[cfg(test)]
pub mod capture {
    use std::cell::RefCell;
    use std::io::Write;
    use std::sync::Once;

    thread_local! {
        /// What is logged on this thread while `logs` runs on it.
        static LINES: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
    }

    /// Writes to this thread's `LINES` while `logs` runs on it, and nowhere otherwise.
    struct ThisThread;

    impl Write for ThisThread {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            LINES.with_borrow_mut(|lines| {
                if let Some(lines) = lines {
                    lines.extend_from_slice(bytes);
                }
            });
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Runs `f` and returns what is logged at `info` and above on this thread meanwhile. A
    /// current-thread runtime's tasks log here too.
    ///
    /// The subscriber is the test binary's global one, set once, not one per call on this thread
    /// (`set_default`). With a single dispatcher alive, tracing works out a line's interest from
    /// the dispatcher of the thread that first logs it, and caches it for every thread: a line
    /// another test logged first, with no subscriber, would never be logged here.
    pub async fn logs<F: Future>(f: F) -> (F::Output, String) {
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::INFO)
                .with_ansi(false)
                .with_writer(|| ThisThread)
                .finish();
            tracing::subscriber::set_global_default(subscriber)
                .expect("no test sets another global subscriber");
        });
        // Every time, not once: a line first logged by another test's thread while the subscriber
        // was being set can store "no interest" after setting it rebuilt the cache (tracing-core
        // works a callsite's interest out, then stores it, unlocked), and would never be logged
        // again. Rebuilt now, with the subscriber surely set, every line asks it afresh.
        tracing::callsite::rebuild_interest_cache();
        LINES.set(Some(Vec::new()));
        let output = f.await;
        let lines = LINES.take().expect("set before `f` ran");
        (output, String::from_utf8(lines).unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inference::Inference;
    use crate::keys::Keys;
    use crate::openrouter::OpenRouter;
    use crate::pricing::PriceBook;

    /// The line's sources on an empty in-memory server: no turns, streams or machines.
    fn idle_server() -> Sources {
        let db = Db::open_in_memory().unwrap();
        let keys = Keys::detached(&[]);
        // Nothing is called: every provider is at an address nothing listens on.
        let openrouter = Arc::new(
            OpenRouter::new(
                "http://127.0.0.1:9/api/v1".parse().unwrap(),
                Arc::clone(&keys),
            )
            .unwrap(),
        );
        let machines = Arc::new(Machines::new(db.clone(), None));
        let inference = Arc::new(Inference::new(
            keys,
            PriceBook::new(Arc::clone(&openrouter)),
            "vendor/model".to_owned(),
            Arc::clone(&machines),
            |_| Some("http://127.0.0.1:9".parse().unwrap()),
        ));
        Sources {
            chat: Arc::new(Chat::new(
                db.clone(),
                inference,
                Arc::clone(&machines),
                Arc::new(crate::files::FileStore::scratch()),
                crate::chat::TurnSlots::DEFAULT,
                crate::storage::Limits::DEFAULT,
            )),
            db,
            machines,
            requests: Arc::default(),
        }
    }

    #[tokio::test]
    async fn the_line_logs_the_minutes_numbers_and_starts_them_again() {
        let server = idle_server();
        server.requests.count(StatusCode::OK);
        server.requests.count(StatusCode::NOT_FOUND);
        server
            .db
            .call(|conn| conn.query_row("SELECT 1", [], |_| Ok(())))
            .await
            .unwrap();
        let ((), first) = capture::logs(async { log(&server) }).await;
        let ((), second) = capture::logs(async { log(&server) }).await;
        for expected in [
            " load ",
            "turns_running=0 turns_waiting=0 streams=0 machines=0",
            "requests_1xx=0 requests_2xx=1 requests_3xx=0 requests_4xx=1 requests_5xx=0",
            "db_calls=1 db_wait_p50_ms=",
        ] {
            assert!(first.contains(expected), "{expected}: {first}");
        }
        assert!(!first.contains("db_wait_p50_ms=-"), "{first}");
        assert!(second.contains("requests_2xx=0"), "{second}");
        assert!(
            second.contains("db_calls=0 db_wait_p50_ms=- db_wait_p99_ms=-"),
            "{second}"
        );
        // A database in memory reads on its writer, so its reads count there.
        assert!(
            first.contains("db_read_calls=0 db_read_wait_p50_ms=- db_read_wait_p99_ms=-"),
            "{first}"
        );
    }

    /// A line first logged on another thread, one with no subscriber, is still captured here.
    #[tokio::test]
    async fn a_line_first_logged_on_another_thread_is_still_captured() {
        fn line() {
            tracing::info!("from either thread");
        }
        let ((), logs) = capture::logs(async {
            std::thread::spawn(line).join().unwrap();
            line();
        })
        .await;
        assert_eq!(logs.matches("from either thread").count(), 1, "{logs}");
    }

    #[test]
    fn requests_count_by_status_class_and_taking_them_starts_again() {
        let requests = Requests::default();
        for status in [101, 200, 204, 304, 404, 403, 503] {
            requests.count(StatusCode::from_u16(status).unwrap());
        }
        assert_eq!(requests.take(), [1, 2, 1, 2, 1]);
        assert_eq!(requests.take(), [0; 5]);
    }

    #[test]
    fn a_bound_shows_as_milliseconds_a_dash_or_over_a_second() {
        assert_eq!(at_most(None), "-");
        assert_eq!(at_most(Some(0.25)), "0.25");
        assert_eq!(at_most(Some(20.0)), "20");
        assert_eq!(at_most(Some(f64::INFINITY)), ">1000");
    }
}
