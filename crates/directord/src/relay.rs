//! The relay between chats and machines elsewhere: a request for a machine waits here until the
//! machine polls for work (`take`), and its caller waits for the answer (`call`). Whether the
//! request was handed over decides what a missing answer means: never handed over, it didn't run;
//! handed over, it may have run, in part or in full. Nothing is retried.
//!
//! In memory only: after a restart machines poll again, and a call that was waiting is answered
//! by `chat_store::repair` ("outcome unknown" for a write).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use director_machine::protocol::{Answer, Op, Reply, Request};
use tokio::sync::{Notify, oneshot};
use tokio::time::Instant;

/// A machine counts as online while it has polled within this long. Its polls wait 25 s, so a
/// running machine is never older than that.
pub const ONLINE_FOR: Duration = Duration::from_secs(40);
/// Most requests one machine has waiting to be handed over or handed over and unanswered.
const MAX_PENDING: usize = 64;

/// Why `call` has no answer.
#[derive(Debug, PartialEq, Eq)]
pub enum RelayError {
    /// The request was never handed to the machine: it hadn't polled within `ONLINE_FOR`, didn't
    /// poll in time, or was removed first. Nothing ran.
    Offline,
    /// `MAX_PENDING` requests were already waiting for the machine. Nothing ran.
    Busy,
    /// The request was handed to the machine and no answer came in time, or the machine was
    /// removed: it may have run.
    NoAnswer,
}

type Answered = oneshot::Sender<Result<Answer, RelayError>>;

#[derive(Default)]
pub struct Relay {
    /// One lock for everything: a request moves between a line's queues, and is answered, only
    /// while it is held, so a request is always in exactly one place. Never held across an await.
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    lines: HashMap<i64, Line>,
    next_id: u64,
    /// Set at shutdown: polls end and calls fail `Offline`.
    closed: bool,
}

/// One machine's requests.
struct Line {
    last_seen: Instant,
    /// Not handed over yet, oldest first.
    queued: VecDeque<(Request, Answered)>,
    /// Handed over, waiting for their answer.
    handed: HashMap<u64, Answered>,
    /// Wakes the machine's waiting polls: a request is queued, or the line is gone.
    wake: Arc<Notify>,
}

impl Relay {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Nothing that could panic runs while the lock is held.
        self.state
            .lock()
            .expect("the relay's lock is never poisoned")
    }

    /// Sends `op` to `machine` and waits up to `timeout` for its answer.
    pub async fn call(
        &self,
        machine: i64,
        op: Op,
        timeout: Duration,
    ) -> Result<Answer, RelayError> {
        let (answered, mut answer) = oneshot::channel();
        let id = {
            let mut state = self.lock();
            state.next_id += 1;
            let id = state.next_id;
            let closed = state.closed;
            let line = match state.lines.get_mut(&machine) {
                Some(line) if !closed && line.last_seen.elapsed() < ONLINE_FOR => line,
                _ => return Err(RelayError::Offline),
            };
            if line.queued.len() + line.handed.len() >= MAX_PENDING {
                return Err(RelayError::Busy);
            }
            line.queued.push_back((Request { id, op }, answered));
            line.wake.notify_waiters();
            id
        };
        match tokio::time::timeout(timeout, &mut answer).await {
            Ok(Ok(result)) => result,
            // Every sender answers before it is dropped, so this is the relay itself going away.
            Ok(Err(_)) => Err(RelayError::NoAnswer),
            Err(_) => self.give_up(machine, id, answer),
        }
    }

    /// A call's timeout: where its request is now decides what the caller learns.
    fn give_up(
        &self,
        machine: i64,
        id: u64,
        mut answer: oneshot::Receiver<Result<Answer, RelayError>>,
    ) -> Result<Answer, RelayError> {
        let mut state = self.lock();
        if let Some(line) = state.lines.get_mut(&machine) {
            if let Some(at) = line.queued.iter().position(|(request, _)| request.id == id) {
                line.queued.remove(at);
                return Err(RelayError::Offline);
            }
            if line.handed.remove(&id).is_some() {
                return Err(RelayError::NoAnswer);
            }
        }
        // Answered or removed between the timeout and the lock: senders send under the lock, so
        // the result is in the channel.
        answer.try_recv().unwrap_or(Err(RelayError::NoAnswer))
    }

    /// For `machine`'s poll: hands over the requests waiting for it, oldest first, waiting up to
    /// `wait` for one if there are none (then empty). `None` once the machine is removed or the
    /// relay closed. Marks the machine seen.
    pub async fn take(&self, machine: i64, wait: Duration) -> Option<Vec<Request>> {
        let deadline = Instant::now() + wait;
        let wake = {
            let mut state = self.lock();
            if state.closed {
                return None;
            }
            let line = state.lines.entry(machine).or_insert_with(|| Line {
                last_seen: Instant::now(),
                queued: VecDeque::new(),
                handed: HashMap::new(),
                wake: Arc::new(Notify::new()),
            });
            Arc::clone(&line.wake)
        };
        loop {
            // Registered before looking, so a request queued after the look still wakes it.
            let woken = wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            {
                let mut state = self.lock();
                if state.closed {
                    return None;
                }
                let line = state.lines.get_mut(&machine)?;
                line.last_seen = Instant::now();
                if !line.queued.is_empty() {
                    let mut taken = Vec::with_capacity(line.queued.len());
                    for (request, answered) in line.queued.drain(..) {
                        line.handed.insert(request.id, answered);
                        taken.push(request);
                    }
                    return Some(taken);
                }
            }
            if tokio::time::timeout_at(deadline, woken).await.is_err() {
                let mut state = self.lock();
                let line = state.lines.get_mut(&machine)?;
                line.last_seen = Instant::now();
                return Some(Vec::new());
            }
        }
    }

    /// Hands `reply` from `machine` to the call waiting for it. False when none of `machine`'s
    /// handed-over requests has its id: answered already, given up on, or never this machine's.
    pub fn answer(&self, machine: i64, reply: Reply) -> bool {
        let mut state = self.lock();
        let Some(line) = state.lines.get_mut(&machine) else {
            return false;
        };
        line.last_seen = Instant::now();
        let Some(answered) = line.handed.remove(&reply.id) else {
            return false;
        };
        // An error means the caller is gone (its turn was dropped): nobody wants the answer.
        let _ = answered.send(Ok(reply.answer));
        true
    }

    /// Whether `machine` has polled within `ONLINE_FOR`.
    pub fn is_online(&self, machine: i64) -> bool {
        self.lock()
            .lines
            .get(&machine)
            .is_some_and(|line| line.last_seen.elapsed() < ONLINE_FOR)
    }

    /// Forgets `machine`, which was removed: its polls end, requests not handed over fail
    /// `Offline`, and handed-over ones `NoAnswer`.
    pub fn remove(&self, machine: i64) {
        let Some(line) = self.lock().lines.remove(&machine) else {
            return;
        };
        end(line);
    }

    /// Shutdown: every poll ends and every call fails, as for `remove`, and later calls fail
    /// `Offline`, so the HTTP server isn't kept waiting on a poll.
    pub fn close(&self) {
        let lines = {
            let mut state = self.lock();
            state.closed = true;
            std::mem::take(&mut state.lines)
        };
        lines.into_values().for_each(end);
    }
}

/// Fails a removed line's calls and wakes its polls, which then find it gone.
fn end(line: Line) {
    // An error means that caller is gone already.
    for (_, answered) in line.queued {
        let _ = answered.send(Err(RelayError::Offline));
    }
    for (_, answered) in line.handed {
        let _ = answered.send(Err(RelayError::NoAnswer));
    }
    line.wake.notify_waiters();
}

#[cfg(test)]
mod tests {
    use director_machine::Outcome;

    use super::*;

    const LAPTOP: i64 = 1;
    const DESKTOP: i64 = 2;
    const POLL: Duration = Duration::from_secs(25);
    const TOOL: Duration = Duration::from_secs(60);

    fn list() -> Op {
        Op::ListFolder { path: None }
    }

    fn ran(text: &str) -> Answer {
        Answer::Ran(Outcome::ok(text.to_owned()))
    }

    /// The machine polls once with nothing waiting, so it counts as online.
    async fn online(relay: &Relay, machine: i64) {
        let polled = relay.take(machine, Duration::ZERO).await;
        assert_eq!(polled.map(|r| r.len()), Some(0));
    }

    /// How many times the waits below let spawned tasks run before failing the test. A time
    /// limit would never fire: yielding keeps the paused clock from moving.
    const TURNS: usize = 10_000;

    /// Lets spawned calls run until `n` requests wait for `machine` to take them.
    async fn until_queued(relay: &Relay, machine: i64, n: usize) {
        for _ in 0..TURNS {
            if relay
                .lock()
                .lines
                .get(&machine)
                .map_or(0, |line| line.queued.len())
                >= n
            {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("{n} requests weren't queued for machine {machine} within {TURNS} turns");
    }

    /// Lets a spawned poll run until it has started waiting on `machine`'s line.
    async fn until_polling(relay: &Relay, machine: i64) {
        for _ in 0..TURNS {
            if relay.lock().lines.contains_key(&machine) {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("machine {machine}'s poll didn't start within {TURNS} turns");
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_handed_over_and_answered_returns_the_answer() {
        let relay = Arc::new(Relay::default());
        online(&relay, LAPTOP).await;
        let call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        // A poll waiting when the request arrives gets it at once.
        let taken = relay.take(LAPTOP, POLL).await.unwrap();
        assert_eq!(taken.len(), 1);
        assert!(matches!(taken[0].op, Op::ListFolder { path: None }));
        let reply = Reply {
            id: taken[0].id,
            answer: ran("done"),
        };
        assert!(relay.answer(LAPTOP, reply));
        let Ok(Answer::Ran(outcome)) = call.await.unwrap() else {
            panic!("answered");
        };
        assert_eq!(outcome.output, "done");
    }

    #[tokio::test(start_paused = true)]
    async fn a_machine_that_hasnt_polled_lately_is_offline_and_nothing_is_queued() {
        let relay = Relay::default();
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
        online(&relay, LAPTOP).await;
        assert!(relay.is_online(LAPTOP));
        tokio::time::advance(ONLINE_FOR).await;
        assert!(!relay.is_online(LAPTOP));
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
        // Neither call left a request behind for the next poll.
        let polled = relay.take(LAPTOP, Duration::ZERO).await.unwrap();
        assert!(polled.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_never_handed_over_is_offline_and_one_handed_over_is_no_answer() {
        let relay = Relay::default();
        online(&relay, LAPTOP).await;
        // Online, but it never polls again: not handed over, so not run.
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
        assert!(relay.take(LAPTOP, Duration::ZERO).await.unwrap().is_empty());

        // Handed over, never answered: it may have run. A late answer is refused.
        let (result, taken) = tokio::join!(relay.call(LAPTOP, list(), TOOL), async {
            relay.take(LAPTOP, POLL).await.unwrap()
        });
        assert_eq!(result.err(), Some(RelayError::NoAnswer));
        let late = Reply {
            id: taken[0].id,
            answer: ran("late"),
        };
        assert!(!relay.answer(LAPTOP, late));
    }

    #[tokio::test(start_paused = true)]
    async fn a_poll_waits_for_work_then_comes_back_empty() {
        let relay = Relay::default();
        let started = Instant::now();
        assert_eq!(relay.take(LAPTOP, POLL).await.map(|r| r.len()), Some(0));
        assert_eq!(started.elapsed(), POLL);
        assert!(relay.is_online(LAPTOP), "seen at the end of its poll");
    }

    #[tokio::test(start_paused = true)]
    async fn a_machine_takes_at_most_64_requests_and_only_answers_its_own() {
        let relay = Arc::new(Relay::default());
        online(&relay, LAPTOP).await;
        online(&relay, DESKTOP).await;
        let calls: Vec<_> = (0..MAX_PENDING)
            .map(|_| {
                let relay = Arc::clone(&relay);
                tokio::spawn(async move { relay.call(LAPTOP, list(), TOOL).await })
            })
            .collect();
        until_queued(&relay, LAPTOP, MAX_PENDING).await;
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Busy)
        );
        // Another machine's queue is its own.
        let desktop = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(DESKTOP, list(), TOOL).await }
        });
        let taken = relay.take(LAPTOP, POLL).await.unwrap();
        assert_eq!(taken.len(), MAX_PENDING);
        let desktops = relay.take(DESKTOP, POLL).await.unwrap();
        // The desktop can't answer the laptop's requests, nor the laptop the desktop's.
        let stolen = Reply {
            id: taken[0].id,
            answer: ran("stolen"),
        };
        assert!(!relay.answer(DESKTOP, stolen));
        let crossed = Reply {
            id: desktops[0].id,
            answer: ran("crossed"),
        };
        assert!(!relay.answer(LAPTOP, crossed));
        for request in taken {
            let reply = Reply {
                id: request.id,
                answer: ran("ok"),
            };
            assert!(relay.answer(LAPTOP, reply));
        }
        for call in calls {
            assert!(matches!(call.await.unwrap(), Ok(Answer::Ran(_))));
        }
        let reply = Reply {
            id: desktops[0].id,
            answer: ran("desk"),
        };
        assert!(relay.answer(DESKTOP, reply));
        assert!(matches!(desktop.await.unwrap(), Ok(Answer::Ran(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn removing_a_machine_ends_its_poll_and_fails_its_calls_by_where_they_were() {
        let relay = Arc::new(Relay::default());
        online(&relay, LAPTOP).await;
        let handed = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        assert_eq!(relay.take(LAPTOP, POLL).await.unwrap().len(), 1);
        let queued = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        until_queued(&relay, LAPTOP, 1).await;

        relay.remove(LAPTOP);
        assert_eq!(handed.await.unwrap().err(), Some(RelayError::NoAnswer));
        assert_eq!(queued.await.unwrap().err(), Some(RelayError::Offline));
        assert!(!relay.is_online(LAPTOP));

        // A poll waiting when its machine is removed ends.
        let waiting = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.take(DESKTOP, POLL).await }
        });
        until_polling(&relay, DESKTOP).await;
        relay.remove(DESKTOP);
        assert!(waiting.await.unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn closing_ends_every_poll_and_refuses_new_calls() {
        let relay = Arc::new(Relay::default());
        let poll = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.take(LAPTOP, POLL).await }
        });
        until_polling(&relay, LAPTOP).await;
        relay.close();
        assert!(poll.await.unwrap().is_none());
        assert!(relay.take(LAPTOP, POLL).await.is_none());
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
    }
}
