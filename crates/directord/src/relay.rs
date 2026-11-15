//! The relay between chats and machines elsewhere. Each machine running `director-machine` keeps
//! one link open to this daemon (`machines::serve_link`). A request for a machine waits here until
//! its link takes it to write (`Link::next`), and its caller waits for the answer (`call`). Whether
//! the link took the request decides what a missing answer means: not taken, it didn't run; taken,
//! it may have run, in part or in full. Nothing is retried.
//!
//! In memory only: after a restart machines connect again, and a call that was waiting is answered
//! by `chat_store::repair` ("outcome unknown" for a write).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use director_machine::protocol::{Answer, Op, Reply, Request};
use tokio::sync::{Notify, oneshot};

/// Most requests one machine has waiting to be taken, or taken and unanswered.
const MAX_PENDING: usize = 64;

/// Why `call` has no answer.
#[derive(Debug, PartialEq, Eq)]
pub enum RelayError {
    /// The machine's link never took the request: it had no link open, or the link closed or the
    /// machine was removed first. Nothing ran.
    Offline,
    /// `MAX_PENDING` requests were already waiting for the machine. Nothing ran.
    Busy,
    /// The machine's link took the request, and no answer came in time, or the link closed or
    /// the machine was removed first: it may have run.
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
    /// The machines with a link open.
    lines: HashMap<i64, Line>,
    next_id: u64,
    /// Numbers links, so an older link's end leaves the line of the newer one that replaced it.
    next_link: u64,
    /// Set at shutdown: links end and calls fail `Offline`.
    closed: bool,
}

/// A machine's open link and its requests.
struct Line {
    link: u64,
    /// Not taken yet, oldest first.
    queued: VecDeque<(Request, Answered)>,
    /// Taken, waiting for their answer.
    handed: HashMap<u64, Answered>,
    /// Wakes the link's writer: a request is queued, or the line is gone or replaced.
    wake: Arc<Notify>,
}

/// The writing end of a machine's link: what the task that writes to the machine holds. While it
/// is held the machine is online; dropping it closes the line, as for `Relay::remove`.
pub struct Link<'a> {
    relay: &'a Relay,
    machine: i64,
    link: u64,
}

impl Relay {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Nothing that could panic runs while the lock is held.
        self.state
            .lock()
            .expect("the relay's lock is never poisoned")
    }

    /// Machine `machine`'s link opened. A link it had open already is replaced: requests that one
    /// hadn't taken wait for this one, and those it had taken fail `NoAnswer`.
    pub fn open(&self, machine: i64) -> Link<'_> {
        let mut state = self.lock();
        state.next_link += 1;
        let link = state.next_link;
        let mut line = Line {
            link,
            queued: VecDeque::new(),
            handed: HashMap::new(),
            wake: Arc::new(Notify::new()),
        };
        if let Some(older) = state.lines.remove(&machine) {
            line.queued = older.queued;
            for (_, answered) in older.handed {
                // An error means that caller is gone already.
                let _ = answered.send(Err(RelayError::NoAnswer));
            }
            older.wake.notify_waiters();
        }
        if !state.closed {
            state.lines.insert(machine, line);
        }
        Link {
            relay: self,
            machine,
            link,
        }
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
            let Some(line) = state.lines.get_mut(&machine) else {
                return Err(RelayError::Offline);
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
        // Answered, or failed by a line's end, between the timeout and the lock: both send under
        // the lock, so the result is in the channel.
        answer.try_recv().unwrap_or(Err(RelayError::NoAnswer))
    }

    /// Hands `reply` from `machine` to the call waiting for it. False when none of `machine`'s
    /// taken requests has its id: answered already, given up on, or never this machine's.
    pub fn answer(&self, machine: i64, reply: Reply) -> bool {
        let mut state = self.lock();
        let Some(answered) = state
            .lines
            .get_mut(&machine)
            .and_then(|line| line.handed.remove(&reply.id))
        else {
            return false;
        };
        // An error means the caller is gone (its turn was dropped): nobody wants the answer.
        let _ = answered.send(Ok(reply.answer));
        true
    }

    /// Whether `machine` has a link open, so requests reach it.
    pub fn is_online(&self, machine: i64) -> bool {
        self.lock().lines.contains_key(&machine)
    }

    /// Forgets `machine`, which was removed: its link ends, requests it hadn't taken fail
    /// `Offline`, and taken ones `NoAnswer`.
    pub fn remove(&self, machine: i64) {
        let Some(line) = self.lock().lines.remove(&machine) else {
            return;
        };
        end(line);
    }

    /// Shutdown: every link ends and every call fails, as for `remove`, and later calls fail
    /// `Offline`.
    pub fn close(&self) {
        let lines = {
            let mut state = self.lock();
            state.closed = true;
            std::mem::take(&mut state.lines)
        };
        lines.into_values().for_each(end);
    }
}

impl Link<'_> {
    /// The requests waiting for the machine, oldest first, now taken: waits for one when there
    /// are none. `None` once this link is no longer the machine's (removed, replaced, or the relay
    /// closed). Cancel-safe: requests are taken only in the poll that returns them.
    pub async fn next(&self) -> Option<Vec<Request>> {
        let wake = {
            let state = self.relay.lock();
            let line = state.lines.get(&self.machine)?;
            if line.link != self.link {
                return None;
            }
            Arc::clone(&line.wake)
        };
        loop {
            // Registered before looking, so a request queued after the look still wakes it.
            let woken = wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            {
                let mut state = self.relay.lock();
                let line = state
                    .lines
                    .get_mut(&self.machine)
                    .filter(|line| line.link == self.link)?;
                if !line.queued.is_empty() {
                    let mut taken = Vec::with_capacity(line.queued.len());
                    for (request, answered) in line.queued.drain(..) {
                        line.handed.insert(request.id, answered);
                        taken.push(request);
                    }
                    return Some(taken);
                }
            }
            woken.await;
        }
    }
}

impl Drop for Link<'_> {
    fn drop(&mut self) {
        let line = {
            let mut state = self.relay.lock();
            match state.lines.get(&self.machine) {
                Some(line) if line.link == self.link => state.lines.remove(&self.machine),
                _ => None,
            }
        };
        if let Some(line) = line {
            end(line);
        }
    }
}

/// Fails a closed line's calls and wakes its link's writer, which then finds it gone.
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
    use tokio::time::Instant;

    use super::*;

    const LAPTOP: i64 = 1;
    const DESKTOP: i64 = 2;
    const TOOL: Duration = Duration::from_secs(60);

    fn list() -> Op {
        Op::ListFolder { path: None }
    }

    fn ran(text: &str) -> Answer {
        Answer::Ran(Outcome::ok(text.to_owned()))
    }

    fn reply(id: u64, text: &str) -> Reply {
        Reply {
            id,
            answer: ran(text),
        }
    }

    /// How many times the waits below let spawned tasks run before failing the test. A time
    /// limit would never fire: yielding keeps the paused clock from moving.
    const TURNS: usize = 10_000;

    /// Lets spawned calls run until `n` requests wait for `machine`'s link to take them.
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

    #[tokio::test(start_paused = true)]
    async fn a_request_taken_and_answered_returns_the_answer() {
        let relay = Arc::new(Relay::default());
        let link = relay.open(LAPTOP);
        let call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        // A link waiting when the request arrives takes it at once.
        let taken = link.next().await.unwrap();
        assert_eq!(taken.len(), 1);
        assert!(matches!(taken[0].op, Op::ListFolder { path: None }));
        assert!(relay.answer(LAPTOP, reply(taken[0].id, "done")));
        let Ok(Answer::Ran(outcome)) = call.await.unwrap() else {
            panic!("answered");
        };
        assert_eq!(outcome.output, "done");
    }

    #[tokio::test(start_paused = true)]
    async fn a_machine_without_a_link_is_offline_at_once_and_nothing_is_queued() {
        let relay = Relay::default();
        let started = Instant::now();
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
        assert_eq!(started.elapsed(), Duration::ZERO, "it didn't wait");
        let link = relay.open(LAPTOP);
        assert!(relay.is_online(LAPTOP));
        drop(link);
        assert!(!relay.is_online(LAPTOP));
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
        // Neither call left a request behind for the next link.
        let link = relay.open(LAPTOP);
        let next = tokio::time::timeout(TOOL, link.next()).await;
        assert!(next.is_err(), "nothing to take: {next:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_never_taken_is_offline_and_one_taken_is_no_answer() {
        let relay = Arc::new(Relay::default());
        let link = relay.open(LAPTOP);
        // Linked, but its link takes nothing in time: not taken, so not run, and not left queued.
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
        assert_eq!(relay.lock().lines[&LAPTOP].queued.len(), 0);

        // Taken, never answered: it may have run. A late answer is refused.
        let (result, taken) = tokio::join!(relay.call(LAPTOP, list(), TOOL), async {
            link.next().await.unwrap()
        });
        assert_eq!(result.err(), Some(RelayError::NoAnswer));
        assert!(!relay.answer(LAPTOP, reply(taken[0].id, "late")));

        // When the link closes, what it had taken may have run and what it hadn't didn't.
        let taken_call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        assert_eq!(link.next().await.unwrap().len(), 1);
        let queued_call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        until_queued(&relay, LAPTOP, 1).await;
        drop(link);
        assert_eq!(taken_call.await.unwrap().err(), Some(RelayError::NoAnswer));
        assert_eq!(queued_call.await.unwrap().err(), Some(RelayError::Offline));
        assert!(!relay.is_online(LAPTOP));
    }

    #[tokio::test(start_paused = true)]
    async fn a_newer_link_replaces_the_older_and_takes_what_it_hadnt() {
        let relay = Arc::new(Relay::default());
        // A writer waiting when its link is replaced finds it done.
        let waiting = relay.open(LAPTOP);
        let (ended, replacing) = tokio::join!(tokio::time::timeout(TOOL, waiting.next()), async {
            tokio::task::yield_now().await;
            relay.open(LAPTOP)
        });
        assert!(matches!(ended, Ok(None)), "{ended:?}");
        drop(waiting);
        drop(replacing);

        let older = relay.open(LAPTOP);
        let taken_call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        let taken = older.next().await.unwrap();
        let queued_call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        until_queued(&relay, LAPTOP, 1).await;

        let newer = relay.open(LAPTOP);
        assert_eq!(taken_call.await.unwrap().err(), Some(RelayError::NoAnswer));
        assert!(!relay.answer(LAPTOP, reply(taken[0].id, "late")));
        assert!(older.next().await.is_none(), "the older link is done");
        // The older link's end leaves the newer one's line alone.
        drop(older);
        assert!(relay.is_online(LAPTOP));
        let moved = newer.next().await.unwrap();
        assert!(relay.answer(LAPTOP, reply(moved[0].id, "ok")));
        assert!(matches!(queued_call.await.unwrap(), Ok(Answer::Ran(_))));
        drop(newer);
        assert!(!relay.is_online(LAPTOP));
    }

    #[tokio::test(start_paused = true)]
    async fn a_machine_takes_at_most_64_requests_and_only_answers_its_own() {
        let relay = Arc::new(Relay::default());
        let laptop = relay.open(LAPTOP);
        let desktop = relay.open(DESKTOP);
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
        let desk_call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(DESKTOP, list(), TOOL).await }
        });
        let taken = laptop.next().await.unwrap();
        assert_eq!(taken.len(), MAX_PENDING);
        let desks = desktop.next().await.unwrap();
        // The desktop can't answer the laptop's requests, nor the laptop the desktop's.
        assert!(!relay.answer(DESKTOP, reply(taken[0].id, "stolen")));
        assert!(!relay.answer(LAPTOP, reply(desks[0].id, "crossed")));
        for request in taken {
            assert!(relay.answer(LAPTOP, reply(request.id, "ok")));
        }
        for call in calls {
            assert!(matches!(call.await.unwrap(), Ok(Answer::Ran(_))));
        }
        assert!(relay.answer(DESKTOP, reply(desks[0].id, "desk")));
        assert!(matches!(desk_call.await.unwrap(), Ok(Answer::Ran(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn removing_a_machine_ends_its_link_and_fails_its_calls_by_where_they_were() {
        let relay = Arc::new(Relay::default());
        let link = relay.open(LAPTOP);
        let taken = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        assert_eq!(link.next().await.unwrap().len(), 1);
        let queued = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        until_queued(&relay, LAPTOP, 1).await;
        // Its writer is waiting for the next request when the machine is removed.
        let waiting = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move {
                let link = relay.open(DESKTOP);
                link.next().await
            }
        });
        for _ in 0..TURNS {
            if relay.is_online(DESKTOP) {
                break;
            }
            tokio::task::yield_now().await;
        }

        relay.remove(LAPTOP);
        assert_eq!(taken.await.unwrap().err(), Some(RelayError::NoAnswer));
        assert_eq!(queued.await.unwrap().err(), Some(RelayError::Offline));
        assert!(!relay.is_online(LAPTOP));
        assert!(link.next().await.is_none());
        relay.remove(DESKTOP);
        assert!(waiting.await.unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn closing_ends_every_link_and_refuses_new_ones_and_new_calls() {
        let relay = Arc::new(Relay::default());
        let waiting = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move {
                let link = relay.open(LAPTOP);
                link.next().await
            }
        });
        for _ in 0..TURNS {
            if relay.is_online(LAPTOP) {
                break;
            }
            tokio::task::yield_now().await;
        }
        relay.close();
        assert!(waiting.await.unwrap().is_none());
        let late = relay.open(LAPTOP);
        assert!(!relay.is_online(LAPTOP));
        assert!(late.next().await.is_none());
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
    }
}
