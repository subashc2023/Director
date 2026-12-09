//! The relay between chats and machines elsewhere. Each machine running `director-machine` keeps
//! one link open to this daemon (`machines::serve_link`). A request for a machine waits here until
//! its link takes it to write (`Link::next`), and its caller waits for the answer (`call`), or
//! for a model call's response as the machine streams it from its model server (`stream`).
//! Whether the link took the request decides what a missing answer means: not taken, it didn't
//! run; taken, it may have run, in part or in full. Nothing is retried.
//!
//! In memory only: after a restart machines connect again, and a call that was waiting is answered
//! by `chat_store::repair` ("outcome unknown" for a write).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::poison::exit_on_poison;
use axum::body::Bytes;
use director_machine::folders::SharedFolder;
use director_machine::lock::LockState;
use director_machine::protocol::{
    Answer, Build, FromMachine, Hardware, Offered, Op, Reply, Request, Sent, ToMachine,
};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;

/// Most requests one machine has waiting to be taken, or taken and unanswered (a model call until
/// its response ends).
const MAX_PENDING: usize = 64;
/// Most shares kept for one machine, for display; a machine that reports more is cut to these.
pub const MAX_SHARES: usize = 100;
/// Pieces of a model call's response held for its reader. When they're all unread, reading the
/// machine's link waits: its model server's connection is slowed rather than the reply held here.
const BODY_PIECES: usize = 16;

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

/// Why a model call through a machine (`stream`) has no response, or its body broke off.
#[derive(Debug, PartialEq, Eq)]
pub enum StreamError {
    Relay(RelayError),
    /// The machine answered instead of making the call: it offers no models, or couldn't read
    /// the call.
    Refused(String),
    /// The call failed on the machine: its model server couldn't be reached, or the reply broke
    /// off.
    Failed(String),
    /// The call's time ran out. It is ended on the machine.
    Timeout,
}

/// A model call's response as it began on the machine: what `stream` waits for.
struct Begun {
    status: u16,
    event_stream: bool,
    retry_after: Option<Duration>,
    body: mpsc::Receiver<Piece>,
}

/// Part of a model call's body, or its end. A body whose channel closes without `End` broke off:
/// the machine's link closed.
enum Piece {
    Bytes(Bytes),
    End(Option<String>),
}

/// What waits for a taken request.
enum Waiter {
    /// A call: its answer.
    Answer(oneshot::Sender<Result<Answer, RelayError>>),
    /// A model call whose response hasn't begun.
    Head(oneshot::Sender<Result<Begun, StreamError>>),
    /// A model call whose body is arriving.
    Body(mpsc::Sender<Piece>),
}

impl Waiter {
    /// Tells the caller its request won't be answered.
    fn fail(self, err: RelayError) {
        // An error means that caller is gone already.
        match self {
            Waiter::Answer(answered) => {
                let _ = answered.send(Err(err));
            }
            Waiter::Head(started) => {
                let _ = started.send(Err(StreamError::Relay(err)));
            }
            // Its reader sees the channel close without an end.
            Waiter::Body(_) => {}
        }
    }
}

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
    /// What the machine said it offers when the link opened.
    offered: Option<Offered>,
    /// What it last said it shares (`Hello`, `Changed`), at most `MAX_SHARES`. For display
    /// only: the machine checks every path itself.
    shares: Vec<SharedFolder>,
    /// Its lock as it last reported it (`Hello`, `Changed`, an answer to an unlock or a lock, a
    /// `NeedsUnlock`), and when that was. For display, and to refuse a turn up front: the machine
    /// enforces it.
    lock: (LockState, Instant),
    /// The program it runs, as its hello said; `None` when it couldn't read its own file.
    build: Option<Build>,
    /// What it has, as its hello said; `None` from a program older than that.
    hardware: Option<Hardware>,
    /// Whether it is free for tickets by its own rules, and why not, as it last said
    /// (`FromMachine::Free`); `None` before it says, which an older program never does.
    free: Option<(bool, Option<String>)>,
    /// Not taken yet, oldest first.
    queued: VecDeque<(Request, Waiter)>,
    /// Taken, waiting for their answer or the rest of their response.
    handed: HashMap<u64, Waiter>,
    /// Model calls to end on the machine: their callers stopped waiting.
    aborts: Vec<u64>,
    /// Wakes the link's writer: something to write, or the line is gone or replaced.
    wake: Arc<Notify>,
}

/// The writing end of a machine's link: what the task that writes to the machine holds. While it
/// is held the machine is online; dropping it closes the line, as for `Relay::remove`.
pub struct Link<'a> {
    relay: &'a Relay,
    machine: i64,
    link: u64,
}

/// A model call's response from a machine, as `chat_completions::Incoming` reads it: the head,
/// then the body in order. Dropped before its end, the call is ended on the machine.
pub struct Streamed<'a> {
    relay: &'a Relay,
    machine: i64,
    id: u64,
    pub status: u16,
    pub event_stream: bool,
    pub retry_after: Option<Duration>,
    body: mpsc::Receiver<Piece>,
    /// When the call's time runs out.
    deadline: Instant,
    /// The machine said it is over, well or not: nothing to end on drop.
    over: bool,
}

impl Relay {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Nothing that could panic runs while the lock is held.
        self.state
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the relay lock"))
    }

    /// Machine `machine`'s link opened, offering `offered`. A link it had open already is
    /// replaced: requests that one hadn't taken wait for this one, and those it had taken fail
    /// `NoAnswer`.
    pub fn open(&self, machine: i64, offered: Option<Offered>) -> Link<'_> {
        let mut state = self.lock();
        state.next_link += 1;
        let link = state.next_link;
        let mut line = Line {
            link,
            offered,
            shares: Vec::new(),
            lock: (LockState::Off, Instant::now()),
            build: None,
            hardware: None,
            free: None,
            queued: VecDeque::new(),
            handed: HashMap::new(),
            aborts: Vec::new(),
            wake: Arc::new(Notify::new()),
        };
        if let Some(older) = state.lines.remove(&machine) {
            line.queued = older.queued;
            for waiter in older.handed.into_values() {
                waiter.fail(RelayError::NoAnswer);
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

    /// Queues `op` for `machine`'s link with `waiter`, under a new id.
    fn queue(&self, machine: i64, op: Op, waiter: Waiter) -> Result<u64, RelayError> {
        let mut state = self.lock();
        state.next_id += 1;
        let id = state.next_id;
        let Some(line) = state.lines.get_mut(&machine) else {
            return Err(RelayError::Offline);
        };
        if line.queued.len() + line.handed.len() >= MAX_PENDING {
            return Err(RelayError::Busy);
        }
        line.queued.push_back((Request { id, op }, waiter));
        line.wake.notify_waiters();
        Ok(id)
    }

    /// Sends `op` to `machine` and waits up to `timeout` for its answer.
    pub async fn call(
        &self,
        machine: i64,
        op: Op,
        timeout: Duration,
    ) -> Result<Answer, RelayError> {
        let (answered, mut answer) = oneshot::channel();
        let id = self.queue(machine, op, Waiter::Answer(answered))?;
        match tokio::time::timeout(timeout, &mut answer).await {
            Ok(Ok(result)) => result,
            // Every sender answers before it is dropped, so this is the relay itself going away.
            Ok(Err(_)) => Err(RelayError::NoAnswer),
            // Answered, or failed by a line's end, between the timeout and the lock: both send
            // under the lock, so the result is in the channel.
            Err(_) => match self.withdraw(machine, id) {
                Some(err) => Err(err),
                None => answer.try_recv().unwrap_or(Err(RelayError::NoAnswer)),
            },
        }
    }

    /// Asks `machine` to do `op`, whose answer streams (a model call, `Op::Model`), and returns
    /// its response once it begins. `timeout` covers it to its last byte, as a direct call's
    /// does.
    pub async fn stream(
        &self,
        machine: i64,
        op: impl Into<Op>,
        timeout: Duration,
    ) -> Result<Streamed<'_>, StreamError> {
        let deadline = Instant::now() + timeout;
        let (started, mut start) = oneshot::channel();
        let id = self
            .queue(machine, op.into(), Waiter::Head(started))
            .map_err(StreamError::Relay)?;
        let begun = match tokio::time::timeout_at(deadline, &mut start).await {
            Ok(Ok(begun)) => begun?,
            Ok(Err(_)) => return Err(StreamError::Relay(RelayError::NoAnswer)),
            Err(_) => {
                return match self.withdraw(machine, id) {
                    Some(RelayError::NoAnswer) => Err(StreamError::Timeout),
                    Some(err) => Err(StreamError::Relay(err)),
                    // It began, or failed, as time ran out.
                    None => match start.try_recv() {
                        Ok(Ok(_)) => {
                            self.withdraw(machine, id);
                            Err(StreamError::Timeout)
                        }
                        Ok(Err(err)) => Err(err),
                        Err(_) => Err(StreamError::Relay(RelayError::NoAnswer)),
                    },
                };
            }
        };
        Ok(Streamed {
            relay: self,
            machine,
            id,
            status: begun.status,
            event_stream: begun.event_stream,
            retry_after: begun.retry_after,
            body: begun.body,
            deadline,
            over: false,
        })
    }

    /// Takes request `id` back from `machine`, whose caller stopped waiting: `Offline` if its link
    /// hadn't taken it, `NoAnswer` if it had (a model call is then ended on the machine). `None`
    /// when it is in neither place: answered or failed meanwhile.
    fn withdraw(&self, machine: i64, id: u64) -> Option<RelayError> {
        let mut state = self.lock();
        let line = state.lines.get_mut(&machine)?;
        if let Some(at) = line.queued.iter().position(|(request, _)| request.id == id) {
            line.queued.remove(at);
            return Some(RelayError::Offline);
        }
        match line.handed.remove(&id)? {
            Waiter::Answer(_) => {}
            Waiter::Head(_) | Waiter::Body(_) => {
                line.aborts.push(id);
                line.wake.notify_waiters();
            }
        }
        Some(RelayError::NoAnswer)
    }

    /// Hands what `machine` sent over its link to the call waiting for it: an answer, or part of
    /// a model call's response; or keeps what it says it shares now (`Changed`). False when
    /// nothing of `machine`'s waits for it: answered or given up on already, never this
    /// machine's, or a `Hello` after the first message. Waits while the response's reader has
    /// `BODY_PIECES` unread.
    pub async fn receive(&self, machine: i64, sent: Sent) -> bool {
        let (body, piece) = match sent {
            Sent::Message(FromMachine::Changed { shares, lock }) => {
                self.set_shares(machine, shares);
                self.set_lock(machine, lock);
                return true;
            }
            Sent::Message(FromMachine::Reply(reply)) => return self.answer(machine, reply),
            Sent::Message(FromMachine::Head {
                id,
                status,
                event_stream,
                retry_after_secs,
            }) => {
                let retry_after =
                    retry_after_secs.map(|secs| Duration::from_secs(secs.min(86_400)));
                return self.begin(machine, id, status, event_stream, retry_after);
            }
            // A harness that started: its body is its CLI's lines. 200, as a model call that
            // began well.
            Sent::Message(FromMachine::Started { id }) => {
                return self.begin(machine, id, 200, false, None);
            }
            Sent::Message(FromMachine::End { id, error }) => match self.end(machine, id, &error) {
                Some(Some(body)) => (body, Piece::End(error)),
                Some(None) => return true,
                None => return false,
            },
            Sent::Body { id, bytes } => match self.body(machine, id) {
                Some(body) => (body, Piece::Bytes(bytes.into())),
                None => return false,
            },
            // `Machines` takes what a machine's MCP servers and harnesses offer, and its jobs,
            // before they get here.
            Sent::Message(
                FromMachine::Hello { .. }
                | FromMachine::Mcp { .. }
                | FromMachine::Harnesses { .. }
                | FromMachine::Jobs { .. }
                // Skipped before here; the server reads it in a later step (plans/work-queue.md,
                // step 12).
                | FromMachine::Free { .. },
            ) => return false,
        };
        // An error means the reader is gone; dropping its response ended the call (`withdraw`).
        let _ = body.send(piece).await;
        true
    }

    /// Hands `reply` from `machine` to what waits for it: a call, or a model call the machine
    /// wouldn't make.
    fn answer(&self, machine: i64, reply: Reply) -> bool {
        let mut state = self.lock();
        let Some(line) = state.lines.get_mut(&machine) else {
            return false;
        };
        let Some(waiter) = line.handed.remove(&reply.id) else {
            return false;
        };
        // What an answer says of the machine's lock, it says as of now.
        match &reply.answer {
            Answer::Lock(lock) => line.lock = (*lock, Instant::now()),
            Answer::NeedsUnlock => line.lock = (LockState::Locked, Instant::now()),
            _ => {}
        }
        // An error means the caller is gone (its turn was dropped): nobody wants the answer.
        match waiter {
            Waiter::Answer(answered) => {
                let _ = answered.send(Ok(reply.answer));
            }
            Waiter::Head(started) => {
                let why = match reply.answer {
                    Answer::Refused(why) => why,
                    _ => "its answer isn't a model's response".to_owned(),
                };
                let _ = started.send(Err(StreamError::Refused(why)));
            }
            // An answer in the middle of a response: the body breaks off.
            Waiter::Body(_) => {}
        }
        true
    }

    /// Model call `id`'s response began on `machine`.
    fn begin(
        &self,
        machine: i64,
        id: u64,
        status: u16,
        event_stream: bool,
        retry_after: Option<Duration>,
    ) -> bool {
        let mut state = self.lock();
        let Some(line) = state.lines.get_mut(&machine) else {
            return false;
        };
        let started = match line.handed.remove(&id) {
            Some(Waiter::Head(started)) => started,
            Some(other) => {
                line.handed.insert(id, other);
                return false;
            }
            None => return false,
        };
        let (pieces, body) = mpsc::channel(BODY_PIECES);
        let begun = Begun {
            status,
            event_stream,
            retry_after,
            body,
        };
        if started.send(Ok(begun)).is_ok() {
            line.handed.insert(id, Waiter::Body(pieces));
        } else {
            // Its caller stopped waiting as it began.
            line.aborts.push(id);
            line.wake.notify_waiters();
        }
        true
    }

    /// Where the next piece of model call `id`'s body from `machine` goes.
    fn body(&self, machine: i64, id: u64) -> Option<mpsc::Sender<Piece>> {
        match self.lock().lines.get(&machine)?.handed.get(&id)? {
            Waiter::Body(pieces) => Some(pieces.clone()),
            Waiter::Answer(_) | Waiter::Head(_) => None,
        }
    }

    /// Model call `id` on `machine` is over. `None` when nothing waits for it; `Some(None)` when
    /// it failed before its response began, its caller told here; else its body's channel, for
    /// the end to follow the pieces already sent.
    fn end(
        &self,
        machine: i64,
        id: u64,
        error: &Option<String>,
    ) -> Option<Option<mpsc::Sender<Piece>>> {
        let mut state = self.lock();
        let line = state.lines.get_mut(&machine)?;
        match line.handed.remove(&id)? {
            Waiter::Body(pieces) => Some(Some(pieces)),
            Waiter::Head(started) => {
                let why = error
                    .clone()
                    .unwrap_or_else(|| "it ended without a response".to_owned());
                let _ = started.send(Err(StreamError::Failed(why)));
                Some(None)
            }
            other @ Waiter::Answer(_) => {
                line.handed.insert(id, other);
                None
            }
        }
    }

    /// Whether `machine` has a link open, so requests reach it.
    pub fn is_online(&self, machine: i64) -> bool {
        self.lock().lines.contains_key(&machine)
    }

    /// What `machine` offers, while its link is open.
    pub fn offered(&self, machine: i64) -> Option<Offered> {
        self.lock().lines.get(&machine)?.offered
    }

    /// What `machine` last said it shares, while its link is open; none otherwise.
    pub fn shares(&self, machine: i64) -> Vec<SharedFolder> {
        self.lock()
            .lines
            .get(&machine)
            .map(|line| line.shares.clone())
            .unwrap_or_default()
    }

    /// How `machine`'s lock stands now, by its last report: an unlock's window shrinks by the
    /// time since, and once it's past, it's locked. `Off` while its link is closed.
    pub fn lock_state(&self, machine: i64) -> LockState {
        let state = self.lock();
        let Some(line) = state.lines.get(&machine) else {
            return LockState::Off;
        };
        match line.lock {
            (LockState::Unlocked { for_secs }, reported) => {
                match for_secs.checked_sub(reported.elapsed().as_secs()) {
                    Some(left) if left > 0 => LockState::Unlocked { for_secs: left },
                    _ => LockState::Locked,
                }
            }
            (lock, _) => lock,
        }
    }

    /// Keeps `lock` as how `machine`'s lock stands now, while its link is open.
    pub fn set_lock(&self, machine: i64, lock: LockState) {
        if let Some(line) = self.lock().lines.get_mut(&machine) {
            line.lock = (lock, Instant::now());
        }
    }

    /// The program `machine` runs, as its hello said, while its link is open; `None` otherwise,
    /// or when it couldn't read its own file.
    pub fn build(&self, machine: i64) -> Option<Build> {
        self.lock().lines.get(&machine)?.build.clone()
    }

    /// Keeps `build` as the program `machine` runs, while its link is open.
    pub fn set_build(&self, machine: i64, build: Option<Build>) {
        if let Some(line) = self.lock().lines.get_mut(&machine) {
            line.build = build;
        }
    }

    /// What `machine` has, as its hello said, while its link is open.
    pub fn hardware(&self, machine: i64) -> Option<Hardware> {
        self.lock().lines.get(&machine)?.hardware.clone()
    }

    /// Keeps `hardware` as what `machine` has, while its link is open.
    pub fn set_hardware(&self, machine: i64, hardware: Option<Hardware>) {
        if let Some(line) = self.lock().lines.get_mut(&machine) {
            line.hardware = hardware;
        }
    }

    /// Whether `machine` is free for tickets, and why not: by what it last said, while its link
    /// is open. One that hasn't said, as an older program never does, is free while online;
    /// offline or locked, it isn't.
    pub fn free(&self, machine: i64) -> (bool, Option<String>) {
        let said = match self.lock().lines.get(&machine) {
            None => return (false, Some("offline".to_owned())),
            Some(line) => line.free.clone(),
        };
        if self.lock_state(machine) == LockState::Locked {
            return (false, Some("locked".to_owned()));
        }
        said.unwrap_or((true, None))
    }

    /// Keeps what `machine` last said of whether it is free, while its link is open.
    pub fn set_free(&self, machine: i64, free: bool, why: Option<String>) {
        if let Some(line) = self.lock().lines.get_mut(&machine) {
            line.free = Some((free, why));
        }
    }

    /// Keeps `shares` as what `machine` shares now, the first `MAX_SHARES` of them, while its
    /// link is open.
    pub fn set_shares(&self, machine: i64, mut shares: Vec<SharedFolder>) {
        shares.truncate(MAX_SHARES);
        if let Some(line) = self.lock().lines.get_mut(&machine) {
            line.shares = shares;
        }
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

    /// Machines with a link open now.
    pub fn linked(&self) -> usize {
        self.lock().lines.len()
    }
}

impl Link<'_> {
    /// What to write to the machine now, taken: model calls to end, then requests, oldest first.
    /// Waits when there is nothing. `None` once this link is no longer the machine's (removed,
    /// replaced, or the relay closed). Cancel-safe: it takes only in the poll that returns.
    pub async fn next(&self) -> Option<Vec<ToMachine>> {
        let wake = {
            let state = self.relay.lock();
            let line = state.lines.get(&self.machine)?;
            if line.link != self.link {
                return None;
            }
            Arc::clone(&line.wake)
        };
        loop {
            // Registered before looking, so something queued after the look still wakes it.
            let woken = wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            {
                let mut state = self.relay.lock();
                let line = state
                    .lines
                    .get_mut(&self.machine)
                    .filter(|line| line.link == self.link)?;
                if !line.aborts.is_empty() || !line.queued.is_empty() {
                    let mut taken: Vec<ToMachine> = line
                        .aborts
                        .drain(..)
                        .map(|id| ToMachine::Abort { id })
                        .collect();
                    for (request, waiter) in line.queued.drain(..) {
                        line.handed.insert(request.id, waiter);
                        taken.push(ToMachine::Request(request));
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

impl Streamed<'_> {
    /// Its request's id: what a write to a harness names (`Op::HarnessWrite`).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The body's next piece; `None` once it has all arrived.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, StreamError> {
        if self.over {
            return Ok(None);
        }
        let piece = match tokio::time::timeout_at(self.deadline, self.body.recv()).await {
            Ok(piece) => piece,
            Err(_) => return Err(StreamError::Timeout),
        };
        match piece {
            Some(Piece::Bytes(bytes)) => Ok(Some(bytes)),
            Some(Piece::End(error)) => {
                self.over = true;
                match error {
                    None => Ok(None),
                    Some(why) => Err(StreamError::Failed(why)),
                }
            }
            None => {
                self.over = true;
                Err(StreamError::Relay(RelayError::NoAnswer))
            }
        }
    }
}

impl Drop for Streamed<'_> {
    fn drop(&mut self) {
        if !self.over {
            self.relay.withdraw(self.machine, self.id);
        }
    }
}

/// Fails a closed line's calls and wakes its link's writer, which then finds it gone.
fn end(line: Line) {
    for (_, waiter) in line.queued {
        waiter.fail(RelayError::Offline);
    }
    for waiter in line.handed.into_values() {
        waiter.fail(RelayError::NoAnswer);
    }
    line.wake.notify_waiters();
}

#[cfg(test)]
mod tests {
    use director_machine::Outcome;
    use director_machine::protocol::ModelCall;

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

    /// A machine's lock, by its last report: an unlock counts down, then reads as locked; a
    /// `NeedsUnlock` answer says it's locked; offline, it's off. Locked, it isn't free.
    #[tokio::test(start_paused = true)]
    async fn a_line_keeps_its_machines_lock_and_counts_an_unlock_down() {
        use director_machine::lock::LockState;

        let relay = Relay::default();
        assert_eq!(relay.lock_state(LAPTOP), LockState::Off);
        let link = relay.open(LAPTOP, None);
        let changed = FromMachine::Changed {
            shares: vec![],
            lock: LockState::Unlocked { for_secs: 100 },
        };
        assert!(relay.receive(LAPTOP, Sent::Message(changed)).await);
        tokio::time::advance(Duration::from_secs(40)).await;
        assert_eq!(
            relay.lock_state(LAPTOP),
            LockState::Unlocked { for_secs: 60 }
        );
        tokio::time::advance(Duration::from_secs(60)).await;
        assert_eq!(relay.lock_state(LAPTOP), LockState::Locked);
        // A locked machine takes no tickets.
        assert_eq!(relay.free(LAPTOP), (false, Some("locked".to_owned())));

        // An answer that says it's locked, or how it stands, is kept.
        relay.set_lock(LAPTOP, LockState::Unlocked { for_secs: 50 });
        assert_eq!(relay.free(LAPTOP), (true, None));
        let asked = relay.call(LAPTOP, list(), TOOL);
        tokio::pin!(asked);
        let taken = tokio::select! {
            taken = link.next() => taken.unwrap(),
            _ = &mut asked => panic!("answered before it was taken"),
        };
        let ToMachine::Request(request) = &taken[0] else {
            panic!("a request");
        };
        let needs_unlock = Reply {
            id: request.id,
            answer: Answer::NeedsUnlock,
        };
        assert!(
            relay
                .receive(LAPTOP, Sent::Message(FromMachine::Reply(needs_unlock)))
                .await
        );
        assert!(matches!(asked.await, Ok(Answer::NeedsUnlock)));
        assert_eq!(relay.lock_state(LAPTOP), LockState::Locked);
        drop(link);
        assert_eq!(relay.lock_state(LAPTOP), LockState::Off);
    }

    #[tokio::test]
    async fn a_line_keeps_what_its_machine_last_said_it_shares_while_linked() {
        let relay = Relay::default();
        let share = |n: usize| SharedFolder {
            path: format!("/s/{n}"),
            whole_drive: false,
        };
        // Not linked: nothing kept.
        relay.set_shares(LAPTOP, vec![share(0)]);
        assert_eq!(relay.shares(LAPTOP), []);
        let link = relay.open(LAPTOP, None);
        relay.set_shares(LAPTOP, (0..=MAX_SHARES).map(share).collect());
        assert_eq!(relay.shares(LAPTOP).len(), MAX_SHARES);
        let changed = FromMachine::Changed {
            shares: vec![share(7)],
            lock: director_machine::lock::LockState::Off,
        };
        assert!(relay.receive(LAPTOP, Sent::Message(changed)).await);
        assert_eq!(relay.shares(LAPTOP), [share(7)]);
        // Offline, it shows none.
        drop(link);
        assert_eq!(relay.shares(LAPTOP), []);
    }

    fn reply(id: u64, text: &str) -> Reply {
        Reply {
            id,
            answer: ran(text),
        }
    }

    /// The requests in what a link took, which must be requests only.
    fn requests(taken: Option<Vec<ToMachine>>) -> Vec<Request> {
        taken
            .expect("the link is open")
            .into_iter()
            .map(|written| match written {
                ToMachine::Request(request) => request,
                ToMachine::Abort { id } => panic!("abort {id}"),
            })
            .collect()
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
        let link = relay.open(LAPTOP, None);
        let call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        // A link waiting when the request arrives takes it at once.
        let taken = requests(link.next().await);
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
        let link = relay.open(LAPTOP, None);
        assert!(relay.is_online(LAPTOP));
        drop(link);
        assert!(!relay.is_online(LAPTOP));
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
        // Neither call left a request behind for the next link.
        let link = relay.open(LAPTOP, None);
        let next = tokio::time::timeout(TOOL, link.next()).await;
        assert!(next.is_err(), "nothing to take: {next:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_never_taken_is_offline_and_one_taken_is_no_answer() {
        let relay = Arc::new(Relay::default());
        let link = relay.open(LAPTOP, None);
        // Linked, but its link takes nothing in time: not taken, so not run, and not left queued.
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
        assert_eq!(relay.lock().lines[&LAPTOP].queued.len(), 0);

        // Taken, never answered: it may have run. A late answer is refused.
        let (result, taken) = tokio::join!(relay.call(LAPTOP, list(), TOOL), async {
            requests(link.next().await)
        });
        assert_eq!(result.err(), Some(RelayError::NoAnswer));
        assert!(!relay.answer(LAPTOP, reply(taken[0].id, "late")));

        // When the link closes, what it had taken may have run and what it hadn't didn't.
        let taken_call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        assert_eq!(requests(link.next().await).len(), 1);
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
        let waiting = relay.open(LAPTOP, None);
        let (ended, replacing) = tokio::join!(tokio::time::timeout(TOOL, waiting.next()), async {
            tokio::task::yield_now().await;
            relay.open(LAPTOP, None)
        });
        assert!(matches!(ended, Ok(None)), "{ended:?}");
        drop(waiting);
        drop(replacing);

        let older = relay.open(LAPTOP, None);
        let taken_call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        let taken = requests(older.next().await);
        let queued_call = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        until_queued(&relay, LAPTOP, 1).await;

        let newer = relay.open(LAPTOP, None);
        assert_eq!(taken_call.await.unwrap().err(), Some(RelayError::NoAnswer));
        assert!(!relay.answer(LAPTOP, reply(taken[0].id, "late")));
        assert!(older.next().await.is_none(), "the older link is done");
        // The older link's end leaves the newer one's line alone.
        drop(older);
        assert!(relay.is_online(LAPTOP));
        let moved = requests(newer.next().await);
        assert!(relay.answer(LAPTOP, reply(moved[0].id, "ok")));
        assert!(matches!(queued_call.await.unwrap(), Ok(Answer::Ran(_))));
        drop(newer);
        assert!(!relay.is_online(LAPTOP));
    }

    #[tokio::test(start_paused = true)]
    async fn a_machine_takes_at_most_64_requests_and_only_answers_its_own() {
        let relay = Arc::new(Relay::default());
        let laptop = relay.open(LAPTOP, None);
        let desktop = relay.open(DESKTOP, None);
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
        let taken = requests(laptop.next().await);
        assert_eq!(taken.len(), MAX_PENDING);
        let desks = requests(desktop.next().await);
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
        let link = relay.open(LAPTOP, None);
        let taken = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        assert_eq!(requests(link.next().await).len(), 1);
        let queued = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move { relay.call(LAPTOP, list(), TOOL).await }
        });
        until_queued(&relay, LAPTOP, 1).await;
        // Its writer is waiting for the next request when the machine is removed.
        let waiting = tokio::spawn({
            let relay = Arc::clone(&relay);
            async move {
                let link = relay.open(DESKTOP, None);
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
                let link = relay.open(LAPTOP, None);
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
        let late = relay.open(LAPTOP, None);
        assert!(!relay.is_online(LAPTOP));
        assert!(late.next().await.is_none());
        assert_eq!(
            relay.call(LAPTOP, list(), TOOL).await.err(),
            Some(RelayError::Offline)
        );
    }

    const MODEL: Duration = Duration::from_secs(120);

    fn complete() -> ModelCall {
        ModelCall::Complete {
            body: r#"{"model":"m"}"#.to_owned(),
        }
    }

    /// The one request `link` takes next, which must be a model call.
    async fn taken_model_call(link: &Link<'_>) -> u64 {
        match &link.next().await.unwrap()[..] {
            [
                ToMachine::Request(Request {
                    id,
                    op: Op::Model { .. },
                }),
            ] => *id,
            other => panic!("{other:?}"),
        }
    }

    fn head(id: u64, status: u16) -> Sent {
        Sent::Message(FromMachine::Head {
            id,
            status,
            event_stream: true,
            retry_after_secs: Some(7),
        })
    }

    fn piece(id: u64, text: &str) -> Sent {
        Sent::Body {
            id,
            bytes: text.as_bytes().to_vec(),
        }
    }

    fn end(id: u64, error: Option<&str>) -> Sent {
        Sent::Message(FromMachine::End {
            id,
            error: error.map(str::to_owned),
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_model_call_streams_its_head_then_its_body_in_order_then_its_end() {
        let relay = Relay::default();
        let link = relay.open(
            LAPTOP,
            Some(Offered {
                window: Some(32_768),
            }),
        );
        assert_eq!(
            relay.offered(LAPTOP),
            Some(Offered {
                window: Some(32_768)
            })
        );
        let (streamed, ()) = tokio::join!(relay.stream(LAPTOP, complete(), MODEL), async {
            let id = taken_model_call(&link).await;
            // Another machine can't start, feed or end it.
            assert!(!relay.receive(DESKTOP, head(id, 200)).await);
            assert!(relay.receive(LAPTOP, head(id, 200)).await);
            assert!(!relay.receive(DESKTOP, piece(id, "stolen")).await);
            assert!(relay.receive(LAPTOP, piece(id, "one ")).await);
            assert!(relay.receive(LAPTOP, piece(id, "two")).await);
            assert!(relay.receive(LAPTOP, end(id, None)).await);
        });
        let mut streamed = streamed.unwrap();
        assert_eq!(
            (streamed.status, streamed.event_stream, streamed.retry_after),
            (200, true, Some(Duration::from_secs(7)))
        );
        let mut body = Vec::new();
        while let Some(bytes) = streamed.chunk().await.unwrap() {
            body.extend_from_slice(&bytes);
        }
        assert_eq!(body, b"one two");
        drop(streamed);
        // Ended well, so nothing is aborted.
        let next = tokio::time::timeout(TOOL, link.next()).await;
        assert!(next.is_err(), "nothing to write: {next:?}");
    }

    /// A harness streams as a model call does, beginning with `Started`: its CLI's lines, then
    /// its end, which may carry its error.
    #[tokio::test(start_paused = true)]
    async fn a_harness_streams_its_lines_from_its_start_to_its_end() {
        use director_machine::harness_runs::Launch;

        let relay = Relay::default();
        let link = relay.open(LAPTOP, None);
        let harness = Op::Harness {
            folders: vec!["/work".to_owned()],
            launch: Box::new(Launch::Codex),
        };
        let (streamed, ()) = tokio::join!(relay.stream(LAPTOP, harness, MODEL), async {
            let id = match &link.next().await.unwrap()[..] {
                [
                    ToMachine::Request(Request {
                        id,
                        op: Op::Harness { .. },
                    }),
                ] => *id,
                other => panic!("{other:?}"),
            };
            let started = Sent::Message(FromMachine::Started { id });
            assert!(
                !relay
                    .receive(DESKTOP, Sent::Message(FromMachine::Started { id }))
                    .await
            );
            assert!(relay.receive(LAPTOP, started).await);
            assert!(relay.receive(LAPTOP, piece(id, "{\"a\":1}\n")).await);
            assert!(
                relay
                    .receive(LAPTOP, end(id, Some("it exited (exit code: 1)")))
                    .await
            );
        });
        let mut streamed = streamed.unwrap();
        assert_eq!(
            streamed.chunk().await.unwrap().unwrap(),
            &b"{\"a\":1}\n"[..]
        );
        let err = streamed.chunk().await.unwrap_err();
        assert_eq!(
            err,
            StreamError::Failed("it exited (exit code: 1)".to_owned())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_model_call_dropped_before_its_end_is_aborted_on_the_machine() {
        let relay = Relay::default();
        let link = relay.open(LAPTOP, None);
        let (streamed, id) = tokio::join!(relay.stream(LAPTOP, complete(), MODEL), async {
            let id = taken_model_call(&link).await;
            assert!(relay.receive(LAPTOP, head(id, 200)).await);
            assert!(relay.receive(LAPTOP, piece(id, "par")).await);
            id
        });
        let mut streamed = streamed.unwrap();
        assert_eq!(streamed.chunk().await.unwrap().unwrap(), &b"par"[..]);
        drop(streamed);
        match &link.next().await.unwrap()[..] {
            [ToMachine::Abort { id: aborted }] => assert_eq!(*aborted, id),
            other => panic!("{other:?}"),
        }
        // What the machine sends after is nobody's.
        assert!(!relay.receive(LAPTOP, piece(id, "tial")).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_model_call_refused_failed_cut_off_or_out_of_time_says_which() {
        let relay = Arc::new(Relay::default());
        let link = relay.open(LAPTOP, None);

        // The machine won't make it.
        let (refused, ()) = tokio::join!(relay.stream(LAPTOP, complete(), MODEL), async {
            let id = taken_model_call(&link).await;
            let refused = Reply {
                id,
                answer: Answer::Refused("this machine offers no models".to_owned()),
            };
            assert!(
                relay
                    .receive(LAPTOP, Sent::Message(FromMachine::Reply(refused)))
                    .await
            );
        });
        assert_eq!(
            refused.err(),
            Some(StreamError::Refused(
                "this machine offers no models".to_owned()
            ))
        );

        // Its model server can't be reached: an end with no head.
        let (failed, ()) = tokio::join!(relay.stream(LAPTOP, complete(), MODEL), async {
            let id = taken_model_call(&link).await;
            assert!(
                relay
                    .receive(LAPTOP, end(id, Some("connection refused")))
                    .await
            );
        });
        assert_eq!(
            failed.err(),
            Some(StreamError::Failed("connection refused".to_owned()))
        );

        // Its reply breaks off.
        let (broken, ()) = tokio::join!(relay.stream(LAPTOP, complete(), MODEL), async {
            let id = taken_model_call(&link).await;
            assert!(relay.receive(LAPTOP, head(id, 200)).await);
            assert!(relay.receive(LAPTOP, piece(id, "a")).await);
            assert!(relay.receive(LAPTOP, end(id, Some("reset"))).await);
        });
        let mut broken = broken.unwrap();
        assert_eq!(broken.chunk().await.unwrap().unwrap(), &b"a"[..]);
        assert_eq!(
            broken.chunk().await.err(),
            Some(StreamError::Failed("reset".to_owned()))
        );

        // No head in time: out of time, and ended on the machine.
        let (late, id) = tokio::join!(relay.stream(LAPTOP, complete(), MODEL), async {
            taken_model_call(&link).await
        });
        assert_eq!(late.err(), Some(StreamError::Timeout));
        match &link.next().await.unwrap()[..] {
            [ToMachine::Abort { id: aborted }] => assert_eq!(*aborted, id),
            other => panic!("{other:?}"),
        }

        // A body that stops coming runs out of time too.
        let (slow, ()) = tokio::join!(relay.stream(LAPTOP, complete(), MODEL), async {
            let id = taken_model_call(&link).await;
            assert!(relay.receive(LAPTOP, head(id, 200)).await);
        });
        let mut slow = slow.unwrap();
        assert_eq!(slow.chunk().await.err(), Some(StreamError::Timeout));
        drop(slow);

        // The link closes mid-reply: what came is read, then the break.
        let (cut, ()) = tokio::join!(relay.stream(LAPTOP, complete(), MODEL), async {
            let taken = link.next().await.unwrap();
            let id = taken
                .iter()
                .find_map(|written| match written {
                    ToMachine::Request(request) => Some(request.id),
                    ToMachine::Abort { .. } => None,
                })
                .unwrap();
            assert!(relay.receive(LAPTOP, head(id, 200)).await);
            assert!(relay.receive(LAPTOP, piece(id, "b")).await);
        });
        let mut cut = cut.unwrap();
        drop(link);
        assert_eq!(cut.chunk().await.unwrap().unwrap(), &b"b"[..]);
        assert_eq!(
            cut.chunk().await.err(),
            Some(StreamError::Relay(RelayError::NoAnswer))
        );
        // And a machine with no link is offline at once.
        assert_eq!(
            relay.stream(LAPTOP, complete(), MODEL).await.err(),
            Some(StreamError::Relay(RelayError::Offline))
        );
    }
}
