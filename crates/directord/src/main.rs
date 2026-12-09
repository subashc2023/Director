//! directord: the always-on Director daemon. It owns all state; every client (web UI, desktop
//! app, and later the TUI and chat channels) talks to it over HTTP.

mod agent_types;
mod agents;
mod anthropic;
mod approval;
mod auth;
mod budget;
mod capped;
mod chat;
mod chat_completions;
mod chat_store;
mod compaction;
mod context;
mod db;
mod device;
mod director;
mod families;
mod fanout;
mod files;
mod harness;
mod http;
mod inference;
mod jobs;
mod keys;
mod ledger;
mod load;
mod machines;
mod mail;
mod memory;
mod money;
mod notes;
mod notifications;
mod openai;
mod openrouter;
mod orgs;
mod passkeys;
mod pins;
mod poison;
mod pool;
mod pricing;
mod providers;
mod public_limit;
mod push;
mod relay;
mod schedules;
mod secret;
mod sentinel;
mod sentinel_eval;
mod sessions;
mod sse;
mod storage;
mod summaries;
mod tasks;
mod teams;
mod tickets;
mod tiers;
mod timers;
mod tools;
mod visibility;
mod web;
mod wiki;

use std::collections::HashMap;
use std::env::{self, VarError};
use std::error::Error;
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use reqwest::Url;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

type BoxError = Box<dyn Error + Send + Sync>;

/// Read from the working directory only; parent directories are not searched.
const DOTENV_PATH: &str = ".env";
const DEFAULT_ADDR: &str = "127.0.0.1:7777";
const DEFAULT_DATA_DIR: &str = "data";
/// Where `pnpm --filter @director/web build` writes the UI, relative to the repo root.
const DEFAULT_WEB_DIR: &str = "apps/web/build/client";
/// The model new OpenRouter chats start with unless `DIRECTOR_MODEL` names another.
const DEFAULT_MODEL: &str = "anthropic/claude-haiku-5.5";
/// After the stop work, how long open connections get before what's left is closed: long enough
/// for a connection accepted just before to have its request read, and for a kept-open one to
/// get its next request answered with `Connection: close`. Requests that arrive meanwhile wait,
/// so it adds to a restart's wait. Ceiling: a connection idle for all of it is closed as before,
/// and a request written to it in that same instant is lost. Go clients, Caddy among them,
/// resend it unless it's a POST.
const SETTLE: Duration = Duration::from_millis(100);

/// The daemon takes no arguments. Its commands, run by hand: `sentinel-eval`, a paid
/// measurement (`sentinel_eval`), `passkeys-off <email>`, the way back in for an account
/// that lost its passkeys (`passkeys::turn_off`), and `mail-test <address>`, which checks the
/// mail settings (`mail`).
#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.split_first() {
        None => run().await,
        Some((command, rest)) if command == "sentinel-eval" => {
            match load_dotenv(Path::new(DOTENV_PATH)) {
                Ok(()) => sentinel_eval::run(rest).await,
                Err(err) => Err(err),
            }
        }
        Some((command, [email])) if command == "passkeys-off" => passkeys_off(email).await,
        Some((command, [address])) if command == "mail-test" => mail_test(address).await,
        Some(_) => Err(
            "takes no arguments, `sentinel-eval <cases.jsonl> [<results.jsonl>]`, \
                        `passkeys-off <email>`, or `mail-test <address>`"
                .into(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("directord: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), BoxError> {
    // First, so that every setting below can come from `.env`.
    load_dotenv(Path::new(DOTENV_PATH))?;
    let filter = EnvFilter::try_new(env_or("RUST_LOG", "info")?)?;
    // Colors on a terminal only: journald and log files get plain text, which grep can match.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stdout().is_terminal())
        .init();

    let addr: SocketAddr = env_or("DIRECTOR_ADDR", DEFAULT_ADDR)?
        .parse()
        .map_err(|err| format!("DIRECTOR_ADDR: {err}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "DIRECTOR_ADDR={addr} is not a loopback address; the daemon serves plain HTTP and \
             only loopback is supported"
        )
        .into());
    }

    // Empty is unset, as in a `.env` that lists the variable without a value.
    let public_url = match env_or("DIRECTOR_PUBLIC_URL", "")?.as_str() {
        "" => None,
        raw => Some(Arc::new(
            http::PublicUrl::parse(raw).map_err(|why| format!("DIRECTOR_PUBLIC_URL {why}"))?,
        )),
    };
    // Empty is unset. The Vite dev server's origin, whose page may then change state.
    let dev_origin = match env_or("DIRECTOR_DEV_ORIGIN", "")?.as_str() {
        "" => None,
        raw if http::is_loopback_origin(raw) => Some(raw.to_owned()),
        _ => {
            return Err(
                "DIRECTOR_DEV_ORIGIN must be a loopback origin, like http://localhost:7778".into(),
            );
        }
    };
    match &public_url {
        Some(url) => tracing::info!(
            public_url = url.origin(),
            "reached through a proxy: login cookies are Secure, and this computer serves no folders"
        ),
        None => tracing::info!("no public URL: reached on loopback only"),
    }

    let data_dir =
        PathBuf::from(env::var_os("DIRECTOR_DATA_DIR").unwrap_or(DEFAULT_DATA_DIR.into()));
    make_data_dir(&data_dir)?;
    if open_to_others(&data_dir) {
        tracing::warn!(
            data_dir = %data_dir.display(),
            "the data folder is open to other users of this computer, and holds every chat; \
             chmod 700 it"
        );
    }
    // As the OS resolves it, the form the chats' folders are compared in.
    let data_dir: Arc<Path> = dunce::canonicalize(&data_dir)
        .map_err(|err| format!("resolving data dir {}: {err}", data_dir.display()))?
        .into();
    let db_path = data_dir.join("director.db");
    let db =
        db::Db::open(&db_path).map_err(|err| format!("opening {}: {err}", db_path.display()))?;
    // Before anything is served, so a chat the last run died in says so without a message sent.
    let (repaired, lost) = db
        .call(|conn| {
            let tx = conn.transaction()?;
            let repaired = agents::repair_interrupted(&tx)?;
            let lost = jobs::repair_interrupted(&tx)?;
            tx.commit()?;
            Ok((repaired, lost))
        })
        .await
        .map_err(|err| format!("repairing the chat turns the last run left unfinished: {err}"))?;
    if repaired > 0 {
        tracing::warn!(
            sessions = repaired,
            "repaired the chat turns the last run left unfinished"
        );
    }
    if lost > 0 {
        tracing::warn!(
            jobs = lost,
            "this computer's background commands died with the last run"
        );
    }
    // Before anything is served, so no file is being written: files no message names any more
    // (their chats were deleted, or a send died between writing them and storing its message).
    let files = Arc::new(
        files::FileStore::open(&data_dir)
            .map_err(|err| format!("opening the file store in {}: {err}", data_dir.display()))?,
    );
    let referenced = db
        .call(|conn| chat_store::stored_hashes(conn))
        .await
        .map_err(|err| format!("reading which files messages name: {err}"))?;
    let sweeping = Arc::clone(&files);
    let swept = tokio::task::spawn_blocking(move || sweeping.sweep(&referenced))
        .await?
        .map_err(|err| format!("removing files no message names: {err}"))?;
    if swept.files > 0 {
        tracing::info!(
            files = swept.files,
            bytes = swept.bytes,
            "removed files no message names"
        );
    }

    let master_key_path = data_dir.join("secret.key");
    let master = keys::MasterKey::load_or_create(&master_key_path)?;
    let keys = Arc::new(
        keys::Keys::load(db.clone(), master, keys::Keys::read_environment()?)
            .await
            .map_err(|err| format!("reading the saved API keys: {err}"))?,
    );
    for (_, key) in providers::key_slots() {
        // Names, never the keys. Keys saved in the app are each team's own.
        tracing::info!(
            key = key.name,
            in_environment = keys.in_environment(key.name),
            "deployment API key"
        );
    }

    let mut bases = HashMap::new();
    for provider in providers::all() {
        bases.insert(provider.id, base_url(provider, |var| env_or(var, ""))?);
    }
    let openrouter = Arc::new(openrouter::OpenRouter::new(
        bases[providers::DEFAULT_PROVIDER]
            .clone()
            .expect("OpenRouter's API root is fixed"),
        Arc::clone(&keys),
    )?);
    let model = env_or("DIRECTOR_MODEL", DEFAULT_MODEL)?;
    tracing::info!(%model, "the model new OpenRouter chats start with");
    let summary_models = summaries::parse_models(&env_or("DIRECTOR_SUMMARY_MODEL", "")?)?;
    match &summary_models {
        Some(models) => {
            let models: Vec<String> = models.iter().map(summaries::SummaryModel::name).collect();
            tracing::info!(models = %models.join(", "), "the models that label long messages");
        }
        None => tracing::info!("long messages aren't labeled: DIRECTOR_SUMMARY_MODEL is off"),
    }
    // A server with a public URL never offers its own disk to anyone.
    let this_computer = public_url.is_none().then(|| Arc::clone(&data_dir));
    // A release keeps its `director-machine` builds in `downloads/`, beside this program
    // (`scripts/release-linux.sh`); a dev build has none.
    let exe = env::current_exe().map_err(|err| format!("finding this program's path: {err}"))?;
    let downloads = exe
        .parent()
        .expect("a program's path has a folder")
        .join("downloads");
    let hashing = std::time::Instant::now();
    let machines =
        Arc::new(machines::Machines::new(db.clone(), this_computer).with_downloads(&downloads));
    let hashed_ms = hashing.elapsed().as_millis();
    let offered: Vec<_> = machines
        .downloads()
        .into_iter()
        .map(machines::DownloadTarget::file)
        .collect();
    tracing::info!(
        folder = %downloads.display(),
        ?offered,
        hashed_ms,
        "director-machine builds to download"
    );
    let inference = Arc::new(inference::Inference::new(
        Arc::clone(&keys),
        pricing::PriceBook::new(Arc::clone(&openrouter)),
        model,
        Arc::clone(&machines),
        |provider| bases[provider.id].clone(),
    ));
    let slots = turn_slots(
        &env_or("DIRECTOR_MAX_TURNS", "")?,
        &env_or("DIRECTOR_TEAM_TURNS", "")?,
        &env_or("DIRECTOR_AGENT_TURNS", "")?,
    )?;
    tracing::info!(
        server = slots.server,
        team = slots.team,
        agents = slots.agents,
        "chat turns that run at once: across all teams, in one, and of those agents'"
    );
    let storage = storage::Limits::parse(
        &env_or("DIRECTOR_CHAT_STORAGE_MB", "")?,
        &env_or("DIRECTOR_WIKI_STORAGE_MB", "")?,
    )?;
    tracing::info!(
        chats = storage.chats,
        wiki = storage.wiki,
        "storage limits in bytes: an account's chats, an organization's wiki"
    );
    let review = env_or("DIRECTOR_REVIEW", "")?;
    let review_off = review_off(&review, cfg!(debug_assertions))?;
    if review_off {
        tracing::warn!(
            "the sentinel's reviews are off (DIRECTOR_REVIEW=off, a debug build): a call its \
             policy allows runs unreviewed, unless a hardline rule denies it"
        );
    } else if review == "off" {
        tracing::warn!("DIRECTOR_REVIEW=off is ignored: only a debug build reads it");
    }
    let chat = chat::Chat::new(
        db.clone(),
        Arc::clone(&inference),
        Arc::clone(&machines),
        Arc::clone(&files),
        slots,
        storage,
    );
    let chat = Arc::new(if review_off {
        chat.with_review_off()
    } else {
        chat
    });

    let web_dir = web_dir()?;
    let sign_up = auth::SignUpRule::parse(&env_or("DIRECTOR_SIGNUP", "closed")?)
        .map_err(|why| format!("DIRECTOR_SIGNUP {why}"))?;
    tracing::info!(?sign_up, "sign-up without an invite");
    let accounts = auth::Config {
        secure_cookies: public_url.is_some(),
        sign_up,
        storage,
    };
    let requests = Arc::new(load::Requests::default());
    let load = load::Sources {
        db: db.clone(),
        chat: Arc::clone(&chat),
        machines: Arc::clone(&machines),
        requests: Arc::clone(&requests),
    };
    let mailer = mail::Mailer::from_env(public_url.as_ref().map(|url| url.origin()))?;
    if mailer.is_some() {
        tracing::info!("sends mail: sign-ins may be approved by email");
    }
    // Push services may write to whoever sends (VAPID's `sub`): this server, not anyone's email.
    // It must be https or mailto (Apple refuses others), so a server without a public URL names
    // nobody.
    let subject = match &public_url {
        Some(url) => url.origin().to_owned(),
        None => "mailto:director@localhost".to_owned(),
    };
    let notifier = Arc::new(
        notifications::Notifier::load(db.clone(), &keys, subject, mailer.clone())
            .await
            .map_err(|err| format!("notifications: {err}"))?,
    );
    let auth = Arc::new(
        auth::Auth::new(
            db.clone(),
            Arc::clone(&keys),
            accounts,
            passkeys::Passkeys::new(public_url.as_ref().map(|url| url.origin())),
        )
        .with_mailer(mailer),
    );
    // Each team's OpenRouter balance, read into its key's (`plans/pool-sources.md`, 1).
    tokio::spawn(Arc::clone(&openrouter).run_balance_reads(db.clone()));
    let app = http::router(
        http::AppState {
            auth: Arc::clone(&auth),
            orgs: Arc::new(orgs::Orgs::new(db.clone(), keys)),
            notifier: Arc::clone(&notifier),
            db,
            openrouter: Arc::clone(&openrouter),
            chat: Arc::clone(&chat),
            inference,
            machines: Arc::clone(&machines),
            public_url,
            loopback: http::LoopbackOrigins {
                port: addr.port(),
                dev: dev_origin,
            },
            requests,
        },
        web_dir.as_deref(),
    )
    .map_err(|err| format!("reading the web UI's index.html: {err}"))?;

    let signal =
        shutdown_signal().map_err(|err| format!("listening for the signals to stop: {err}"))?;
    let (listener, socket) = listener(addr).await?;
    tracing::info!(%addr, socket, db = %db_path.display(), "directord listening");
    chat.wake_agents()
        .await
        .map_err(|err| format!("waking the agents with messages waiting: {err}"))?;
    tokio::spawn(Arc::clone(&chat).run_timers());
    tokio::spawn(Arc::clone(&chat).run_schedules());
    tokio::spawn(Arc::clone(&chat).run_tickets());
    tokio::spawn(Arc::clone(&chat).run_woken());
    tokio::spawn(Arc::clone(&chat).run_memory());
    if let Some(models) = summary_models {
        let summarizer = chat::Summarizer::new(models, openrouter);
        tokio::spawn(Arc::clone(&chat).run_summaries(summarizer));
    }
    let (changed, closed) = chat.watch_list();
    tokio::spawn(Arc::clone(&notifier).run_sweeps(changed, closed));
    let (_, closed) = chat.watch_list();
    tokio::spawn(notifier.run_finished(chat.watch_finished(), closed));
    tokio::spawn(Arc::clone(&machines).follow_jobs_here());
    tokio::spawn(load::every_minute(load));
    serve(listener, app, chat, machines, auth, signal).await?;
    tracing::info!("directord stopped");
    Ok(())
}

/// The daemon's listening socket, and where it came from, for the log. Under systemd socket
/// activation (`deploy/directord.socket`) it's the socket systemd passed, which stays open while
/// the daemon restarts, so connections that arrive meanwhile wait in its queue instead of being
/// refused. Otherwise it's `addr`, bound here. Either way it must be on `addr`, which upgrade.sh
/// and restore.sh read (DIRECTOR_ADDR) to reach /api/health, and so on loopback.
async fn listener(addr: SocketAddr) -> Result<(tokio::net::TcpListener, &'static str), BoxError> {
    let passed = passed_sockets(
        &env_or("LISTEN_PID", "")?,
        &env_or("LISTEN_FDS", "")?,
        std::process::id(),
    )
    .map_err(|why| format!("the sockets systemd passed: {why}"))?;
    if passed == 0 {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|err| format!("binding {addr}: {err}"))?;
        return Ok((listener, "bound here"));
    }
    Ok((on_address(passed_socket()?, addr)?, "passed by systemd"))
}

/// How many sockets systemd passed this process, as sd_listen_fds(3) counts them: LISTEN_FDS
/// when LISTEN_PID is `pid`, else 0. Each variable is as read, empty when unset. More than one
/// is an error: directord.socket has one ListenStream. The variables stay set (removing them
/// needs `unsafe` once threads run), and a process the daemon starts ignores them, since
/// LISTEN_PID isn't its pid.
fn passed_sockets(listen_pid: &str, listen_fds: &str, pid: u32) -> Result<usize, String> {
    if listen_pid.is_empty() {
        return Ok(0);
    }
    let Ok(for_pid) = listen_pid.parse::<u32>() else {
        return Err(format!("LISTEN_PID={listen_pid:?} is not a process id"));
    };
    if for_pid != pid || listen_fds.is_empty() {
        return Ok(0);
    }
    match listen_fds.parse::<usize>() {
        Ok(count @ (0 | 1)) => Ok(count),
        Ok(count) => Err(format!(
            "LISTEN_FDS={count}, and the daemon takes one socket"
        )),
        Err(_) => Err(format!("LISTEN_FDS={listen_fds:?} is not a number")),
    }
}

/// The one socket systemd passed: fd 3, the first it passes (SD_LISTEN_FDS_START).
#[cfg(unix)]
fn passed_socket() -> Result<std::net::TcpListener, BoxError> {
    use std::os::fd::{FromRawFd, OwnedFd};
    // SAFETY: sd_listen_fds(3): systemd passes fds 3.. open to the process LISTEN_PID names, and
    // only this takes fd 3, once, at startup.
    let passed = unsafe { OwnedFd::from_raw_fd(3) };
    // A copy marked close-on-exec (F_DUPFD_CLOEXEC), so nothing the daemon starts inherits the
    // listening socket; fd 3 itself closes here.
    let socket = passed
        .try_clone()
        .map_err(|err| format!("taking the socket systemd passed: {err}"))?;
    Ok(std::net::TcpListener::from(socket))
}

/// Socket activation is systemd's, so on Windows nothing passes sockets.
#[cfg(windows)]
fn passed_socket() -> Result<std::net::TcpListener, BoxError> {
    Err("LISTEN_PID and LISTEN_FDS say systemd passed a socket, and Windows has no systemd".into())
}

/// `socket`, ready for tokio, if it's on `addr`. A socket on another address (DIRECTOR_ADDR and
/// directord.socket's ListenStream disagree) is refused, naming both. Its type isn't checked:
/// only our own unit sets it, and a socket that isn't a listening TCP one fails at `accept`.
fn on_address(
    socket: std::net::TcpListener,
    addr: SocketAddr,
) -> Result<tokio::net::TcpListener, BoxError> {
    let on = socket
        .local_addr()
        .map_err(|err| format!("reading the passed socket's address: {err}"))?;
    if on != addr {
        return Err(format!(
            "the socket systemd passed is on {on}, and DIRECTOR_ADDR is {addr}; they must be the \
             same address (directord.socket's ListenStream)"
        )
        .into());
    }
    socket
        .set_nonblocking(true)
        .map_err(|err| format!("making the passed socket non-blocking: {err}"))?;
    Ok(tokio::net::TcpListener::from_std(socket)
        .map_err(|err| format!("taking the passed socket: {err}"))?)
}

/// Hands out `inner`'s connections until `stopped` is true, then none. What arrives after that
/// waits in the socket's queue: for the next daemon when systemd holds the socket. A socket the
/// daemon bound itself closes at exit, and what waited is reset, as when nothing listens.
struct Draining {
    inner: tokio::net::TcpListener,
    stopped: watch::Receiver<bool>,
}

impl axum::serve::Listener for Draining {
    type Io = tokio::net::TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let Self { inner, stopped } = self;
        // Ok: stopped. Err: the sender is gone, and `serve` with it. Either way, no more.
        let stop = async { stopped.wait_for(|stopped| *stopped).await.map(|_| ()) };
        tokio::select! {
            biased;
            _ = stop => std::future::pending().await,
            // axum's own accept, which logs and retries what fails.
            conn = axum::serve::Listener::accept(inner) => conn,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// Once `stopped`, every answer carries `Connection: close`, so hyper ends its connection after
/// it. An upgrade's 101 keeps its `Connection: upgrade`; the machine's link it starts ends at
/// once, since the relay is closed by then (`Relay::close`).
async fn close_once_stopped(
    State(stopped): State<watch::Receiver<bool>>,
    req: Request,
    next: Next,
) -> Response {
    let mut res = next.run(req).await;
    if *stopped.borrow() && res.status() != StatusCode::SWITCHING_PROTOCOLS {
        res.headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    res
}

/// Serves `app` on `listener` until `signal`, then shuts down: stops the chat's turns and ends
/// its event streams (`Chat::shutdown`), ends the sign-in requests' waits and streams, closes
/// machines' links and stops this computer's background commands. Until then, requests are still served, and new turns are refused. Then
/// it stops taking connections (`Draining`), gives the open ones `SETTLE` to end after their
/// next answer, and only then closes what's left, which is idle, and waits for what's busy.
async fn serve(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    chat: Arc<chat::Chat>,
    machines: Arc<machines::Machines>,
    auth: Arc<auth::Auth>,
    signal: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let (stop, stopped) = watch::channel(false);
    let app = app.layer(middleware::from_fn_with_state(
        stopped.clone(),
        close_once_stopped,
    ));
    let listener = Draining {
        inner: listener,
        stopped,
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            signal.await;
            tracing::info!("shutting down");
            chat.shutdown().await;
            auth.requests().close();
            // Machines' links stay open until closed; close them, and fail the calls waiting.
            machines.close();
            machines.stop_jobs_here().await;
            stop.send_replace(true);
            tokio::time::sleep(SETTLE).await;
        })
        .await
}

/// Resolves on Ctrl+C, or on SIGTERM on Unix (what systemd and Docker send to stop a service).
/// It listens from the moment it's called, so a failure to listen is a startup error.
#[cfg(unix)]
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

/// Resolves on Ctrl+C. It listens from the moment it's called, so a failure to listen is a
/// startup error.
#[cfg(windows)]
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    let mut ctrl_c = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        ctrl_c.recv().await;
    })
}

/// Loads `path` into the environment without overriding variables that are already set, so a
/// real environment variable always beats the file. A missing file is fine. A malformed one is an
/// error that says where, never what: dotenvy's own message quotes the offending line, which may
/// hold a key.
fn load_dotenv(path: &Path) -> Result<(), BoxError> {
    match dotenvy::from_path(path) {
        Ok(()) => Ok(()),
        Err(err) if err.not_found() => Ok(()),
        Err(dotenvy::Error::LineParse(_, at)) => Err(format!(
            "{} is malformed: a line can't be parsed (at character {at} of it); fix or remove it",
            path.display()
        )
        .into()),
        Err(err) => Err(format!("reading {}: {err}", path.display()).into()),
    }
}

/// `passkeys-off <email>`, run on the server with the daemon's settings: the account signs in
/// with its password alone from now on (`passkeys::turn_off`). The daemon may be running.
/// `directord mail-test <address>`: sends one message with the server's mail settings
/// (`mail::Mailer::from_env`), to check them before a sign-in needs them.
async fn mail_test(address: &str) -> Result<(), BoxError> {
    load_dotenv(Path::new(DOTENV_PATH))?;
    let public_url = match env_or("DIRECTOR_PUBLIC_URL", "")?.as_str() {
        "" => None,
        raw => {
            Some(http::PublicUrl::parse(raw).map_err(|why| format!("DIRECTOR_PUBLIC_URL {why}"))?)
        }
    };
    let mailer = mail::Mailer::from_env(public_url.as_ref().map(|url| url.origin()))?
        .ok_or("DIRECTOR_SMTP_URL isn't set, so the server sends no mail")?;
    mailer
        .send(
            address,
            "Director's mail works",
            format!(
                "This message came from Director at {}, through `directord mail-test`: \
                 sign-ins can be approved by email now.",
                mailer.link("/")
            ),
        )
        .await?;
    println!("Sent to {address}.");
    Ok(())
}

async fn passkeys_off(email: &str) -> Result<(), BoxError> {
    load_dotenv(Path::new(DOTENV_PATH))?;
    // Where `run` keeps it. Opening a path with no database would make an empty one.
    let data_dir =
        PathBuf::from(env::var_os("DIRECTOR_DATA_DIR").unwrap_or(DEFAULT_DATA_DIR.into()));
    let db_path = data_dir.join("director.db");
    if !db_path.is_file() {
        return Err(format!(
            "{} doesn't exist; set DIRECTOR_DATA_DIR to the daemon's data directory",
            db_path.display()
        )
        .into());
    }
    let db =
        db::Db::open(&db_path).map_err(|err| format!("opening {}: {err}", db_path.display()))?;
    let lookup = email.to_owned();
    let removed = db
        .call(move |conn| passkeys::turn_off(conn, &lookup))
        .await?;
    let email = email.trim();
    let Some((passkeys, logins)) = removed else {
        return Err(format!("no account has the email {email}").into());
    };
    println!(
        "Removed {passkeys} passkey(s) and {logins} sign-in(s) of {email}: it signs in with its \
         password alone now. Add a passkey again in Settings → Security."
    );
    Ok(())
}

/// The built web UI to serve: `DIRECTOR_WEB_DIR` if set (it must contain index.html), else
/// the repo's build output if present, else none (API only, e.g. while Vite serves the UI).
fn web_dir() -> Result<Option<PathBuf>, BoxError> {
    if let Some(dir) = env::var_os("DIRECTOR_WEB_DIR") {
        let dir = PathBuf::from(dir);
        if !dir.join("index.html").is_file() {
            return Err(format!("DIRECTOR_WEB_DIR={} has no index.html", dir.display()).into());
        }
        tracing::info!(web_dir = %dir.display(), "serving web UI");
        return Ok(Some(dir));
    }
    let dir = PathBuf::from(DEFAULT_WEB_DIR);
    if dir.join("index.html").is_file() {
        tracing::info!(web_dir = %dir.display(), "serving web UI");
        Ok(Some(dir))
    } else {
        tracing::info!("no web UI build at {DEFAULT_WEB_DIR}; serving the API only");
        Ok(None)
    }
}

/// `provider`'s API root: a fixed one, or what its variable sets (`providers::Base`), as `read`
/// gives it, empty when unset. `None`: the variable is unset or empty, so the provider is off. It
/// must be http(s).
fn base_url(
    provider: &providers::ProviderDef,
    read: impl FnOnce(&str) -> Result<String, BoxError>,
) -> Result<Option<Url>, BoxError> {
    let (raw, source) = match provider.base {
        // Its calls go to each session's machine; a harness's turns run on the chat's.
        providers::Base::Machine | providers::Base::Harness(_) => return Ok(None),
        providers::Base::Fixed(url) => (url.to_owned(), provider.id),
        providers::Base::Variable(var) => {
            let raw = read(var)?;
            // Whether it is set, never the value: a URL can carry credentials.
            tracing::info!(
                provider = provider.id,
                var,
                on = !raw.is_empty(),
                "model server"
            );
            if raw.is_empty() {
                return Ok(None);
            }
            (raw, var)
        }
    };
    match Url::parse(&raw) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => Ok(Some(url)),
        Ok(_) => Err(format!("{source} is not an http(s) URL").into()),
        Err(err) => Err(format!("{source} is not a URL: {err}").into()),
    }
}

/// The turn slots as `DIRECTOR_MAX_TURNS`, `DIRECTOR_TEAM_TURNS` and `DIRECTOR_AGENT_TURNS` set
/// them: turns that run at once across all teams, in one team, and of those, agents'. Each is 1 to
/// `MAX_TURNS_LIMIT`, empty being unset (`chat::TurnSlots::DEFAULT`'s), and agents' are fewer than
/// a team's, so the user's own turn never waits behind agents.
fn turn_slots(server: &str, team: &str, agents: &str) -> Result<chat::TurnSlots, BoxError> {
    let default = chat::TurnSlots::DEFAULT;
    let slots = chat::TurnSlots {
        server: turns("DIRECTOR_MAX_TURNS", server, default.server)?,
        team: turns("DIRECTOR_TEAM_TURNS", team, default.team)?,
        agents: turns("DIRECTOR_AGENT_TURNS", agents, default.agents)?,
    };
    if slots.agents >= slots.team {
        return Err(format!(
            "DIRECTOR_AGENT_TURNS ({}) must be under DIRECTOR_TEAM_TURNS ({}), so a user's own turn \
             never waits behind agents",
            slots.agents, slots.team
        )
        .into());
    }
    Ok(slots)
}

/// One count of turns, `name` as set: 1 to `MAX_TURNS_LIMIT`, or `default` when empty.
fn turns(name: &str, raw: &str, default: usize) -> Result<usize, BoxError> {
    if raw.is_empty() {
        return Ok(default);
    }
    match raw.parse::<usize>() {
        Ok(turns) if (1..=MAX_TURNS_LIMIT).contains(&turns) => Ok(turns),
        _ => Err(
            format!("{name} must be a whole number from 1 to {MAX_TURNS_LIMIT}, not {raw:?}")
                .into(),
        ),
    }
}

/// Whether `DIRECTOR_REVIEW`, as set, turns the sentinel's reviews off: `off` does in a `debug`
/// build, for an eval in a sandbox (`plans/swarm-eval.md`), and nothing does in a release, so a
/// server people use can't run unreviewed. Empty or `on` leaves them on.
fn review_off(raw: &str, debug: bool) -> Result<bool, BoxError> {
    match raw {
        "" | "on" => Ok(false),
        "off" => Ok(debug),
        _ => Err(format!("DIRECTOR_REVIEW must be on or off, not {raw:?}").into()),
    }
}

/// The most a count of turns may be: far past what one process should run, and far under what a
/// semaphore can count.
const MAX_TURNS_LIMIT: usize = 1_000;

/// The value of `name`, or `default` when it's unset. Set but not UTF-8 is an error.
fn env_or(name: &str, default: &str) -> Result<String, BoxError> {
    match env::var(name) {
        Ok(value) => Ok(value),
        Err(VarError::NotPresent) => Ok(default.to_owned()),
        Err(err) => Err(format!("{name}: {err}").into()),
    }
}

/// Makes the data folder, and the folders above it, if missing: readable by its owner only on
/// Unix, as `secret.key` in it is. One that exists is left as it is.
fn make_data_dir(path: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .map_err(|err| format!("creating data dir {}: {err}", path.display()))
}

/// Whether other users of this computer may open the folder at `path` (Unix; never on Windows,
/// where it has the permissions of the folder it is in).
fn open_to_others(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o077 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests share the process environment, so each uses a variable name no other does.
    #[test]
    fn dotenv_fills_unset_variables_and_never_overrides_set_ones() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        // PATH is set in every environment the tests run in.
        let before = env::var("PATH").unwrap();
        std::fs::write(
            &file,
            "PATH=from-the-file\nDIRECTORD_TEST_DOTENV_NEW=\"quoted value\"\n",
        )
        .unwrap();
        load_dotenv(&file).unwrap();
        assert_eq!(env::var("PATH").unwrap(), before);
        assert_eq!(
            env::var("DIRECTORD_TEST_DOTENV_NEW").unwrap(),
            "quoted value"
        );
    }

    /// A data folder the daemon makes is its owner's alone; one that exists is kept as it is,
    /// and said to be open to others when it is.
    #[cfg(unix)]
    #[test]
    fn a_data_folder_the_daemon_makes_is_its_owners_alone() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let made = root.path().join("new").join("data");
        make_data_dir(&made).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&made), 0o700);
        assert!(!open_to_others(&made));

        let open = root.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        make_data_dir(&open).unwrap();
        assert_eq!(mode(&open), 0o755, "an existing folder is left as it is");
        assert!(open_to_others(&open));
    }

    #[test]
    fn a_model_server_variable_unset_or_empty_turns_its_provider_off() {
        let ollama = providers::find("ollama").unwrap();
        let set = |value: &str| {
            let value = value.to_owned();
            move |_: &str| -> Result<String, BoxError> { Ok(value) }
        };
        assert_eq!(base_url(ollama, set("")).unwrap(), None);
        let url = base_url(ollama, set("http://models.example:8080/v1")).unwrap();
        assert_eq!(url.unwrap().as_str(), "http://models.example:8080/v1");
        let refused = base_url(ollama, set("ftp://models.example/v1")).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "DIRECTOR_OLLAMA_URL is not an http(s) URL"
        );
        // A fixed root never reads a variable.
        let openai = providers::find("openai").unwrap();
        let fixed = base_url(openai, |_| panic!("read")).unwrap().unwrap();
        assert_eq!(fixed.as_str(), "https://api.openai.com/v1");
    }

    #[test]
    fn each_count_of_turns_is_a_whole_number_from_1_to_the_limit_and_unset_when_empty() {
        assert_eq!(turn_slots("", "", "").unwrap(), chat::TurnSlots::DEFAULT);
        let set = chat::TurnSlots {
            server: 1000,
            team: 8,
            agents: 7,
        };
        assert_eq!(turn_slots("1000", "8", "7").unwrap(), set);
        assert_eq!(turn_slots("1", "", "").unwrap().server, 1);
        for bad in ["0", "1001", "-1", "4.5", "many", " 4"] {
            let err = turn_slots(bad, "", "").unwrap_err().to_string();
            assert!(
                err.starts_with("DIRECTOR_MAX_TURNS must be"),
                "{bad:?}: {err}"
            );
            let err = turn_slots("", bad, "1").unwrap_err().to_string();
            assert!(
                err.starts_with("DIRECTOR_TEAM_TURNS must be"),
                "{bad:?}: {err}"
            );
            let err = turn_slots("", "", bad).unwrap_err().to_string();
            assert!(
                err.starts_with("DIRECTOR_AGENT_TURNS must be"),
                "{bad:?}: {err}"
            );
        }
    }

    /// Agents' slots stay below a team's, so the user's own turn never waits behind agents.
    #[test]
    fn agents_get_fewer_turns_than_a_team() {
        let err = turn_slots("", "4", "4").unwrap_err().to_string();
        assert!(err.starts_with("DIRECTOR_AGENT_TURNS (4) must be under DIRECTOR_TEAM_TURNS (4)"));
        assert!(
            turn_slots("", "2", "").is_err(),
            "the default 3 agents' isn't under 2"
        );
        assert_eq!(turn_slots("", "2", "1").unwrap().agents, 1);
    }

    /// `DIRECTOR_REVIEW=off` turns reviews off in a debug build only; anything but on or off is
    /// an error.
    #[test]
    fn only_a_debug_build_turns_reviews_off() {
        assert!(review_off("off", true).unwrap());
        assert!(!review_off("off", false).unwrap(), "a release ignores it");
        for on in ["", "on"] {
            assert!(!review_off(on, true).unwrap(), "{on:?}");
        }
        let err = review_off("no", true).unwrap_err().to_string();
        assert_eq!(err, r#"DIRECTOR_REVIEW must be on or off, not "no""#);
    }

    /// A stop while a turn's model call is held and a browser follows both the chat list and that
    /// chat: the server returns well inside the turns' grace, the turn is stored as stopped by
    /// the shutdown, and both streams end, the chat's after its final `state`.
    #[tokio::test]
    async fn stopping_stops_the_turns_ends_the_streams_and_returns() {
        use std::time::Duration;

        use crate::chat_completions::fake::{FakeEndpoint, Reply};
        use serde_json::{Value, json};
        use tokio::sync::Notify;

        // The price list, which a chat's allowance needs before its first call, then a model call
        // that arrives and is never answered.
        let arrived = Arc::new(Notify::new());
        let arriving = Arc::clone(&arrived);
        let prices = json!({ "data": [{
            "id": "vendor/model",
            "name": "Vendor Model",
            "context_length": 200000,
            "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
            "pricing": { "prompt": "0.000001", "completion": "0.000005" },
            "supported_parameters": ["tools"],
        }] });
        let fake = FakeEndpoint::start(vec![
            Reply::json(200, prices),
            Reply::json(200, json!({}))
                .on_request(move || arriving.notify_one())
                .wait_for(Arc::new(Notify::new())),
        ])
        .await;
        let db = db::Db::open_in_memory().unwrap();
        let keys = Arc::new(keys::Keys::for_test(
            db.clone(),
            &[(openrouter::INFERENCE_KEY_VAR, "sk-test")],
        ));
        // OpenRouter's account calls go to an address nothing listens on; its prices, to the fake.
        let openrouter = Arc::new(
            openrouter::OpenRouter::new(
                "http://127.0.0.1:9/api/v1".parse().unwrap(),
                Arc::clone(&keys),
            )
            .unwrap(),
        );
        let price_list = openrouter::OpenRouter::new(fake.base.clone(), Arc::clone(&keys)).unwrap();
        let machines = Arc::new(machines::Machines::new(db.clone(), None));
        let inference = Arc::new(inference::Inference::new(
            Arc::clone(&keys),
            pricing::PriceBook::new(Arc::new(price_list)),
            "vendor/model".to_owned(),
            Arc::clone(&machines),
            |_| Some(fake.base.clone()),
        ));
        let chat = Arc::new(chat::Chat::new(
            db.clone(),
            Arc::clone(&inference),
            Arc::clone(&machines),
            Arc::new(crate::files::FileStore::scratch()),
            chat::TurnSlots::DEFAULT,
            crate::storage::Limits::DEFAULT,
        ));
        let accounts = auth::Config {
            secure_cookies: false,
            sign_up: auth::SignUpRule::Closed,
            storage: crate::storage::Limits::DEFAULT,
        };
        let auth = Arc::new(auth::Auth::new(
            db.clone(),
            Arc::clone(&keys),
            accounts,
            passkeys::Passkeys::new(None),
        ));
        let state = http::AppState {
            auth: Arc::clone(&auth),
            orgs: Arc::new(orgs::Orgs::new(db.clone(), keys)),
            notifier: Arc::new(notifications::Notifier::for_test(db.clone())),
            db,
            openrouter,
            chat: Arc::clone(&chat),
            inference,
            machines: Arc::clone(&machines),
            public_url: None,
            loopback: http::LoopbackOrigins::default(),
            requests: Arc::default(),
        };
        let app = http::router(state, None).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (stop, stopping) = tokio::sync::oneshot::channel::<()>();
        let signal = async move { stopping.await.expect("the test sends the signal") };
        let watched = Arc::clone(&chat);
        let server = tokio::spawn(serve(listener, app, chat, machines, auth, signal));

        let client = reqwest::Client::new();
        let post = |path: &str, body: Value| {
            client
                .post(format!("{base}{path}"))
                .header("content-type", "application/json")
                .body(body.to_string())
        };
        let signed_up = post(
            "/api/auth/signup",
            json!({ "name": "Ada", "email": "ada@example.com", "password": "correct horse battery" }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(signed_up.status(), 201);
        let set_cookie = signed_up.headers()["set-cookie"].to_str().unwrap();
        let cookie = set_cookie.split(';').next().unwrap().to_owned();
        let new_session = json!({ "text": "go" });
        let created = post("/api/sessions", new_session)
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), 202);
        let created: Value = serde_json::from_str(&created.text().await.unwrap()).unwrap();
        let session = created["session"]["id"].as_i64().unwrap();
        tokio::time::timeout(Duration::from_secs(10), arrived.notified())
            .await
            .expect("the turn's model call arrives within 10 s");

        // Each stream is read to its end in the background.
        let follow = |path: String| {
            let request = client
                .get(format!("{base}{path}"))
                .header("cookie", &cookie);
            tokio::spawn(async move {
                let response = request.send().await.unwrap();
                assert_eq!(response.status(), 200, "{path}");
                response.text().await.unwrap()
            })
        };
        let list = follow("/api/sessions/events".to_owned());
        let one = follow(format!("/api/sessions/{session}/events"));
        // Both streams have sent their first event: the list shows the turn running.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(watched.streams_open(), 2);
        assert_eq!(watched.turns_now(), (1, 0));

        let mut asked = std::time::Instant::now();
        stop.send(()).unwrap();
        // A kept-open connection is answered while the turns stop, and ended by the first answer
        // after the stop work. A client that asks more than `SETTLE` after the stop work (a slow
        // runner does that to this loop) meets the server closing the idle connection, or its
        // listener gone: a reset or a refusal, which also ends the connection. Only a request
        // sent that late may fail: one sent less than half of `SETTLE` after the previous one
        // (or the stop), before the stop work could have ended, must be answered.
        let health = format!("{base}/api/health");
        let ended = async {
            loop {
                let before = asked;
                asked = std::time::Instant::now();
                let answer = match client.get(&health).send().await {
                    Ok(answer) => answer,
                    Err(err) => {
                        let late = asked.duration_since(before) >= SETTLE / 2;
                        assert!(
                            late,
                            "answered until an answer ends the connection: {err:?}"
                        );
                        break;
                    }
                };
                assert_eq!(answer.status(), 200);
                if answer
                    .headers()
                    .get("connection")
                    .is_some_and(|value| value == "close")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(chat::SHUTDOWN_GRACE + Duration::from_secs(2), ended)
            .await
            .expect("an answer ends the connection within the turns' grace and 2 s more");
        tokio::time::timeout(chat::SHUTDOWN_GRACE + Duration::from_secs(2), server)
            .await
            .expect("the server returns within the turns' grace and 2 s more")
            .unwrap()
            .unwrap();
        let limit = Duration::from_secs(2);
        let list = tokio::time::timeout(limit, list).await.unwrap().unwrap();
        assert!(list.contains("event: sessions"), "{list}");
        let one = tokio::time::timeout(limit, one).await.unwrap().unwrap();
        assert_eq!(watched.streams_open(), 0);
        let last: Value = one
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).unwrap())
            .unwrap_or_else(|| panic!("no state event: {one}"));
        assert_eq!(last["session"]["running"], false, "{one}");
        let notice = last["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "notice")
            .unwrap_or_else(|| panic!("no notice in the final state: {one}"));
        assert!(
            notice["text"]
                .as_str()
                .unwrap()
                .starts_with("Stopped as the server shut down"),
            "{notice}"
        );
    }

    #[test]
    fn systemd_passed_sockets_count_only_for_this_process() {
        let cases = [
            (("42", "1"), Ok(1)),
            (("41", "1"), Ok(0)),
            (("", ""), Ok(0)),
            (("", "1"), Ok(0)),
            (("42", ""), Ok(0)),
            (("42", "0"), Ok(0)),
        ];
        for ((listen_pid, listen_fds), want) in cases {
            assert_eq!(
                passed_sockets(listen_pid, listen_fds, 42),
                want,
                "{listen_pid:?} {listen_fds:?}"
            );
        }
        for (listen_pid, listen_fds) in [("42", "2"), ("42", "one"), ("forty-two", "1")] {
            assert!(
                passed_sockets(listen_pid, listen_fds, 42).is_err(),
                "{listen_pid:?} {listen_fds:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_passed_socket_is_taken_only_on_director_addr() {
        let bound = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let socket = bound();
        let on = socket.local_addr().unwrap();
        assert_eq!(on_address(socket, on).unwrap().local_addr().unwrap(), on);

        let socket = bound();
        let on = socket.local_addr().unwrap();
        for addr in [
            SocketAddr::new(on.ip(), on.port().wrapping_add(1)),
            SocketAddr::new("127.0.0.2".parse().unwrap(), on.port()),
        ] {
            let refused = on_address(socket.try_clone().unwrap(), addr)
                .unwrap_err()
                .to_string();
            assert!(
                refused.contains(&on.to_string()) && refused.contains(&addr.to_string()),
                "{refused}"
            );
        }
    }

    /// After the stop, a connection waits in the socket's queue for whoever accepts next.
    #[tokio::test]
    async fn draining_hands_out_connections_until_the_stop_then_leaves_them_queued() {
        use axum::serve::Listener;

        let inner = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = inner.local_addr().unwrap();
        let (stop, stopped) = watch::channel(false);
        let mut draining = Draining { inner, stopped };
        let limit = Duration::from_secs(2);
        let _first = tokio::net::TcpStream::connect(at).await.unwrap();
        tokio::time::timeout(limit, draining.accept())
            .await
            .expect("before the stop, a connection is handed out");

        stop.send_replace(true);
        let _second = tokio::net::TcpStream::connect(at).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), draining.accept())
                .await
                .is_err(),
            "after the stop, nothing is handed out"
        );
        tokio::time::timeout(limit, draining.inner.accept())
            .await
            .expect("the connection waited in the queue")
            .unwrap();
    }

    #[test]
    fn a_missing_dotenv_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        load_dotenv(&dir.path().join(".env")).unwrap();
    }

    #[test]
    fn a_malformed_dotenv_is_an_error_that_does_not_quote_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        std::fs::write(&file, "BAD KEY=sk-or-v1-leaked-value\n").unwrap();
        let err = load_dotenv(&file).unwrap_err().to_string();
        assert!(err.contains("malformed"), "{err}");
        assert!(
            !err.contains("leaked-value") && !err.contains("BAD KEY"),
            "{err}"
        );
    }
}
