//! The Director's chat: a user's conversations (sessions) with the Director agent.
//!
//! `POST /api/sessions/:id/messages` stores the user's message and starts a turn on a background
//! task, then answers at once. The turn is a loop: send the session's conversation to its model,
//! store the reply, run the tool calls it asked for, repeat until it answers in plain text or a
//! limit is hit (`TurnLimits`). A model call that fails in a way that passes is tried again after
//! a wait, with a notice each time (`retry_wait`). Every step is appended to SQLite as it happens
//! (`chat_store`), so clients just poll and a restart loses nothing but the call in flight. A turn
//! is never resumed after a crash: that would spend money with nobody watching.
//!
//! A tool whose policy is `ask` ends the turn instead: the session stores the call's id
//! (`awaiting_call_id`) and nothing waits in memory. `POST /api/sessions/:id/decision` then
//! resumes the turn at that call (allow) or answers it with an error and ends it (deny); a new
//! message instead answers the waiting calls with "not run" (`chat_store::repair`).
//!
//! A `shell_run` call whose policy is allow is reviewed first (`sentinel`): it runs, waits for the
//! user as an ask does, or is denied with the reason, which the model sees. Three denials in a
//! row end the turn. `POST /api/sessions/:id/run-anyway` lets a denied call run once: the model
//! is asked to make it again, and the same call then runs without review.
//!
//! Sessions are independent: each has its own transcript, model and tool settings, and at most
//! one running turn. At most `MAX_TEAM_TURNS` turns of one team run at once, of which at most
//! `MAX_AGENT_TURNS` are agents', and the server's limit across all teams; a turn beyond them
//! waits for a slot (`Slots`). That bounds what many open tabs can spend, one team can't take
//! every slot, and agents can't take the user's last. Ownership is checked here, once per
//! request: a session that is someone else's is `NotFound`, the same as a missing one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use director_machine::Outcome;
use director_machine::context::LoadedContext;
use director_machine::lock::LockState;
use director_machine::protocol::{Answer, McpServer, Op};
use futures_util::{FutureExt, StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use ts_rs::TS;

use crate::agent_types::{self, HiredAs};
use crate::agents;
use crate::arena::{self, Arena};
use crate::auth::UserId;
use crate::budget;
use crate::chat_completions::{
    Call, CallOptions, ChatError, Completion, Delta, FinishReason, Message, ToolCall, ToolSpec,
    tools_json,
};
use crate::chat_store::{self, ChatEntry, NewCompaction, TurnKind};
use crate::compaction;
use crate::context::{self, ChatContext, ContextSnapshot};
use crate::db::Db;
use crate::director;
use crate::http::{ApiError, ApiErrorBody};
use crate::inference::{Ended, Inference, Route};
use crate::keys::Keys;
use crate::machines::{self, Machines, ModelAccess, OnMachine};
use crate::money::UsdNanos;
use crate::notes;
use crate::openrouter::OpenRouter;
use crate::pins;
use crate::providers::{self, Base, NotReady, ProviderDef};
use crate::sentinel::{self, DENIALS_IN_A_ROW, Sentinel, Stage, Verdict};
use crate::sessions::{
    self, AgentRef, NewSession, NewSessionReply, Paused, QueuedMessage, Role, Session,
    SessionContext, SessionDefaults, SessionState, SessionUpdate,
};
use crate::teams::{self, Team};
use crate::tiers::{self, Tier};
use crate::timers;
use crate::tools::{self, Delegation, Hire, NewAgent, Policy, Tool, ToolSettings, ToolsetInfo};
use crate::web::{self, Web};
use crate::wiki::{self, Library};
use director_machine::terminal;

mod background;
mod error;
mod export;
mod fanout;
mod harness_turn;
mod hiring;
mod live;
mod messages;
mod picking;
mod prompt;
mod settings;
mod slots;
#[cfg(test)]
mod test_support;
use self::error::*;
use self::export::*;
use self::live::*;
use self::messages::*;
use self::prompt::*;
use self::slots::*;

/// How far one turn may go before it stops and says so, and how long it waits to retry a failed
/// model call. A new message starts a new turn with fresh limits, as does a resumed one.
#[derive(Clone, Copy, Debug)]
struct TurnLimits {
    /// Model calls in one turn that got a reply, however the turn goes. Failed attempts don't
    /// count: there are at most `MODEL_ATTEMPTS` per call.
    model_calls: usize,
    /// Checked before each model call: a model call or tool call already running finishes.
    time: Duration,
    /// The wait before the first retry of a failed model call; each later one doubles
    /// (`retry_wait`).
    first_retry_wait: Duration,
}

/// 200 calls is the long end of a real coding task (pi, Claude Code and Codex set no cap); the
/// 2 hours bound what a turn nobody is watching can spend. Retries wait 2, 4, then 8 s, as pi's.
const TURN_LIMITS: TurnLimits = TurnLimits {
    model_calls: 200,
    time: Duration::from_secs(2 * 60 * 60),
    first_retry_wait: Duration::from_secs(2),
};
/// Attempts at one model call: the first and up to three retries, for errors that pass (a
/// network failure, a rate limit, a 5xx, an overloaded provider). A failed call is never retried
/// inside the wire modules, where a retry could be billed twice unseen; here each retry writes a
/// notice and Stop cuts the wait.
const MODEL_ATTEMPTS: u32 = 4;
/// The longest wait before a retry, whatever a provider's `Retry-After` asks.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60);
/// Why a chat can't use its team's keys. Only possible once an account can leave a team.
const NOT_IN_TEAM: &str = "this chat's account is no longer in the team that pays for it";
/// Why an `agents_delegate` that was running when its agent was paused (a Stop) took no effect.
const PAUSED_MEANWHILE: &str = "not run: you were paused while this call ran";
/// Why a session can't be on provider `machine` as asked.
const NEEDS_MODEL_MACHINE: &str = "a session on provider machine needs model_machine_id: one of \
                                   your machines, whose model server runs its model";
/// Why a harness worker can't run: its folders aren't on one of its account's machines.
const NO_HARNESS_MACHINE: &str = "a harness worker runs in its folders on one of your machines, and this chat's folders aren't \
     on one";
/// Why a hire can't be starred, archived or deleted by itself.
const HIRES_GO_WITH: &str = "a hired agent goes with the chat that hired it";
/// How long `Chat::delete` waits for the turns of a chat's tree to end once it stops them.
const DELETE_WAIT: Duration = Duration::from_secs(10);
/// Tool calls run from one model reply; the rest get a "not run" result.
const MAX_TOOL_CALLS_PER_REPLY: usize = 64;
/// The result of a call the user denied.
const DENIED_BY_USER: &str = "Denied by the user.";
/// Turns of one team that run at once; another waits for a slot (`Slots`).
const MAX_TEAM_TURNS: usize = 4;
/// Of those, turns an agent's message started (`Start::Woken`), so the user's own never waits
/// behind agents (`plans/foreman.md`, question 4).
const MAX_AGENT_TURNS: usize = 3;
/// Turns that run at once across all teams, unless `DIRECTOR_MAX_TURNS` says otherwise.
pub const DEFAULT_MAX_TURNS: usize = 16;
/// Longest user message, in characters. The web UI's textarea `maxLength` mirrors it.
pub const MAX_USER_CHARS: usize = 20_000;
/// How long `shutdown` lets stopped turns end before aborting them. A model call is cut at once;
/// a tool call runs to its end.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// What stopped a turn, which its notices and the calls it skips say.
#[derive(Clone, Copy, Debug, PartialEq)]
enum StopReason {
    /// The user's Stop (`Chat::stop`).
    User,
    /// The server shutting down (`Chat::shutdown`).
    Shutdown,
}

impl StopReason {
    /// How a notice of a turn it stopped begins.
    fn stopped(self) -> &'static str {
        match self {
            StopReason::User => "Stopped",
            StopReason::Shutdown => "Stopped as the server shut down",
        }
    }

    /// The notice after a call it cut whose provider reports costs.
    fn cut_unpriced(self) -> String {
        format!(
            "{} while the model was replying; the call's cost wasn't reported.",
            self.stopped()
        )
    }

    /// The result of a tool call it kept from running.
    fn not_run(self) -> &'static str {
        match self {
            StopReason::User => "not run: stopped by the user",
            StopReason::Shutdown => "not run: the server shut down",
        }
    }
}
/// Once the call in flight changes, how long an events stream lets more gather before it sends
/// it, so a fast model's tokens go out a few at a time rather than one each.
const LIVE_BATCH: Duration = Duration::from_millis(40);
/// How often an events stream reads its session for what the call in flight doesn't announce:
/// tool results, notices, the queue, the title.
const EVENTS_CHECK: Duration = Duration::from_secs(1);
/// After the followed turn ends, how long an events stream waits before reading the session: the
/// turn's task is marked finished a moment after it drops its call in flight.
const EVENTS_ENDED_WAIT: Duration = Duration::from_millis(5);
/// How often an idle events stream sends a comment, so proxies keep its connection open.
const EVENTS_KEEPALIVE: Duration = Duration::from_secs(15);
/// How long an events stream lasts before a `renew` event ends it, and the client opens it again,
/// signed in by its cookie: a stream outlives a sign-out, or a login revoked, by at most this.
const EVENTS_LIFETIME: Duration = Duration::from_secs(15 * 60);
/// How often a session list stream reads the list when nothing told it to: for chats made,
/// changed or deleted elsewhere. One query per open tab; `Chat::list_changed` covers turns.
const SESSIONS_CHECK: Duration = Duration::from_secs(5);
/// The longest the firing task (`Chat::run_timers`) sleeps before it looks at the timers again,
/// so a change of the system clock delays a timer by at most this.
const TIMER_CHECK: Duration = Duration::from_secs(60);

/// The sessions' turns. One lock guards all turn state, so "is this session busy" and claiming it
/// are one atomic step, and the lock is never held across an await.
pub struct Chat {
    db: Db,
    inference: Arc<Inference>,
    env: ToolEnv,
    turns: Mutex<Turns>,
    /// Sent when a turn starts or ends and when chats pause without one (`list_changed`): the
    /// session list streams read the list again (`SessionsFollow`).
    list_changed: watch::Sender<()>,
    /// Set once `shutdown` has stopped every turn: the session list streams end.
    closed: watch::Sender<bool>,
    /// Events streams of either kind open now (`OpenStream`), for the `load` line.
    streams: Arc<AtomicUsize>,
    /// Told when a timer is set, so the firing task (`run_timers`) looks at the timers again
    /// before it would have.
    timer_set: Notify,
}

/// What the tools and the turn loop need besides the database and the model.
struct ToolEnv {
    /// For `usage_openrouter_credits`.
    openrouter: Arc<OpenRouter>,
    /// Where file tools and folder checks run: this computer or the session's machine.
    machines: Arc<Machines>,
    /// Reviews a shell call before it runs.
    sentinel: Sentinel,
    /// `TURN_LIMITS`, except in tests.
    limits: TurnLimits,
    /// What a turn holds while it runs.
    slots: Slots,
    /// Reads web pages, for `web_fetch`.
    web: Web,
    /// LMArena's leaderboards, for `models_pick`.
    arena: Arena,
}

/// What `GET /api/sessions/:id/export` lines are: version 1.
const EXPORT_FORMAT: u32 = 1;

#[derive(Default)]
struct Turns {
    /// Sessions with a turn starting or running. A turn takes itself out as it ends; one whose
    /// task panicked is dropped on the next start.
    sessions: HashMap<i64, TurnState>,
    /// The server is shutting down (`Chat::shutdown`): no turn starts, and one whose start was
    /// already storing its message starts stopped.
    closing: bool,
}

/// `again` on either: an agent queued a message for the session meanwhile (`Chat::wake`), which
/// the turn may have passed its last chance to take; when it ends, it wakes the session again.
enum TurnState {
    /// A start is storing its user message. Held so a second start can't slip in. `stopped`: the
    /// user's Stop came meanwhile, so the turn starts stopped (`Chat::launch`).
    Starting { again: bool, stopped: bool },
    Running {
        task: JoinHandle<()>,
        /// Set to stop the turn, with why; the turn holds the receiver.
        stop: watch::Sender<Option<StopReason>>,
        /// The turn's call in flight; the turn holds the sender.
        live: watch::Receiver<Live>,
        again: bool,
    },
}

impl TurnState {
    fn is_busy(&self) -> bool {
        match self {
            TurnState::Starting { .. } => true,
            TurnState::Running { task, .. } => !task.is_finished(),
        }
    }
}

impl Turns {
    fn is_busy(&self, session: i64) -> bool {
        self.sessions.get(&session).is_some_and(TurnState::is_busy)
    }

    /// The sessions whose turn is starting or running now.
    fn busy(&self) -> HashSet<i64> {
        self.sessions
            .iter()
            .filter(|(_, turn)| turn.is_busy())
            .map(|(&id, _)| id)
            .collect()
    }

    #[cfg(test)]
    fn running(&self) -> usize {
        self.sessions.values().filter(|turn| turn.is_busy()).count()
    }
}

impl Chat {
    /// `max_turns`: the server's turn slots across all teams, at least 1.
    pub fn new(
        db: Db,
        inference: Arc<Inference>,
        openrouter: Arc<OpenRouter>,
        machines: Arc<Machines>,
        max_turns: usize,
    ) -> Self {
        Self {
            db,
            env: ToolEnv {
                openrouter,
                machines,
                sentinel: Sentinel::new(Arc::clone(&inference)),
                limits: TURN_LIMITS,
                slots: Slots::new(max_turns),
                web: Web::new(),
                arena: Arena::new(
                    reqwest::Url::parse(arena::DATASET_URL).expect("the dataset's URL parses"),
                ),
            },
            inference,
            turns: Mutex::new(Turns::default()),
            list_changed: watch::channel(()).0,
            closed: watch::channel(false).0,
            streams: Arc::default(),
            timer_set: Notify::new(),
        }
    }

    /// Turns starting or running, and of those, the ones waiting for a slot (`Slots`).
    pub fn turns_now(&self) -> (usize, usize) {
        let turns = self.lock();
        let busy = turns.sessions.values().filter(|turn| turn.is_busy());
        busy.fold((0, 0), |(running, waiting), turn| {
            let slotless = matches!(turn, TurnState::Running { live, .. } if live.borrow().waiting);
            (running + 1, waiting + usize::from(slotless))
        })
    }

    /// Events streams of either kind open now.
    pub fn streams_open(&self) -> usize {
        self.streams.load(Ordering::Relaxed)
    }

    /// The same, with other turn limits, so a test can reach one quickly.
    #[cfg(test)]
    fn with_limits(mut self, limits: TurnLimits) -> Self {
        self.env.limits = limits;
        self
    }

    /// The same, fetching pages with `web`: a test's reaches its local server.
    #[cfg(test)]
    fn with_web(mut self, web: Web) -> Self {
        self.env.web = web;
        self
    }

    /// The same, reading the leaderboards from `arena`: a test's reads its fake.
    #[cfg(test)]
    fn with_arena(mut self, arena: Arena) -> Self {
        self.env.arena = arena;
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Turns> {
        // Nothing runs while holding the lock that could panic.
        self.turns.lock().expect("chat turn lock poisoned")
    }

    /// Tells the session list streams that a session's `running` or `paused` may have changed.
    fn list_changed(&self) {
        self.list_changed.send_replace(());
    }

    /// `user`'s session `id`, or `NotFound`.
    async fn owned(&self, user: UserId, id: i64) -> Result<Session, SessionError> {
        self.db
            .call(move |conn| sessions::get(conn, user, id))
            .await?
            .ok_or(SessionError::NotFound)
    }

    /// Stops the session's running turn. A model call in flight is cut at once: its request is
    /// dropped and what had streamed is kept as the reply (see `cut_reply`). Otherwise the turn
    /// stops at its next checkpoint, before its next model call or tool call; a tool call already
    /// running runs to its end. A turn still starting starts stopped. Does nothing more when no
    /// turn is running. On an agent, it stops every agent below it the same way, and pauses them
    /// all (`Paused::Stopped`): their reports are queued and wake no one, and none starts a turn
    /// on its own until the user's next word in its chat, or a brief from the agent that hired
    /// it. An `agents_delegate` still running hires and briefs no one (`PAUSED_MEANWHILE`). Every
    /// chat it stops loses its timer (`sessions::stop_tree`), and a hire that waited on one with
    /// no turn running reports now (`settle`). Their background commands are stopped on their
    /// machines; each one's end is queued when its machine says so, and wakes no one.
    pub async fn stop(self: &Arc<Self>, user: UserId, id: i64) -> Result<(), SessionError> {
        self.owned(user, id).await?;
        // Paused before any turn is told to stop, so each sees it when it ends.
        let stopped = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let stopped = sessions::stop_tree(&tx, id)?;
                tx.commit()?;
                Ok(stopped)
            })
            .await?;
        for &session in &stopped.tree {
            self.stop_turn(session);
        }
        self.cancel_jobs(stopped.jobs);
        for session in stopped.timers {
            self.settle(session).await?;
        }
        self.list_changed();
        Ok(())
    }

    /// Cancels the timer of `user`'s session `id`, the timer line's ×. A hire that waited on it
    /// with no turn running reports its last turn now (`settle`), which wakes its hirer.
    pub async fn cancel_timer(self: &Arc<Self>, user: UserId, id: i64) -> Result<(), SessionError> {
        self.owned(user, id).await?;
        let cancelled = self.db.call(move |conn| timers::cancel(conn, id)).await?;
        if cancelled {
            self.settle(id).await?;
        }
        self.list_changed();
        Ok(())
    }

    /// Session `id` no longer waits to be woken (`sessions::waiting`), and no turn of its ended
    /// since it began to: a hire reports the turn that set its timer now, as that turn would have
    /// without it (`report`), and wakes the agent that hired it unless it is paused. Nothing while
    /// a turn starts or runs there: its end reports.
    async fn settle(self: &Arc<Self>, id: i64) -> rusqlite::Result<()> {
        let Ok(_claim) = self.reserve(id) else {
            return Ok(());
        };
        if let Some(hirer) = self.report(id).await? {
            self.wake(hirer).await?;
        }
        Ok(())
    }

    /// Deletes `user`'s chat `id`, one nobody hired, with the agents it hired (`sessions::delete`,
    /// which keeps what they spent). Stops its tree as `stop` does, then claims each chat in it as
    /// its turn ends, at most `DELETE_WAIT`, so none starts again before it's gone; nothing is
    /// deleted when one is still running by then (`StillStopping`). A following events stream
    /// ends at its next read, as for any chat it can't read.
    pub async fn delete(self: &Arc<Self>, user: UserId, id: i64) -> Result<(), SessionError> {
        if self.owned(user, id).await?.parent_id.is_some() {
            return Err(SessionError::Invalid(HIRES_GO_WITH.into()));
        }
        self.stop(user, id).await?;
        self.end_sessions(id).await?;
        let tree = self.db.call(move |conn| sessions::tree(conn, id)).await?;
        let deadline = Instant::now() + DELETE_WAIT;
        let mut held = Vec::with_capacity(tree.len());
        for session in tree {
            loop {
                match self.reserve(session) {
                    Ok(reservation) => break held.push(reservation),
                    Err(SessionError::Busy) if Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(SessionError::Busy) => return Err(SessionError::StillStopping),
                    Err(err) => return Err(err),
                }
            }
        }
        let deleted = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let deleted = sessions::delete(&tx, user, id)?;
                tx.commit()?;
                Ok(deleted)
            })
            .await?;
        // Its chats are gone: a wake that came for one meanwhile has nothing left to wake.
        {
            let mut turns = self.lock();
            for mut reservation in held {
                if let Some(id) = reservation.held.take() {
                    turns.sessions.remove(&id);
                }
            }
        }
        self.list_changed();
        match deleted {
            true => Ok(()),
            false => Err(SessionError::NotFound),
        }
    }

    /// Ends the kernels that session `id` and the agents below it may have on their machines
    /// (`Op::EndSessions`): the chat is being archived or deleted. Sent in the background: a
    /// machine that is offline ends them itself after a day unused.
    async fn end_sessions(self: &Arc<Self>, id: i64) -> rusqlite::Result<()> {
        let held = self
            .db
            .call(move |conn| sessions::with_folders(conn, &sessions::tree(conn, id)?))
            .await?;
        let machines = Arc::clone(&self.env.machines);
        tokio::spawn(async move {
            for (session, machine) in held {
                let op = Op::EndSessions {
                    owner: sessions::owner_of(session),
                };
                if let Err(err) = machines.ask(machine, op, machines::FOLDER_TIMEOUT).await {
                    tracing::info!(session, error = ?err, "couldn't end a chat's kernel");
                }
            }
        });
        Ok(())
    }

    fn stop_turn(&self, id: i64) {
        match self.lock().sessions.get_mut(&id) {
            Some(TurnState::Running { task, stop, .. }) if !task.is_finished() => {
                stop.send_replace(Some(StopReason::User));
            }
            Some(TurnState::Starting { stopped, .. }) => *stopped = true,
            _ => {}
        }
    }

    /// Claims session `id` for a turn that is about to start, or for a quick change to which
    /// branch is on screen: no other turn starts in it until the claim is dropped, or `launch`
    /// takes it over. A turn waits for its slots later, in its own task (`Slots`).
    fn reserve(self: &Arc<Self>, id: i64) -> Result<Reservation, SessionError> {
        self.reserve_or_mark(id, false)
    }

    /// `reserve`; or, while a turn is starting or running in session `id` and `mark` is set,
    /// marks it to wake the session again when it ends (`TurnState`), in the same lock hold, so
    /// no wake is lost between a turn's last look at the queue and its end. `Busy` then, and
    /// `ShuttingDown` while the server shuts down.
    fn reserve_or_mark(self: &Arc<Self>, id: i64, mark: bool) -> Result<Reservation, SessionError> {
        let mut turns = self.lock();
        if turns.closing {
            return Err(SessionError::ShuttingDown);
        }
        turns.sessions.retain(|_, turn| turn.is_busy());
        match turns.sessions.get_mut(&id) {
            Some(TurnState::Starting { again, .. } | TurnState::Running { again, .. }) => {
                *again |= mark;
                Err(SessionError::Busy)
            }
            None => {
                let starting = TurnState::Starting {
                    again: false,
                    stopped: false,
                };
                turns.sessions.insert(id, starting);
                Ok(Reservation {
                    chat: Arc::clone(self),
                    held: Some(id),
                })
            }
        }
    }

    /// Spawns the turn in the session `reservation` holds a slot for, beginning with `start`. A
    /// call just allowed (`Start::Approved`) runs without asking again.
    fn launch(self: &Arc<Self>, mut reservation: Reservation, id: i64, start: Start) {
        // Spawning and recording the task happen under one lock hold, with no await between.
        let mut turns = self.lock();
        let (again, stopped) = match turns.sessions.get(&id) {
            Some(&TurnState::Starting { again, stopped }) => (again, stopped),
            _ => (false, false),
        };
        // Reserved before the shutdown began, or stopped while it started, it starts stopped: it
        // stores that, and ends.
        let stopping = match (turns.closing, stopped) {
            (true, _) => Some(StopReason::Shutdown),
            (false, true) => Some(StopReason::User),
            (false, false) => None,
        };
        let (stop, stopped) = watch::channel(stopping);
        let (sender, live) = watch::channel(Live::default());
        let task = tokio::spawn(run_turn(Arc::clone(self), id, stopped, sender, start));
        let running = TurnState::Running {
            task,
            stop,
            live,
            again,
        };
        turns.sessions.insert(id, running);
        reservation.held = None;
        drop(turns);
        self.list_changed();
    }

    /// Starts a turn in session `id` on what agents queued for it (`chat_store::queue_from`), in
    /// an agent slot (`Start::Woken`), or, while a turn starts or runs there, marks it to wake
    /// the session again when it ends. Starts nothing while the session is paused, or waits for
    /// the user's decision on a tool call (which resumes a turn that takes the queue), or when
    /// nothing is queued: a wake the running turn already answered costs no model call. The turn
    /// counts against its tree's unattended turns (`sessions::count_unattended`); past the most,
    /// the session pauses (`Paused::Unattended`) with a notice instead. Whether a turn started,
    /// or the running one will take what is queued.
    pub(crate) async fn wake(self: &Arc<Self>, id: i64) -> rusqlite::Result<bool> {
        // Busy: the turn takes it, or wakes the session again when it ends. Shutting down: what
        // is queued waits for the next start (`wake_agents`).
        let reservation = match self.reserve_or_mark(id, true) {
            Ok(reservation) => reservation,
            Err(SessionError::Busy) => return Ok(true),
            Err(_) => return Ok(false),
        };
        let due = self
            .db
            .call(move |conn| {
                let awaiting: Option<String> = conn.query_row(
                    "SELECT awaiting_call_id FROM chat_sessions WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )?;
                Ok(awaiting.is_none()
                    && sessions::paused(conn, id)?.is_none()
                    && !chat_store::queued(conn, id)?.is_empty())
            })
            .await?;
        if !due {
            return Ok(false);
        }
        let (context, unread) = self.session_context(id).await?;
        let started = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                chat_store::repair(&tx, id)?;
                if let Err(turns) = sessions::count_unattended(&tx, id)? {
                    sessions::pause(&tx, id, Paused::Unattended)?;
                    let why = format!(
                        "Paused: agents in this chat's tree have run {turns} turns on their own \
                         since your last message there. Send a message to go on."
                    );
                    chat_store::insert_notice(&tx, id, &why)?;
                    tx.commit()?;
                    return Ok(false);
                }
                chat_store::deliver_queued(&tx, id)?;
                chat_store::refresh_context(&tx, id, context, unread)?;
                chat_store::begin_turn(&tx, id, TurnKind::Messages)?;
                tx.commit()?;
                Ok(true)
            })
            .await?;
        match started {
            true => self.launch(reservation, id, Start::Woken),
            false => self.list_changed(),
        }
        Ok(started)
    }

    /// Wakes session `id` for a message its timer or a background command queued (`wake`).
    /// When that starts no turn and the message still waits (the chat is paused, or waits for
    /// the user's decision), a hire that no longer waits for anything reports now (`settle`), as
    /// that turn would have. A message another turn took meanwhile was reported with that turn.
    async fn woken(self: &Arc<Self>, id: i64) -> rusqlite::Result<()> {
        if self.wake(id).await? {
            return Ok(());
        }
        let waits = self
            .db
            .call(move |conn| Ok(!chat_store::queued(conn, id)?.is_empty()))
            .await?;
        if waits {
            self.settle(id).await?;
        }
        Ok(())
    }

    /// The chats' timers (`timers`), from startup until the server has shut down: fires each one
    /// due and wakes its chat (`wake`), as a report wakes the agent it's for. It sleeps until the
    /// soonest is due, at most `TIMER_CHECK` at a time, and looks again at once when one is set
    /// (`timer_set`). A timer that came due while the server was down fires at the first look,
    /// saying how late it is. A wake while the server shuts down leaves its message queued, for
    /// `wake_agents` at the next start, as for a report.
    pub async fn run_timers(self: Arc<Self>) {
        let mut closed = self.closed.subscribe();
        loop {
            let wait = self.fire_timers().await.unwrap_or_else(|err| {
                tracing::error!(error = %err, "couldn't fire the chats' timers");
                TIMER_CHECK
            });
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.timer_set.notified() => {}
                // The chat holds the sender.
                _ = closed.wait_for(|closed| *closed) => return,
            }
        }
    }

    /// Fires the timers due now and wakes their chats; how long until the next one is due, at
    /// most `TIMER_CHECK`.
    async fn fire_timers(self: &Arc<Self>) -> rusqlite::Result<Duration> {
        let (fired, next) = self
            .db
            .call(|conn| {
                let tx = conn.transaction()?;
                let fired = timers::fire_due(&tx)?;
                let next = timers::next_due_in(&tx)?;
                tx.commit()?;
                Ok((fired, next))
            })
            .await?;
        if !fired.is_empty() {
            tracing::info!(chats = fired.len(), "timers fired");
        }
        for id in fired {
            if let Err(err) = self.woken(id).await {
                tracing::error!(session = id, error = %err, "couldn't wake a chat");
            }
        }
        Ok(next.map_or(TIMER_CHECK, |seconds| {
            Duration::from_secs_f64(seconds.clamp(0.0, TIMER_CHECK.as_secs_f64()))
        }))
    }

    /// At startup, once the server listens: wakes every chat an agent's message waits in, such as
    /// a report `agents::repair_interrupted` or the last shutdown queued. As any wake, it starts
    /// nothing in a paused chat or one waiting for the user's decision.
    pub async fn wake_agents(self: &Arc<Self>) -> rusqlite::Result<()> {
        let waiting: Vec<i64> = self
            .db
            .call(|conn| {
                conn.prepare(
                    "SELECT DISTINCT session_id FROM chat_queue
                     WHERE from_session_id IS NOT NULL ORDER BY session_id",
                )?
                .query_map([], |row| row.get(0))?
                .collect()
            })
            .await?;
        for id in waiting {
            self.wake(id).await?;
        }
        Ok(())
    }

    /// When session `id` is a hired agent whose own agents have all stopped working: queues the
    /// report of its turn that just ended for the agent that hired it (`agents::report`), and
    /// returns that agent, to wake, unless the user stopped this one (`Paused::Stopped`): then
    /// the report waits for its next turn. While one of its agents works, it doesn't report: that
    /// agent's report wakes it, and it reports when that turn ends. An agent that waits to be
    /// woken (`sessions::waiting`) counts as working, so it doesn't report either: it does when
    /// the turn its wake starts ends with nothing to wait for. So does one whose ask is held above
    /// this agent (`agents::waits_above`): it reports once that is decided. A session that waits
    /// on an ask an agent holds returns that agent instead, whose chat its ask was queued in when
    /// the wait began (`agents::wait`).
    async fn report(&self, id: i64) -> rusqlite::Result<Option<i64>> {
        let holder = self
            .db
            .call(move |conn| agents::ask_holder(conn, id))
            .await?;
        if holder.is_some() {
            return Ok(holder);
        }
        let found = self
            .db
            .call(move |conn| match agents::agent(conn, id)? {
                Some((agent, Some(parent))) => {
                    let hired = agents::hired_by(conn, id)?;
                    let mut waiting = sessions::waiting(conn, id)?;
                    for child in &hired {
                        waiting = waiting
                            || sessions::waiting(conn, child.id)?
                            || agents::waits_above(conn, child.id, id)?;
                    }
                    Ok(Some((agent, parent, hired, waiting)))
                }
                _ => Ok(None),
            })
            .await?;
        let Some((agent, parent, hired, waiting)) = found else {
            return Ok(None);
        };
        {
            let turns = self.lock();
            if waiting || hired.iter().any(|child| turns.is_busy(child.id)) {
                return Ok(None);
            }
        }
        let wakes = self
            .db
            .call(move |conn| {
                let Some(text) = agents::report(conn, &agent)? else {
                    return Ok(false);
                };
                chat_store::queue_from(conn, parent, agent.id, &text)?;
                Ok(sessions::paused(conn, agent.id)? != Some(Paused::Stopped))
            })
            .await?;
        Ok(wakes.then_some(parent))
    }

    /// Refuses new turns (`ShuttingDown`), stops every running turn as `stop` does, and waits up
    /// to `SHUTDOWN_GRACE` in total for them, and for starts still storing their message, to
    /// end; then aborts the rest. An aborted turn is repaired by the next message in its session.
    /// Last, it ends the session list streams. A session's events stream ends by itself, after
    /// its turn's final `state`. Runs before the server waits for its connections, which these
    /// streams would otherwise hold open for good.
    pub async fn shutdown(&self) {
        let mut changed = self.list_changed.subscribe();
        {
            let mut turns = self.lock();
            turns.closing = true;
            for turn in turns.sessions.values() {
                if let TurnState::Running { stop, .. } = turn {
                    stop.send_replace(Some(StopReason::Shutdown));
                }
            }
        }
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        // Each turn says so as it takes itself out (`list_changed`). Marked seen before the
        // look, so an end between the two still wakes the wait.
        loop {
            changed.borrow_and_update();
            if !self.lock().sessions.values().any(TurnState::is_busy) {
                break;
            }
            if let Ok(woke) = tokio::time::timeout_at(deadline, changed.changed()).await {
                woke.expect("the chat holds the sender");
            } else {
                for turn in self.lock().sessions.values() {
                    if let TurnState::Running { task, .. } = turn
                        && !task.is_finished()
                    {
                        tracing::warn!("a running chat turn didn't stop in time; aborting it");
                        task.abort();
                    }
                }
                break;
            }
        }
        self.closed.send_replace(true);
    }

    /// Turns starting or running.
    #[cfg(test)]
    fn running_turns(&self) -> usize {
        self.lock().running()
    }

    /// Waits for the session's running turn, if any, to finish on its own, at most
    /// `TEST_TURN_LIMIT`. Polls, so that `stop` keeps working while a test waits.
    #[cfg(test)]
    pub async fn wait_for_turn(&self, id: i64) {
        tokio::time::timeout(TEST_TURN_LIMIT, async {
            while self.lock().is_busy(id) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the turn ends within TEST_TURN_LIMIT");
    }

    /// Waits until no turn is running in any session, at most `TEST_TURN_LIMIT`.
    #[cfg(test)]
    pub async fn wait_idle(&self) {
        tokio::time::timeout(TEST_TURN_LIMIT, async {
            while self.running_turns() > 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("every turn ends within TEST_TURN_LIMIT");
    }
}

/// The longest a test waits for turns to end: a turn that never ends fails the test instead of
/// hanging the run. The whole suite takes about 10 s.
#[cfg(test)]
const TEST_TURN_LIMIT: Duration = Duration::from_secs(60);

/// A claimed session (`Chat::reserve`). Released on drop unless `launch` took it over: a start
/// whose future is dropped while storing (the client went away) must not leave it claimed. A
/// wake that came while it was held (`TurnState::Starting`) is passed on.
struct Reservation {
    chat: Arc<Chat>,
    held: Option<i64>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let Some(id) = self.held.take() else {
            return;
        };
        let released = self.chat.lock().sessions.remove(&id);
        self.chat.list_changed();
        if let Some(TurnState::Starting { again: true, .. }) = released {
            let chat = Arc::clone(&self.chat);
            tokio::spawn(async move {
                if let Err(err) = chat.wake(id).await {
                    tracing::error!(session = id, error = %err, "couldn't wake a chat");
                }
            });
        }
    }
}

/// What a turn cost, for the log.
struct TurnStats {
    session: i64,
    model_calls: u32,
    /// Sum of the calls that reported a cost.
    cost: UsdNanos,
    unpriced_calls: u32,
    /// The sentinel's denials since the last call that wasn't denied (`DENIALS_IN_A_ROW`).
    denials_in_a_row: u32,
}

impl TurnStats {
    /// Counts a model call that cost `cost`, when it was reported.
    fn count(&mut self, cost: Option<UsdNanos>) {
        self.model_calls += 1;
        match cost {
            // Cannot overflow: each cost is at most $9M, and 200 calls of that is under the
            // $9.2B a `UsdNanos` holds.
            Some(cost) => self.cost = self.cost.checked_add(cost).unwrap_or(self.cost),
            None => self.unpriced_calls += 1,
        }
    }
}

/// What a turn begins with.
#[derive(Debug)]
enum Start {
    /// A message just stored: call the model.
    Message,
    /// Messages agents queued, just delivered (`Chat::wake`): call the model, once the turn has
    /// an agent slot (`Slots`).
    Woken,
    /// A call just allowed, by the user (`Chat::decide`) or an agent above (`agents_decide`): run
    /// it and the reply's later calls first.
    Approved(Allowed),
    /// Only a compaction, asked for by hand (`Chat::compact`), with what the user wants its
    /// summary to keep.
    Compact(Option<String>),
}

/// A call that waited for a decision and was just allowed, and by whom.
#[derive(Debug)]
struct Allowed {
    call_id: String,
    /// The agent that allowed it, as `AgentRef` shows it; `None` when the user did.
    agent: Option<String>,
    /// The agent's note, if it gave one.
    note: Option<String>,
    /// Whether the call is a hire's. A hire reports to agents that weren't in its chat, so its
    /// call's result says who allowed it; the user's own chat isn't told what the user did.
    hired: bool,
}

impl Allowed {
    fn by(&self) -> &str {
        self.agent.as_deref().unwrap_or("the user")
    }

    /// What the call's agent is told, so it can say so: the call waited, and who allowed it, with
    /// the note as the notice in its chat shows it (`Chat::decide_for`). A note ends a sentence
    /// itself, so nothing follows it.
    fn told(&self) -> String {
        let said = self
            .note
            .as_deref()
            .map_or_else(|| ".".to_owned(), |note| format!(": {note}"));
        format!(
            "Your call waited for a decision. Allowed by {}{said}",
            self.by()
        )
    }
}

/// The turn task. Its outcome is in the transcript; the only thing left to do with a database
/// failure is to log it.
async fn run_turn(
    chat: Arc<Chat>,
    session: i64,
    stop: watch::Receiver<Option<StopReason>>,
    live: watch::Sender<Live>,
    start: Start,
) {
    let db = &chat.db;
    let mut stats = TurnStats {
        session,
        model_calls: 0,
        cost: UsdNanos::ZERO,
        unpriced_calls: 0,
        denials_in_a_row: 0,
    };
    // A compaction asked for by hand isn't work an agent reports on.
    let reports = !matches!(start, Start::Compact(_));
    // A harness chat's turns run in its CLI, on its machine.
    let provider = db
        .call(move |conn| sessions::settings(conn, session).map(|settings| settings.provider))
        .await;
    let driven = match provider.map(|provider| providers::harness_of(&provider)) {
        Ok(Some(_)) => harness_turn::drive_turn(&chat, &stop, &live, start, &mut stats).await,
        Ok(None) => drive_turn(&chat, &stop, &live, start, &mut stats).await,
        Err(err) => Err(err),
    };
    // However it ended; what is still queued waits for the next message. Left marked, the
    // session's next message still starts a turn (`Chat::send`).
    if let Err(err) = db
        .call(move |conn| chat_store::end_turn(conn, session))
        .await
    {
        tracing::error!(session, error = %err, "couldn't store that the chat turn ended");
    }
    if let Err(err) = driven {
        tracing::error!(session, error = %err, "chat turn aborted by a database error");
        if let Err(err) = notice(db, session, "The turn stopped because of a database error.").await
        {
            tracing::error!(session, error = %err, "couldn't record the database error either");
        }
    }
    let hirer = match reports {
        true => chat.report(session).await.unwrap_or_else(|err| {
            tracing::error!(session, error = %err, "couldn't report the agent's turn");
            None
        }),
        false => None,
    };
    // The turn takes itself out, so another may start. While the server shuts down, `wake`
    // starts nothing.
    let again = match chat.lock().sessions.remove(&session) {
        Some(TurnState::Running { again, .. }) => Some(again),
        _ => None,
    };
    chat.list_changed();
    if let Some(again) = again {
        let woken = hirer.into_iter().chain(again.then_some(session));
        for id in woken {
            if let Err(err) = chat.wake(id).await {
                tracing::error!(session = id, error = %err, "couldn't wake a chat");
            }
        }
    }
    tracing::info!(
        session,
        model_calls = stats.model_calls,
        cost_nanodollars = stats.cost.nanos(),
        unpriced_calls = stats.unpriced_calls,
        "chat turn finished"
    );
}

/// Runs a turn from `start`. After a call the user has just allowed (see `Chat::decide`), it
/// first answers the newest reply's calls that have no result yet, which include it, and only
/// then calls the model. Before each call, a conversation that would outgrow the model's window
/// is compacted (`compaction`), and so is one the provider refuses as too long, once a turn, and
/// one whose model asked for it in the step just answered (`context_compact`). Each step's first
/// tool result says how full the context is once it passes half (`compaction::context_note`).
async fn drive_turn(
    chat: &Arc<Chat>,
    stop: &watch::Receiver<Option<StopReason>>,
    live: &watch::Sender<Live>,
    start: Start,
    stats: &mut TurnStats,
) -> rusqlite::Result<()> {
    let Chat {
        db, inference, env, ..
    } = &**chat;
    let session = stats.session;
    let limits = env.limits;
    // Slots before anything that costs, and before the turn's time starts.
    let Some(team) = db.call(move |conn| sessions::team(conn, session)).await? else {
        return notice(
            db,
            session,
            format!("The turn didn't start: {NOT_IN_TEAM}."),
        )
        .await;
    };
    let woken = matches!(start, Start::Woken);
    let _slot = match env.slots.take(team.id, woken, live, stop).await {
        Ok(slot) => slot,
        Err(reason) => return notice(db, session, format!("{}.", reason.stopped())).await,
    };
    let mut started = Instant::now();
    let turn = Turn {
        db,
        inference,
        session,
        stop,
        live,
        first_retry_wait: limits.first_retry_wait,
    };
    match start {
        Start::Message | Start::Woken => {}
        Start::Approved(allowed) => {
            let denials = &mut stats.denials_in_a_row;
            // The step's first result was stored before it waited, with its context note; a
            // hire's allowed call's ends with who allowed it.
            let told = allowed.hired.then(|| allowed.told());
            let approved = (Some(allowed.call_id.as_str()), told);
            if !answer_pending(chat, session, stop, approved, denials).await? {
                return Ok(());
            }
        }
        Start::Compact(focus) => {
            let settings = db
                .call(move |conn| sessions::settings(conn, session))
                .await?;
            let route = match callable(&settings) {
                Ok(route) => route,
                Err(why) => return notice(db, session, why).await,
            };
            let window = window_of(inference, &route, &settings.model).await;
            let estimate = turn.estimate().await?;
            let compacted = turn
                .compact(
                    &settings,
                    &route,
                    window,
                    (focus.as_deref(), estimate),
                    stats,
                )
                .await?;
            return match compacted {
                Compacted::Done => Ok(()),
                Compacted::NothingToDo => {
                    let why = "Nothing to compact yet: the conversation is no longer than what a \
                               compaction keeps.";
                    notice(db, session, why).await
                }
                Compacted::Stopped => Ok(()),
                Compacted::Failed(why) => {
                    notice(
                        db,
                        session,
                        format!("The conversation wasn't compacted: {why}."),
                    )
                    .await
                }
                Compacted::Refused(why) => notice(db, session, why).await,
            };
        }
    }
    // A compaction since the last reply: a second in a row can't help.
    let mut compacted = false;
    // A call refused as too long has been compacted for once already this turn.
    let mut overflowed = false;
    // Model calls since the turn, or its latest round, began.
    let mut calls = 0;
    'calls: loop {
        if calls == limits.model_calls {
            let why = format!(
                "Stopped after {} model calls without a final answer. Send a message to continue.",
                limits.model_calls
            );
            return notice(db, session, why).await;
        }
        calls += 1;
        if let Some(reason) = stop_asked(stop) {
            return notice(db, session, format!("{}.", reason.stopped())).await;
        }
        if started.elapsed() >= limits.time {
            let why = format!(
                "Stopped after {} without a final answer: the turn's time limit. Send a message \
                 to continue.",
                hours_or_minutes(limits.time)
            );
            return notice(db, session, why).await;
        }
        // A compaction the model asked for (`context_compact`), now that the step's results are
        // in, and before messages sent meanwhile are delivered: they would make the ask stale.
        if !compacted
            && let Some(focus) = db
                .call(move |conn| chat_store::compaction_asked(conn, session))
                .await?
        {
            let settings = db
                .call(move |conn| sessions::settings(conn, session))
                .await?;
            let route = match callable(&settings) {
                Ok(route) => route,
                Err(why) => return notice(db, session, why).await,
            };
            let window = window_of(inference, &route, &settings.model).await;
            let estimate = turn.estimate().await?;
            match turn
                .compact(
                    &settings,
                    &route,
                    window,
                    (focus.as_deref(), estimate),
                    stats,
                )
                .await?
            {
                Compacted::Done => compacted = true,
                Compacted::NothingToDo => {
                    let why = "Nothing to compact yet: the conversation is no longer than what a \
                               compaction keeps.";
                    notice(db, session, why).await?;
                }
                Compacted::Stopped => return Ok(()),
                // Without it, the turn can still go on.
                Compacted::Failed(why) => {
                    let why = format!(
                        "The conversation wasn't compacted: {why}. The turn goes on without it."
                    );
                    notice(db, session, why).await?;
                }
                Compacted::Refused(why) => return notice(db, session, why).await,
            }
        }
        // Messages sent since the last step: the model gets them with this call. Their folders
        // aren't read again: that waits for a message sent when no turn runs.
        db.call(move |conn| {
            let tx = conn.transaction()?;
            chat_store::deliver_queued(&tx, session)?;
            tx.commit()
        })
        .await?;

        // The session's model and tool settings are read before every call, so a change made
        // during a turn applies from the next call: which tools run, not which are sent. The
        // system prompt and tools are the branch's own, as its system entry froze them; the
        // model learns of a change with the next user message.
        let (system, history, settings, route, specs, window, (estimate, limit)) = loop {
            let reading = Arc::clone(inference);
            let (system, specs, history, settings) = db
                .call(move |conn| read_request(conn, session, reading.keys()))
                .await?;
            let route = match callable(&settings) {
                Ok(route) => route,
                Err(why) => return notice(db, session, why).await,
            };
            let window = window_of(inference, &route, &settings.model).await;
            let fixed = compaction::tokens(system.chars().count())
                .saturating_add(compaction::tokens(tool_chars(&specs)));
            let estimate = db
                .call(move |conn| chat_store::context_estimate(conn, session, fixed))
                .await?;
            let limit = compaction::threshold(window, settings.options.output_limit());
            if estimate <= limit {
                break (
                    system,
                    history,
                    settings,
                    route,
                    specs,
                    window,
                    (estimate, limit),
                );
            }
            if compacted {
                let why = format!(
                    "Stopped: the conversation is still about {estimate} tokens after compacting, \
                     past the {limit} that fit {}'s window with room for its reply. Pick a \
                     model with a bigger window, or start a new chat.",
                    settings.model
                );
                return notice(db, session, why).await;
            }
            compacted = true;
            match turn
                .compact(&settings, &route, window, (None, estimate), stats)
                .await?
            {
                Compacted::Done => {}
                Compacted::NothingToDo => {
                    let why = format!(
                        "Stopped: the conversation is about {estimate} tokens, past the {limit} \
                         that fit {}'s window with room for its reply, and its newest part alone \
                         is that long. Pick a model with a bigger window.",
                        settings.model
                    );
                    return notice(db, session, why).await;
                }
                Compacted::Stopped => return Ok(()),
                Compacted::Failed(why) => {
                    let why = format!(
                        "Stopped: the conversation is too long for {}, and compacting it \
                         failed: {why}.",
                        settings.model
                    );
                    return notice(db, session, why).await;
                }
                Compacted::Refused(why) => return notice(db, session, why).await,
            }
        };
        let messages = request_messages(system, history);
        let on_delta = |delta: Delta<'_>| {
            live.send_modify(|live| match delta {
                Delta::Thinking(more) => live.thinking.push_str(more),
                Delta::Text(more) => live.text.push_str(more),
            });
        };
        let call = Call {
            model: &settings.model,
            options: call_options(session, &settings),
            messages: &messages,
            tools: &specs,
            on_delta: &on_delta,
        };
        if let Err(why) = turn.reserve(&settings, &route, estimate).await? {
            return notice(db, session, why).await;
        }
        let (reply, cut) = match turn.call_model(&route, &call).await? {
            Called::Replied(reply) => (reply, false),
            Called::Cut { cost } => (cut_reply(&live.borrow(), &settings.model, cost), true),
            Called::Stopped => return Ok(()),
            Called::Failed(ChatError::Refused { status, message })
                if !overflowed && compaction::is_overflow(status, &message) =>
            {
                // Longer than the estimate said: compact, then make the call again.
                overflowed = true;
                match turn
                    .compact(&settings, &route, window, (None, estimate), stats)
                    .await?
                {
                    Compacted::Done => continue 'calls,
                    Compacted::Stopped => return Ok(()),
                    Compacted::Refused(why) => return notice(db, session, why).await,
                    Compacted::NothingToDo | Compacted::Failed(_) => {
                        let why = format!(
                            "The model call failed: {}. Compacting the conversation didn't \
                             make room.",
                            ChatError::Refused { status, message }
                        );
                        return notice(db, session, why).await;
                    }
                }
            }
            Called::Failed(err) => {
                return notice(db, session, format!("The model call failed: {err}")).await;
            }
        };
        compacted = false;

        stats.count(reply.cost);
        let stored = reply.clone();
        let (team, provider) = (route.team.id, route.provider.id);
        let machine = route.machine.as_ref().map(|machine| machine.id);
        let entry = db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let entry = chat_store::insert_assistant(
                    &tx,
                    session,
                    Some(team),
                    provider,
                    machine,
                    &stored,
                )?;
                budget::release(&tx, session)?;
                tx.commit()?;
                Ok(entry)
            })
            .await?;
        live.send_modify(|live| live.entry = Some(entry));

        if cut {
            let reason = stop_reason(stop);
            let why = if reply.cost.is_some() {
                format!("{}.", reason.stopped())
            } else {
                reason.cut_unpriced()
            };
            return notice(db, session, why).await;
        }
        if reply.finish_reason == FinishReason::Length {
            notice(db, session, chat_store::CUT_AT_LIMIT).await?;
        }
        if reply.tool_calls.is_empty() {
            if reply.text.is_none() {
                notice(
                    db,
                    session,
                    format!(
                        "The model sent an empty reply (finish reason: {:?}).",
                        reply.finish_reason
                    ),
                )
                .await?;
            }
            // Messages sent meanwhile begin the next round, as a new message would: with fresh
            // limits. With none, the turn ends, and nothing more is queued for it.
            let more = db
                .call(move |conn| {
                    let tx = conn.transaction()?;
                    let more = chat_store::deliver_or_end(&tx, session)?;
                    tx.commit()?;
                    Ok(more)
                })
                .await?;
            if !more {
                return Ok(());
            }
            calls = 0;
            started = Instant::now();
            continue;
        }

        // Only a chat that can compact on demand is told how full its context is.
        let note = specs
            .iter()
            .any(|spec| spec.name == "context_compact")
            .then(|| compaction::context_note(estimate, limit))
            .flatten();
        let denials = &mut stats.denials_in_a_row;
        if !answer_pending(chat, session, stop, (None, note), denials).await? {
            return Ok(());
        }
    }
}

/// What the session's next model call is made from, read as one: its branch's system prompt and
/// tools (`request_head`), its history, and its settings. The turn and `Chat::next_request` both
/// build from it.
fn read_request(
    conn: &rusqlite::Connection,
    session: i64,
    keys: &Keys,
) -> rusqlite::Result<(String, Vec<ToolSpec>, Vec<Message>, sessions::Settings)> {
    let history = chat_store::history(conn, session)?;
    let settings = sessions::settings(conn, session)?;
    let (system, tools) = request_head(conn, &settings, history.frozen, keys)?;
    Ok((system, tools, history.messages, settings))
}

/// A call's messages: the system prompt, then the history.
fn request_messages(system: String, history: Vec<Message>) -> Vec<Message> {
    let mut messages = vec![Message::System(system)];
    messages.extend(history);
    messages
}

/// A call's options: the session's, with the session as the conversation its provider caches
/// prompts under.
fn call_options(session: i64, settings: &sessions::Settings) -> CallOptions {
    CallOptions {
        conversation: Some(session),
        ..settings.options
    }
}

/// What a turn's model calls work with: where they are stored, made and shown, and when they
/// stop.
struct Turn<'a> {
    db: &'a Db,
    inference: &'a Arc<Inference>,
    session: i64,
    stop: &'a watch::Receiver<Option<StopReason>>,
    live: &'a watch::Sender<Live>,
    /// `TurnLimits::first_retry_wait`.
    first_retry_wait: Duration,
}

/// How a model call, its retries included, ended.
enum Called {
    Replied(Completion),
    /// Stop cut it as it streamed: what had streamed is in `live`. `cost` as `Ended::Stopped`'s.
    Cut {
        cost: Option<UsdNanos>,
    },
    /// Stop came during a wait between attempts; a notice says so.
    Stopped,
    /// It failed in a way that doesn't pass, or on its last attempt.
    Failed(ChatError),
}

/// How a compaction ended.
enum Compacted {
    /// Stored.
    Done,
    /// The branch is no longer than what a compaction keeps (`compaction::first_kept`).
    NothingToDo,
    /// Stop came; a notice says so, and nothing was stored.
    Stopped,
    /// The summary call failed, or gave no summary: why, for a notice.
    Failed(String),
    /// The summary call wasn't made: the session's budget can't hold it (`Turn::reserve`). The
    /// notice to write.
    Refused(String),
}

impl Turn<'_> {
    /// Makes `call` on `route`, trying again after a failure that passes (`retry_wait`) with a
    /// notice each time. Each attempt has its own call number, so a client drops what a failed one
    /// streamed.
    async fn call_model(&self, route: &Route, call: &Call<'_>) -> rusqlite::Result<Called> {
        let next_call = || {
            self.live.send_replace(Live {
                call: NEXT_CALL.fetch_add(1, Ordering::Relaxed),
                ..Live::default()
            })
        };
        let mut attempt = 1;
        loop {
            next_call();
            let ended = self
                .inference
                .complete(route, call, stopped(self.stop).map(drop))
                .await;
            let err = match ended {
                Ok(Ended::Replied(reply)) => return Ok(Called::Replied(reply)),
                Ok(Ended::Stopped { cost }) => return Ok(Called::Cut { cost }),
                Err(err) => err,
            };
            tracing::warn!(session = self.session, attempt, error = %err, "model call failed");
            let Some(wait) = retry_wait(&err, attempt, self.first_retry_wait) else {
                return Ok(Called::Failed(err));
            };
            let streamed = {
                let live = self.live.borrow();
                !live.text.is_empty() || !live.thinking.is_empty()
            };
            next_call();
            let why = retry_notice(&err, wait, attempt, streamed);
            notice(self.db, self.session, why).await?;
            tokio::select! {
                () = tokio::time::sleep(wait) => attempt += 1,
                reason = stopped(self.stop) => {
                    notice(self.db, self.session, format!("{}.", reason.stopped())).await?;
                    return Ok(Called::Stopped);
                }
            }
        }
    }

    /// Holds the most the next model call can cost against the session's budget, when it has
    /// one (`budget::reserve`): a prompt of about `prompt_tokens`, and the session's reply limit.
    /// Storing the call's reply, or the turn's end, lets go of it. `Err` with the notice when the
    /// call can't be made: what it could cost isn't known, or doesn't fit what is left. The
    /// session is then paused (`Paused::Budget`), so no agent's message starts its next turn,
    /// unless only what other calls in flight hold is short: their agents' reports, once they
    /// land, start it again.
    async fn reserve(
        &self,
        settings: &sessions::Settings,
        route: &Route,
        prompt_tokens: u32,
    ) -> rusqlite::Result<Result<(), String>> {
        if settings.budget.is_none() {
            return Ok(Ok(()));
        }
        let output_tokens = settings.options.output_limit();
        let worst = self
            .inference
            .worst_case(route, &settings.model, prompt_tokens, output_tokens)
            .await;
        let session = self.session;
        let worst = match worst {
            Ok(worst) => worst,
            Err(why) => {
                self.db
                    .call(move |conn| sessions::pause(conn, session, Paused::Budget))
                    .await?;
                return Ok(Err(format!(
                    "Stopped: what a call to {} could cost isn't known, so this chat's budget \
                     can't hold it: {why}.",
                    settings.model
                )));
            }
        };
        let held = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let held = budget::reserve(&tx, session, worst)?;
                if held.as_ref().is_err_and(|short| !short.held_up) {
                    sessions::pause(&tx, session, Paused::Budget)?;
                }
                tx.commit()?;
                Ok(held)
            })
            .await?;
        Ok(held.map_err(|short| {
            // A chat with the Director's is an allowance per message (`budget`), which the
            // user's next message renews, unless one call can cost more than all of it.
            let allowance = short.agent.role == Role::Foreman;
            let (kind, per) = match allowance {
                true => ("allowance", " per message"),
                false => ("budget", ""),
            };
            let whose = if short.agent.id == session {
                format!("this chat's {kind}")
            } else {
                format!("the {kind} of {}", short.agent)
            };
            let what_next = match short.held_up {
                true => "while other calls in flight hold the rest. The next report from an \
                         agent goes on once they land, as does your next message."
                    .to_owned(),
                false if allowance && worst <= short.budget => {
                    "left. Send a message to go on.".to_owned()
                }
                false => format!("left. Raise the {kind}, then send a message to go on."),
            };
            format!(
                "Stopped: the next call could cost up to ${worst}, and {whose} of ${}{per} has \
                 ${} {what_next}",
                short.budget, short.left
            )
        }))
    }

    /// The branch's context size as the next call would send it (`chat_store::context_estimate`),
    /// for a compaction's `tokens_before`.
    async fn estimate(&self) -> rusqlite::Result<u32> {
        let session = self.session;
        let inference = Arc::clone(self.inference);
        self.db
            .call(move |conn| {
                let settings = sessions::settings(conn, session)?;
                let frozen = chat_store::frozen(conn, session)?;
                let (system, specs) = request_head(conn, &settings, frozen, inference.keys())?;
                let fixed = compaction::tokens(system.chars().count())
                    .saturating_add(compaction::tokens(tool_chars(&specs)));
                chat_store::context_estimate(conn, session, fixed)
            })
            .await
    }

    /// Compacts the branch (`compaction`): the session's model summarizes all but its newest
    /// entries, and the summary is stored in their place with a fresh system prompt. The summary
    /// streams like a reply. `window`: the model's, which the request must fit; `focus`: what
    /// the user asked the summary to keep; `tokens_before`: the estimate that set it off. A
    /// summary call that replies is counted in `stats`, and in the spend, summary or not.
    async fn compact(
        &self,
        settings: &sessions::Settings,
        route: &Route,
        window: u32,
        (focus, tokens_before): (Option<&str>, u32),
        stats: &mut TurnStats,
    ) -> rusqlite::Result<Compacted> {
        let session = self.session;
        let source = self
            .db
            .call(move |conn| chat_store::compaction_source(conn, session))
            .await?;
        let Some(source) = source else {
            return Ok(Compacted::NothingToDo);
        };
        let output_limit = settings.options.output_limit();
        let (request, omitted) = compaction::request(
            source.previous.as_deref(),
            &source.transcript,
            focus,
            window,
            output_limit,
        );
        let prompt_chars = compaction::SUMMARY_PROMPT.chars().count() + request.chars().count();
        if let Err(why) = self
            .reserve(settings, route, compaction::tokens(prompt_chars))
            .await?
        {
            return Ok(Compacted::Refused(why));
        }
        let messages = [
            Message::System(compaction::SUMMARY_PROMPT.to_owned()),
            Message::User(request),
        ];
        let on_delta = |delta: Delta<'_>| {
            self.live.send_modify(|live| match delta {
                Delta::Thinking(more) => live.thinking.push_str(more),
                Delta::Text(more) => live.text.push_str(more),
            });
        };
        let call = Call {
            model: &settings.model,
            options: CallOptions {
                conversation: Some(session),
                ..settings.options
            },
            messages: &messages,
            tools: &[],
            on_delta: &on_delta,
        };
        let reply = match self.call_model(route, &call).await? {
            Called::Replied(reply) => reply,
            Called::Cut { .. } => {
                let why = format!(
                    "{} while compacting; nothing was compacted, and the summary call's cost \
                     wasn't reported.",
                    stop_reason(self.stop).stopped()
                );
                notice(self.db, session, why).await?;
                return Ok(Compacted::Stopped);
            }
            Called::Stopped => return Ok(Compacted::Stopped),
            Called::Failed(err) => {
                return Ok(Compacted::Failed(format!("the summary call failed: {err}")));
            }
        };
        stats.count(reply.cost);
        let (team, provider) = (route.team.id, route.provider.id);
        let machine = route.machine.as_ref().map(|machine| machine.id);
        let summary = reply
            .text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let Some(summary) = summary else {
            let why = format!(
                "the model wrote no summary (finish reason: {:?})",
                reply.finish_reason
            );
            // Stored as an empty reply, so its cost counts. No request sends one
            // (`chat_store::history`), and no native content goes back to the model.
            let empty = Completion {
                text: None,
                native: None,
                ..reply
            };
            self.db
                .call(move |conn| {
                    let tx = conn.transaction()?;
                    chat_store::insert_assistant(
                        &tx,
                        session,
                        Some(team),
                        provider,
                        machine,
                        &empty,
                    )?;
                    budget::release(&tx, session)?;
                    tx.commit()
                })
                .await?;
            return Ok(Compacted::Failed(why));
        };
        let mut text = compaction::entry_text(summary, &source.transcript, omitted);
        if reply.finish_reason == FinishReason::Length {
            text.push_str("\n\n(The summary was cut off at the reply's token limit.)");
        }
        let tools = offered_tools(settings, self.inference.keys());
        if tools.iter().any(|tool| tool.name == "history_search") {
            text.push_str(compaction::RECALL_NOTE);
        }
        let new = NewCompaction {
            text,
            first_kept: source.first_kept,
            tokens_before,
            tools,
        };
        let id = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let id = chat_store::insert_compaction(
                    &tx,
                    session,
                    Some(team),
                    provider,
                    machine,
                    &reply,
                    &new,
                )?;
                budget::release(&tx, session)?;
                tx.commit()?;
                Ok(id)
            })
            .await?;
        self.live.send_modify(|live| live.entry = Some(id));
        Ok(Compacted::Done)
    }
}

/// Where a session's calls go (its team, its provider and its model's machine), or the notice
/// that says why none can be made.
fn callable(settings: &sessions::Settings) -> Result<Route, String> {
    // Only a hand-edited database, or a provider a later build dropped, gets here: the API
    // refuses providers that aren't in the registry.
    let Some(provider) = providers::find(&settings.provider) else {
        return Err(format!(
            "This session's provider ({}) is no longer available.",
            settings.provider
        ));
    };
    let Some(team) = settings.team else {
        return Err(format!("The model call wasn't made: {NOT_IN_TEAM}."));
    };
    let machine = settings
        .model_machine
        .clone()
        .map_err(|why| format!("{why}."))?;
    Ok(Route {
        team,
        provider,
        machine,
    })
}

/// `model`'s window on `route`, or `compaction::UNKNOWN_WINDOW` when it isn't known.
async fn window_of(inference: &Inference, route: &Route, model: &str) -> u32 {
    inference
        .context_window(route, model)
        .await
        .unwrap_or(compaction::UNKNOWN_WINDOW)
}

/// Finishes once the turn is stopped, with why (`stop_reason`).
async fn stopped(stop: &watch::Receiver<Option<StopReason>>) -> StopReason {
    let mut stopping = stop.clone();
    // An error means the sender is gone, which `stop_reason` takes as a stop.
    let _ = stopping.wait_for(Option::is_some).await;
    stop_reason(stop)
}

/// Why the turn was stopped, if it was: a copy, so no lock is held across an await after it.
fn stop_asked(stop: &watch::Receiver<Option<StopReason>>) -> Option<StopReason> {
    *stop.borrow()
}

/// Why the turn was stopped, once it was. A sender gone without a reason counts as the server
/// stopping; nothing drops a running turn's sender before the turn ends.
fn stop_reason(stop: &watch::Receiver<Option<StopReason>>) -> StopReason {
    stop.borrow().unwrap_or(StopReason::Shutdown)
}

/// How long to wait before trying failed attempt `attempt` (from 1) of a model call again, or
/// `None` when it isn't tried again: it was the last of `MODEL_ATTEMPTS`, or its error isn't one
/// that passes (a timeout already took up to 30 minutes; a refusal or a missing key would only
/// repeat). A rate limit's own `Retry-After` wins; otherwise the wait doubles from `first`. Never
/// longer than `MAX_RETRY_WAIT`.
fn retry_wait(err: &ChatError, attempt: u32, first: Duration) -> Option<Duration> {
    if attempt >= MODEL_ATTEMPTS {
        return None;
    }
    let wait = match err {
        ChatError::RateLimited {
            retry_after: Some(asked),
            ..
        } => *asked,
        ChatError::RateLimited { .. } | ChatError::Unavailable(_) => {
            first.saturating_mul(1 << (attempt - 1))
        }
        _ => return None,
    };
    Some(wait.min(MAX_RETRY_WAIT))
}

/// The notice before a retry. `streamed`: the failed attempt had sent some of its reply, which
/// is dropped; the provider may bill it, and its cost isn't known.
fn retry_notice(err: &ChatError, wait: Duration, attempt: u32, streamed: bool) -> String {
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    let dropped = if streamed {
        " What it had sent is dropped; the provider may still bill it."
    } else {
        ""
    };
    format!(
        "Trying the model call again in {seconds} s (attempt {} of {MODEL_ATTEMPTS}).{dropped} \
         It failed: {err}",
        attempt + 1
    )
}

/// `time` in words: whole hours as hours, anything else in minutes.
fn hours_or_minutes(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (1, 0) => "1 hour".to_owned(),
        (hours, 0) if hours > 0 => format!("{hours} hours"),
        _ => format!("{minutes} minutes"),
    }
}

/// The reply a call cut by Stop leaves: the text and thinking that had streamed (blank is
/// `None`), which is what the user saw. No tool calls: their arguments may be cut short, and a
/// stored call would need a result. No native content: a thinking block without its signature
/// can't be sent back. No token counts, and the session's `model`, since no reply reported them.
fn cut_reply(live: &Live, model: &str, cost: Option<UsdNanos>) -> Completion {
    let kept = |streamed: &str| (!streamed.trim().is_empty()).then(|| streamed.to_owned());
    Completion {
        text: kept(&live.text),
        thinking: kept(&live.thinking),
        tool_calls: Vec::new(),
        native: None,
        model: model.to_owned(),
        cost,
        prompt_tokens: None,
        completion_tokens: None,
        cached_tokens: None,
        cache_write_tokens: None,
        finish_reason: FinishReason::Other,
    }
}

/// Answers the newest reply's tool calls that have no result yet, in order, each by the rules in
/// `run_tool`. `approved` is the call just allowed; `note`, what its result ends with (who
/// allowed it, `Allowed::told`), or with no call allowed, what the reply's first result ends
/// with (the context note, `compaction::context_note`). Returns false when the turn must
/// end: a call needs the user's approval (the session now waits on it, `awaiting_call_id`, and
/// the calls after it stay unanswered), the sentinel has denied `DENIALS_IN_A_ROW` calls in a
/// row, counted in `denials` across the turn's replies, or the machine is locked (in both, the
/// calls after it are not run, and a notice says why).
async fn answer_pending(
    chat: &Arc<Chat>,
    session: i64,
    stop: &watch::Receiver<Option<StopReason>>,
    (approved, note): (Option<&str>, Option<String>),
    denials: &mut u32,
) -> rusqlite::Result<bool> {
    let db = &chat.db;
    // The settings are read once per reply, so each call sees them as the model call left them.
    // The note goes on its call's result, whichever way it is stored. An approved call is the
    // first left: the calls before it were answered before it waited.
    let approved_id = approved.map(str::to_owned);
    let (pending, settings) = db
        .call(move |conn| {
            let pending = chat_store::unanswered_calls(conn, session)?;
            let noted = pending
                .first()
                .is_some_and(|(index, call)| match &approved_id {
                    Some(approved) => call.id == *approved,
                    None => *index == 0,
                });
            if noted {
                chat_store::set_step_note(conn, session, note.as_deref())?;
            }
            Ok((pending, sessions::settings(conn, session)?))
        })
        .await?;
    let answered = answer_each(
        chat,
        session,
        stop,
        approved,
        denials,
        (&pending, &settings),
    )
    .await;
    // Unless a result took it: the first call waits for a decision, or a database error came.
    let cleared = db
        .call(move |conn| chat_store::set_step_note(conn, session, None))
        .await;
    let answered = answered?;
    cleared?;
    Ok(answered)
}

/// `answer_pending`'s calls, `pending` with the session's `settings`, answered in order.
async fn answer_each(
    chat: &Arc<Chat>,
    session: i64,
    stop: &watch::Receiver<Option<StopReason>>,
    approved: Option<&str>,
    denials: &mut u32,
    (pending, settings): (&[(usize, ToolCall)], &sessions::Settings),
) -> rusqlite::Result<bool> {
    let db = &chat.db;
    let mut locked = false;
    for (index, call) in pending {
        if let Some(reason) = stop_asked(stop) {
            skip(db, session, call, reason.not_run()).await?;
        } else if locked {
            skip(db, session, call, machines::NOT_RUN_LOCKED).await?;
        } else if *denials >= DENIALS_IN_A_ROW {
            let why = format!("not run: the sentinel denied {DENIALS_IN_A_ROW} calls in a row");
            skip(db, session, call, &why).await?;
        } else if *index >= MAX_TOOL_CALLS_PER_REPLY {
            let why = format!("not run: at most {MAX_TOOL_CALLS_PER_REPLY} tool calls per reply");
            skip(db, session, call, &why).await?;
        } else {
            let is_approved = approved == Some(call.id.as_str());
            match run_tool(chat, session, settings, call, is_approved, stop).await? {
                CallStep::Answered => *denials = 0,
                CallStep::Denied => *denials += 1,
                CallStep::Locked => locked = true,
                CallStep::Waiting(ask) => {
                    let call = call.clone();
                    db.call(move |conn| {
                        let tx = conn.transaction()?;
                        agents::wait(&tx, session, &call, ask)?;
                        tx.commit()
                    })
                    .await?;
                    return Ok(false);
                }
            }
        }
    }
    if locked {
        let name = settings
            .machine
            .as_ref()
            .map_or("This computer", |machine| &machine.name);
        let why = format!(
            "Stopped: {name} is locked. Unlock it with your passkey, then say how to go on."
        );
        notice(db, session, why).await?;
        return Ok(false);
    }
    if *denials >= DENIALS_IN_A_ROW {
        let why = format!(
            "Stopped: the sentinel denied {DENIALS_IN_A_ROW} tool calls in a row. Say how to go on."
        );
        notice(db, session, why).await?;
        return Ok(false);
    }
    Ok(true)
}

/// What `run_tool` did with a call.
enum CallStep {
    /// The call has a result.
    Answered,
    /// The sentinel denied the call; its result says why.
    Denied,
    /// The call waits for a decision, for the reason given: its policy is ask, its path is
    /// protected, or the sentinel left it to the user (`agents::wait` says who decides).
    Waiting(agents::Ask),
    /// The machine is locked: the call didn't run, and the turn ends.
    Locked,
}

/// Handles one tool call, in this order: a tool that doesn't exist, whose toolset the session
/// hides, or that needs a folder the session doesn't hold, gets an error result and doesn't run,
/// even though the model called it anyway; then a denied tool; then invalid arguments; then a file
/// tool or the shell on this computer for an account that isn't the operator; then, for a shell
/// call its policy allows, the sentinel's review (`Sentinel::review`), which runs it, denies it, or
/// leaves it to the user like an ask; then a file tool's path, which the machine must allow
/// (`protocol::serve`); then, unless the user already `approved` this call, an ask stops here, and
/// so does a file tool on a protected name whatever its policy. A write to a protected name that
/// its policy allows is reviewed before it stops: the sentinel may deny it instead, and Run
/// anyway's allowance runs it. Otherwise the tool runs. An approved call skips only the deny,
/// review and ask checks; its result keeps the review that left it to the user.
/// `usage_openrouter_credits`, the history tools and the read-only file tools change nothing, so
/// they run first and their result is stored after. A file tool that writes can't share a
/// transaction with the disk, so the session marks it running before asking the machine
/// (`running_call_id`) and clears the mark with its result, or when the machine asks for approval:
/// a crash in between leaves "outcome unknown" (`chat_store::repair`). `shell_run` counts as
/// writing, and is the one call `stop` cuts: the machine kills it (`Op::Cancel`) and answers that
/// it was stopped. An MCP tool (`Tool::Mcp`) runs only if the chat's machine offers it now; it asks
/// before it is sent, counts as writing, isn't reviewed (by default it asks: the user is the
/// review), and Stop cuts it too. `wake_after` sets the chat's timer (`timers`) in one
/// transaction with its result, and tells the firing task. `context_compact` only answers: the
/// turn compacts once the step's results are in (`drive_turn`). A tool that runs is timed around
/// its run alone (a machine's tool: the machine's answer): not the wait for approval, for the
/// database connection, or for storing the result.
async fn run_tool(
    chat: &Arc<Chat>,
    session: i64,
    settings: &sessions::Settings,
    call: &ToolCall,
    approved: bool,
    stop: &watch::Receiver<Option<StopReason>>,
) -> rusqlite::Result<CallStep> {
    let Chat { db, env, .. } = &**chat;
    // A call by a name the tool had before is a call to the tool as it is now.
    let name = tools::canonical(&call.name);
    let Some(toolset) = tools::toolset_of(name) else {
        let outcome = Outcome::error(tools::unknown_tool(&call.name));
        store_result(db, session, call, outcome, None).await?;
        return Ok(CallStep::Answered);
    };
    let policy = settings.tools.policy(name);
    if settings.tools.is_hidden(toolset) {
        let why = format!("{} isn't offered in this session", call.name);
        skip(db, session, call, &why).await?;
        return Ok(CallStep::Answered);
    }
    let offers_mcp = || {
        settings.machine.is_some()
            && settings
                .mcp
                .iter()
                .any(|server| server.tools.iter().any(|tool| tool.name == name))
    };
    if toolset.starts_with(tools::MCP_PREFIX) && !offers_mcp() {
        let why = format!(
            "{} isn't offered in this session: no MCP server on the chat's machine offers it now",
            call.name
        );
        skip(db, session, call, &why).await?;
        return Ok(CallStep::Answered);
    }
    if tools::needs_folder(toolset) && settings.folders.is_empty() {
        let why = format!("{} needs a folder, and the chat has none", call.name);
        skip(db, session, call, &why).await?;
        return Ok(CallStep::Answered);
    }
    if tools::hirers_only(toolset) && !agents::hires(settings.role) {
        let why = format!(
            "{} is for a foreman or a manager; a worker does its job itself",
            call.name
        );
        skip(db, session, call, &why).await?;
        return Ok(CallStep::Answered);
    }
    if tools::directors_only(toolset) && settings.role != Some(Role::Foreman) {
        let why = format!("{} is for a chat with the Director", call.name);
        skip(db, session, call, &why).await?;
        return Ok(CallStep::Answered);
    }
    if policy == Policy::Deny && !approved {
        let why = format!("{} is denied in this session's tool settings", call.name);
        skip(db, session, call, &why).await?;
        return Ok(CallStep::Answered);
    }
    let tool = match Tool::parse(name, &call.arguments) {
        Ok(tool) => tool,
        Err(message) => {
            store_result(db, session, call, Outcome::error(message), None).await?;
            return Ok(CallStep::Answered);
        }
    };
    // A file tool or the shell asks once the machine has checked its path (`Op::Run`). A change
    // to the wiki pages that shape every agent in the team, or to the user's own notes, asks
    // whatever its policy, as a write to a protected file name does.
    let guarded = match &tool {
        Tool::Wiki(call) => call.guarded(),
        Tool::Notes(call) => call.guarded(),
        _ => false,
    };
    if (policy == Policy::Ask || guarded)
        && !approved
        && !matches!(
            tool,
            Tool::File(_) | Tool::Shell(_) | Tool::Start(_) | Tool::Python(_) | Tool::Terminal(_)
        )
    {
        return Ok(CallStep::Waiting(match guarded {
            true => agents::Ask::Protected,
            false => agents::Ask::Policy,
        }));
    }
    // What the sentinel's rules make of a call it reviews: a shell command's, a cell's, or a
    // terminal line's.
    let reviewed = match &tool {
        Tool::Shell(shell) => Some(sentinel::rule(&shell.command)),
        Tool::Start(start) => Some(sentinel::rule(&start.command)),
        Tool::Python(python) => Some(sentinel::python_rule(&python.code)),
        // Keys that press no Enter run nothing in a shell; in an editor, they edit, as
        // `files_edit` can.
        Tool::Terminal(sent) if terminal::presses_enter(&sent.keys) => {
            Some(sentinel::terminal_rule(&sent.keys))
        }
        _ => None,
    };
    let python = match &tool {
        Tool::Python(python) => Some(python.clone()),
        _ => None,
    };
    let sent = match &tool {
        Tool::Terminal(sent) => Some(sent.clone()),
        _ => None,
    };
    let start = match &tool {
        Tool::Start(start) => Some(start.clone()),
        _ => None,
    };
    let file_writes = matches!(&tool, Tool::File(file) if file.writes());
    let mcp_arguments = match &tool {
        Tool::Mcp { arguments } => Some(arguments.clone()),
        _ => None,
    };
    // What a machine tool needs: whether it may change the disk (a shell or an MCP tool may
    // change anything), how long its machine has to answer, and whether Stop cuts it.
    let (writes, timeout, stoppable) = match tool {
        Tool::File(file) => (file.writes(), machines::TOOL_TIMEOUT, false),
        Tool::Shell(shell) => (true, shell.timeout + machines::SHELL_MARGIN, true),
        // Run by `start_job`, once reviewed: it answers at once.
        Tool::Start(_) => (true, machines::TOOL_TIMEOUT, false),
        Tool::Mcp { .. } => (true, machines::MCP_TIMEOUT, true),
        Tool::Python(python) => (true, python.timeout + machines::SHELL_MARGIN, true),
        Tool::Terminal(sent) => (true, sent.wait + machines::TERMINAL_MARGIN, true),
        Tool::StopJob { job } => {
            chat.stop_job(session, call, job).await?;
            return Ok(CallStep::Answered);
        }
        Tool::GetBudget => {
            let Some(team) = settings.team else {
                skip(db, session, call, &format!("not run: {NOT_IN_TEAM}")).await?;
                return Ok(CallStep::Answered);
            };
            let started = Instant::now();
            let outcome = tools::get_budget(&env.openrouter, team).await;
            let ran_for = started.elapsed();
            store_result(db, session, call, outcome, Some(ran_for)).await?;
            return Ok(CallStep::Answered);
        }
        Tool::Delegate(delegation) => {
            chat.delegate(session, settings, call, delegation).await?;
            return Ok(CallStep::Answered);
        }
        Tool::Decide(decision) => {
            chat.decide_for(session, call, decision).await?;
            return Ok(CallStep::Answered);
        }
        Tool::Overview => {
            let started = Instant::now();
            let outcome = chat.overview(session, settings).await?;
            let ran_for = started.elapsed();
            store_result(db, session, call, outcome, Some(ran_for)).await?;
            return Ok(CallStep::Answered);
        }
        Tool::HistorySearch {
            pattern,
            limit,
            agent,
        } => {
            let started = Instant::now();
            let outcome = match unreadable(db, session, settings, agent).await? {
                Some(refusal) => refusal,
                None => tools::history_search(db, session, &pattern, limit, agent).await?,
            };
            let ran_for = started.elapsed();
            store_result(db, session, call, outcome, Some(ran_for)).await?;
            return Ok(CallStep::Answered);
        }
        Tool::HistoryRead { from, limit, agent } => {
            let started = Instant::now();
            let outcome = match unreadable(db, session, settings, agent).await? {
                Some(refusal) => refusal,
                None => tools::history_read(db, session, from, limit, agent).await?,
            };
            let ran_for = started.elapsed();
            store_result(db, session, call, outcome, Some(ran_for)).await?;
            return Ok(CallStep::Answered);
        }
        Tool::Wiki(wiki) => {
            let Some(team) = settings.team else {
                skip(db, session, call, &format!("not run: {NOT_IN_TEAM}")).await?;
                return Ok(CallStep::Answered);
            };
            // A change and its result land together, so a crash leaves both or neither.
            let call = call.clone();
            db.call(move |conn| {
                let started = Instant::now();
                let tx = conn.transaction()?;
                let outcome = wiki::run(&tx, team.id, session, &wiki)?;
                let ran_for = Some(started.elapsed());
                chat_store::insert_tool_result(&tx, session, &call, &outcome, ran_for)?;
                tx.commit()
            })
            .await?;
            return Ok(CallStep::Answered);
        }
        // The notes are in the account's personal team's wiki, whatever team the chat is in.
        Tool::Notes(notes) => {
            let Some(user) = settings.user else {
                skip(db, session, call, "not run: this chat has no account").await?;
                return Ok(CallStep::Answered);
            };
            let call = call.clone();
            db.call(move |conn| {
                let started = Instant::now();
                let tx = conn.transaction()?;
                let outcome = match teams::personal(&tx, user)? {
                    Some(personal) => notes::run(&tx, personal.id, session, &notes)?,
                    None => Outcome::error("not run: the account has no personal team"),
                };
                let ran_for = Some(started.elapsed());
                chat_store::insert_tool_result(&tx, session, &call, &outcome, ran_for)?;
                tx.commit()
            })
            .await?;
            return Ok(CallStep::Answered);
        }
        Tool::Wake { minutes, note } => {
            let call = call.clone();
            db.call(move |conn| {
                let started = Instant::now();
                let tx = conn.transaction()?;
                let set = timers::set(&tx, session, minutes, &note)?;
                let outcome = Outcome::ok(timers::set_result(minutes, &set));
                let ran_for = Some(started.elapsed());
                chat_store::insert_tool_result(&tx, session, &call, &outcome, ran_for)?;
                tx.commit()
            })
            .await?;
            chat.timer_set.notify_one();
            return Ok(CallStep::Answered);
        }
        // A URL the conversation doesn't hold may carry what the model put in it: only the user
        // may allow it (`Ask::Protected`).
        Tool::WebFetch(fetch) => {
            if !approved {
                let forms = web::url_forms(&fetch.written, &fetch.url);
                let seen = db
                    .call(move |conn| chat_store::url_seen(conn, session, &forms))
                    .await?;
                if !seen {
                    return Ok(CallStep::Waiting(agents::Ask::Protected));
                }
            }
            let started = Instant::now();
            let outcome = match env.web.fetch(&fetch.url).await {
                Ok(page) => match web::page_result(&page, fetch.offset, fetch.max_chars) {
                    Ok(text) => Outcome::ok(text),
                    Err(why) => Outcome::error(why),
                },
                Err(err) => Outcome::error(err.to_string()),
            };
            let ran_for = started.elapsed();
            store_result(db, session, call, outcome, Some(ran_for)).await?;
            return Ok(CallStep::Answered);
        }
        Tool::WebSearch(query) => {
            search(chat, session, settings, call, &query).await?;
            return Ok(CallStep::Answered);
        }
        Tool::LlmMap(map) => return chat.llm_map(session, settings, call, map, stop).await,
        Tool::Pick(task) => {
            let started = Instant::now();
            let outcome = chat.pick_models(settings, task).await?;
            let ran_for = started.elapsed();
            store_result(db, session, call, outcome, Some(ran_for)).await?;
            return Ok(CallStep::Answered);
        }
        // The turn compacts once the step's results are in, finding the ask in its result
        // (`chat_store::compaction_asked`).
        Tool::Compact { .. } => {
            let call = call.clone();
            db.call(move |conn| {
                let started = Instant::now();
                let outcome = match chat_store::compaction_source(conn, session)? {
                    Some(_) => Outcome::ok(compaction::COMPACT_SCHEDULED.to_owned()),
                    None => Outcome::error(compaction::NOTHING_TO_COMPACT),
                };
                let ran_for = Some(started.elapsed());
                chat_store::insert_tool_result(conn, session, &call, &outcome, ran_for)
            })
            .await?;
            return Ok(CallStep::Answered);
        }
    };
    // Its folders passed this check when they were stored; it holds however they got there.
    if settings.machine.is_none() && !settings.this_computer {
        let why = format!("not run: {}", teams::NOT_THE_OPERATOR);
        skip(db, session, call, &why).await?;
        return Ok(CallStep::Answered);
    }
    let mut review = match reviewed {
        Some(rule) if policy == Policy::Allow && !approved => {
            let reviewed = env
                .sentinel
                .review(db, session, settings, call, rule)
                .await?;
            // Stopped while the review ran, which can take seconds: the review counts in the
            // spend, but the call doesn't run.
            if let Some(reason) = stop_asked(stop) {
                skip(db, session, call, reason.not_run()).await?;
                return Ok(CallStep::Answered);
            }
            match reviewed.verdict {
                Verdict::Allow => Some(reviewed.id),
                Verdict::AskUser => return Ok(CallStep::Waiting(agents::Ask::SentinelReferral)),
                Verdict::Deny => return deny(db, session, call, &reviewed).await,
            }
        }
        // Allowed by the user after its review left it to them (a shell call, or a write to a
        // protected name): the result keeps that review.
        _ if approved && writes && policy == Policy::Allow => {
            let call_id = call.id.clone();
            db.call(move |conn| sentinel::review_id_of(conn, session, &call_id))
                .await?
        }
        _ => None,
    };
    if let Some(start) = start {
        let asking = (policy == Policy::Ask, approved);
        return chat
            .start_job(session, settings, call, &start, asking, review)
            .await;
    }
    let machine_id = settings.machine.as_ref().map(|machine| machine.id);
    let mut approved = approved;
    // Asks the machine a second time only for a protected write that Run anyway allows.
    let (outcome, ran_for) = loop {
        if writes {
            let call_id = call.id.clone();
            db.call(move |conn| sessions::set_running(conn, session, Some(&call_id)))
                .await?;
        }
        // Only a machine's tool gets this far: an MCP tool, offered on the chat's machine, or one
        // that parsed by its machine's name.
        let op = match (&mcp_arguments, &python, &sent) {
            (Some(arguments), _, _) => Op::McpCall {
                call_id: call.id.clone(),
                tool: name.to_owned(),
                arguments: arguments.clone(),
                ask: policy == Policy::Ask,
                approved,
            },
            (None, Some(python), _) => Op::Python {
                call_id: call.id.clone(),
                owner: sessions::owner_of(session),
                folders: settings.folders.clone(),
                code: python.code.clone(),
                timeout_secs: python.timeout.as_secs(),
                ask: policy == Policy::Ask,
                approved,
            },
            (None, None, Some(sent)) => Op::Terminal {
                call_id: call.id.clone(),
                owner: sessions::owner_of(session),
                folders: settings.folders.clone(),
                keys: sent.keys.clone(),
                wait_ms: u64::try_from(sent.wait.as_millis()).unwrap_or(u64::MAX),
                ask: policy == Policy::Ask,
                approved,
            },
            (None, None, None) => Op::Run {
                call_id: call.id.clone(),
                folders: settings.folders.clone(),
                tool: tools::machine_name(name)
                    .expect("a machine's tool has a machine name")
                    .to_owned(),
                arguments: call.arguments.clone(),
                ask: policy == Policy::Ask,
                approved,
            },
        };
        let started = Instant::now();
        let asked = env.machines.ask(machine_id, op, timeout);
        tokio::pin!(asked);
        let answer = if stoppable {
            let mut stopping = stop.clone();
            // False when the sender is gone without a stop: then only the answer ends the wait.
            let stopped = async move { stopping.wait_for(Option::is_some).await.is_ok() };
            tokio::select! {
                answer = &mut asked => answer,
                true = stopped => {
                    // The machine kills the command, or tells the MCP server to cancel the call;
                    // its `Run` or `McpCall` then answers that it was stopped. A lost Cancel
                    // leaves it to its own timeout.
                    let cancel = Op::Cancel { call_id: call.id.clone() };
                    let _ = env.machines.ask(machine_id, cancel, machines::FOLDER_TIMEOUT).await;
                    asked.await
                }
            }
        } else {
            asked.await
        };
        let ran_for = started.elapsed();
        break match answer {
            Ok(Answer::Ran(outcome)) => (outcome, Some(ran_for)),
            Ok(Answer::Refused(why)) => (Outcome::error(why), None),
            Ok(Answer::NeedsUnlock) => {
                if writes {
                    db.call(move |conn| sessions::set_running(conn, session, None))
                        .await?;
                }
                skip(db, session, call, machines::NOT_RUN_LOCKED).await?;
                return Ok(CallStep::Locked);
            }
            // Only its policy stops the call: its hirer may decide it.
            Ok(Answer::PolicyAsks) => {
                if writes {
                    db.call(move |conn| sessions::set_running(conn, session, None))
                        .await?;
                }
                return Ok(CallStep::Waiting(agents::Ask::Policy));
            }
            Ok(Answer::NeedsApproval) => {
                if writes {
                    db.call(move |conn| sessions::set_running(conn, session, None))
                        .await?;
                }
                // A file write its policy allows asks because its name is protected. The
                // sentinel reviews it first, for the summary the user is asked with.
                if !(file_writes && policy == Policy::Allow && !approved) {
                    // The path is protected: the user's.
                    return Ok(CallStep::Waiting(agents::Ask::Protected));
                }
                let reviewed = env
                    .sentinel
                    .review(db, session, settings, call, sentinel::PROTECTED_WRITE)
                    .await?;
                if let Some(reason) = stop_asked(stop) {
                    skip(db, session, call, reason.not_run()).await?;
                    return Ok(CallStep::Answered);
                }
                match (reviewed.stage, reviewed.verdict) {
                    // Run anyway on a denial of the same write: the user's say, so it runs.
                    (Stage::Allowance, _) => {
                        review = Some(reviewed.id);
                        approved = true;
                        continue;
                    }
                    (_, Verdict::Deny) => return deny(db, session, call, &reviewed).await,
                    _ => return Ok(CallStep::Waiting(agents::Ask::Protected)),
                }
            }
            Ok(
                Answer::Folders(_)
                | Answer::Checked(_)
                | Answer::Cancelled(_)
                | Answer::Context(_)
                | Answer::Made(_)
                | Answer::Challenge(_)
                | Answer::Lock(_)
                | Answer::Forgot
                | Answer::Written(_)
                | Answer::Updated
                | Answer::Busy(_),
            ) => (
                Outcome::error("the machine's answer isn't a tool's result"),
                None,
            ),
            Err(err) => {
                let name = settings
                    .machine
                    .as_ref()
                    .map_or("this computer", |machine| &machine.name);
                let why = machines::unanswered_tool(name, &err, writes);
                (Outcome::error(why), None)
            }
        };
    };
    let call = call.clone();
    db.call(move |conn| {
        let tx = conn.transaction()?;
        let entry = chat_store::insert_tool_result(&tx, session, &call, &outcome, ran_for)?;
        if let Some(review) = review {
            chat_store::link_review(&tx, entry, review)?;
        }
        if writes {
            sessions::set_running(&tx, session, None)?;
        }
        tx.commit()
    })
    .await?;
    Ok(CallStep::Answered)
}

/// Runs `web_search` `call` for session `session` with its team's Tavily key: its price is held
/// against the chat's budget first, as a model call's worst case is (`budget::reserve`), and a
/// search that doesn't fit doesn't run. A search that runs is recorded as the team's spend
/// (`budget::record_tool_spend`) with its result, which lets go of the hold. One that fails costs
/// nothing.
async fn search(
    chat: &Arc<Chat>,
    session: i64,
    settings: &sessions::Settings,
    call: &ToolCall,
    query: &web::Query,
) -> rusqlite::Result<()> {
    let Chat {
        db, env, inference, ..
    } = &**chat;
    let Some(team) = settings.team else {
        return skip(db, session, call, &format!("not run: {NOT_IN_TEAM}")).await;
    };
    let Some(key) = inference.keys().get(team, providers::TAVILY_KEY_VAR) else {
        let why = providers::missing_key_message(providers::TAVILY_KEY_VAR);
        return skip(db, session, call, &format!("not run: {why}")).await;
    };
    let price = UsdNanos::from_nanos(web::SEARCH_COST_NANOS).expect("a search's price is valid");
    let held = db
        .call(move |conn| {
            let tx = conn.transaction()?;
            let held = budget::reserve(&tx, session, price)?;
            tx.commit()?;
            Ok(held)
        })
        .await?;
    if let Err(short) = held {
        let why = format!(
            "not run: a search costs ${price}, and the budget of {} has ${} left",
            short.agent, short.left
        );
        return skip(db, session, call, &why).await;
    }
    let started = Instant::now();
    let found = env.web.search(&key, query).await;
    let ran_for = started.elapsed();
    let outcome = match &found {
        Ok(hits) => Outcome::ok(web::search_result(query, hits)),
        Err(err) => Outcome::error(err.to_string()),
    };
    let call = call.clone();
    db.call(move |conn| {
        let tx = conn.transaction()?;
        chat_store::insert_tool_result(&tx, session, &call, &outcome, Some(ran_for))?;
        if found.is_ok() {
            let spend = budget::ToolSpend {
                call_id: &call.id,
                team: Some(team.id),
                provider: providers::TAVILY,
                model: None,
                machine: None,
                calls: 1,
                unpriced_calls: 0,
                cost: price,
                prompt_tokens: None,
                completion_tokens: None,
            };
            budget::record_tool_spend(&tx, session, &spend)?;
        }
        budget::release(&tx, session)?;
        tx.commit()
    })
    .await
}

/// Why session `session` (whose `settings` these are) may not read `agent`'s conversation with the
/// history tools, as an error result; `None` when it may, or names no agent (its own).
async fn unreadable(
    db: &Db,
    session: i64,
    settings: &sessions::Settings,
    agent: Option<i64>,
) -> rusqlite::Result<Option<Outcome>> {
    let Some(agent) = agent else {
        return Ok(None);
    };
    let director = settings.role == Some(Role::Foreman);
    let readable = db
        .call(move |conn| agents::readable(conn, session, director, agent))
        .await?;
    Ok((!readable).then(|| {
        Outcome::error(format!(
            "no agent #{agent} works below you; agents_overview lists the ones that do"
        ))
    }))
}

/// Gives `call` the sentinel's denial as its result, which points at the review.
async fn deny(
    db: &Db,
    session: i64,
    call: &ToolCall,
    reviewed: &sentinel::Reviewed,
) -> rusqlite::Result<CallStep> {
    let (call, review) = (call.clone(), reviewed.id);
    let outcome = Outcome::error(denial(reviewed));
    db.call(move |conn| {
        let tx = conn.transaction()?;
        let entry = chat_store::insert_tool_result(&tx, session, &call, &outcome, None)?;
        chat_store::link_review(&tx, entry, review)?;
        tx.commit()
    })
    .await?;
    Ok(CallStep::Denied)
}

/// The result a denied call gets: the reason, and not to work around it (as Codex and Claude
/// Code tell their agents).
fn denial(reviewed: &sentinel::Reviewed) -> String {
    let by = match reviewed.stage {
        Stage::Rule => "the sentinel's rules",
        _ => "the sentinel",
    };
    format!(
        "Denied by {by}: {}. Don't work around this: take a safer approach, or ask the user.",
        reviewed.reason.trim_end_matches('.')
    )
}

/// Gives `call` an error result without running it.
async fn skip(db: &Db, session: i64, call: &ToolCall, reason: &str) -> rusqlite::Result<()> {
    store_result(db, session, call, Outcome::error(reason), None).await
}

/// Stores `call`'s result; `ran_for` as in `chat_store::insert_tool_result`.
async fn store_result(
    db: &Db,
    session: i64,
    call: &ToolCall,
    outcome: Outcome,
    ran_for: Option<Duration>,
) -> rusqlite::Result<()> {
    let call = call.clone();
    db.call(move |conn| chat_store::insert_tool_result(conn, session, &call, &outcome, ran_for))
        .await
        .map(drop)
}

/// `Invalid` for `what` in a chat on a harness, whose CLI keeps its own history on its machine:
/// there's no request here to show, and nothing here to compact, edit or branch.
fn on_harness(provider: &str, what: &str) -> Result<(), SessionError> {
    match providers::find(provider).filter(|_| providers::harness_of(provider).is_some()) {
        Some(provider) => Err(SessionError::Invalid(format!(
            "{} keeps its own history on its machine: {what} doesn't apply",
            provider.label
        ))),
        None => Ok(()),
    }
}

async fn notice(db: &Db, session: i64, text: impl Into<String>) -> rusqlite::Result<()> {
    let text = text.into();
    db.call(move |conn| chat_store::insert_notice(conn, session, &text))
        .await
}

pub fn routes() -> Router<Arc<Chat>> {
    Router::new()
        .route("/sessions", get(list).post(create))
        .route("/sessions/events", get(sessions_events))
        .route("/sessions/defaults", get(defaults))
        .route(
            "/sessions/{id}",
            get(show).patch(update).delete(delete_session),
        )
        .route("/sessions/{id}/messages", post(send))
        .route("/sessions/{id}/branch", post(branch))
        .route("/sessions/{id}/decision", post(decide))
        .route("/sessions/{id}/run-anyway", post(run_anyway))
        .route("/sessions/{id}/stop", post(stop))
        .route("/sessions/{id}/compact", post(compact))
        .route("/sessions/{id}/queue/{queued}", delete(unqueue))
        .route("/sessions/{id}/timer", delete(cancel_timer))
        .route("/sessions/{id}/jobs/{job}/stop", post(stop_job))
        .route("/sessions/{id}/request", get(next_request))
        .route("/sessions/{id}/export", get(export))
        .route("/me/export", get(export_account))
        .route("/sessions/{id}/context", get(context))
        .route("/sessions/{id}/events", get(events))
        .route("/tools", get(list_tools))
        .route("/agents", get(agents_page))
}

/// The session as it changes while its turn runs, as server-sent events (see `Follow`):
/// - `state`: a `SessionState` with the entries after the last one sent; its id is the newest
///   entry sent, which a reconnecting `EventSource` sends back as `Last-Event-ID`.
/// - `live`: a `LiveUpdate`, what's new of the call in flight.
/// - `renew`: the stream has lasted `EVENTS_LIFETIME`, and ends; open it again.
///
/// The first event is a `state`, and the stream ends after a `state` whose session isn't running
/// (at once without a running turn). `Last-Event-ID` takes precedence over `after`.
async fn events(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Query(query): Query<After>,
    headers: HeaderMap,
) -> Result<Response, SessionError> {
    let resumed = match headers.get("last-event-id") {
        Some(value) => Some(
            value
                .to_str()
                .ok()
                .and_then(|id| id.parse::<i64>().ok())
                .ok_or_else(|| SessionError::Invalid("Last-Event-ID must be an entry id".into()))?,
        ),
        None => None,
    };
    let follow = chat.follow(user, id, resumed.or(query.after)).await?;
    let events = stream::unfold(follow, |mut follow| async move {
        let events = follow.next().await?;
        Some((
            stream::iter(events.into_iter().map(Ok::<_, Infallible>)),
            follow,
        ))
    })
    .flatten();
    Ok(Sse::new(renewing(events))
        .keep_alive(KeepAlive::new().interval(EVENTS_KEEPALIVE))
        .into_response())
}

/// `events` until they end, or until they have lasted `EVENTS_LIFETIME`: then a `renew` event
/// ends them. Its data is `{}`, since a browser drops an event with no data.
fn renewing<S>(events: S) -> impl futures_util::Stream<Item = Result<Event, Infallible>> + Send
where
    S: futures_util::Stream<Item = Result<Event, Infallible>> + Send + 'static,
{
    let due = Box::pin(tokio::time::sleep(EVENTS_LIFETIME));
    stream::unfold(Some((Box::pin(events), due)), |state| async move {
        let (mut events, mut due) = state?;
        tokio::select! {
            biased;
            () = &mut due => Some((Ok(Event::default().event("renew").data("{}")), None)),
            event = events.next() => Some((event?, Some((events, due)))),
        }
    })
}

async fn list(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<Session>>, ApiError> {
    Ok(Json(chat.sessions(user).await?))
}

/// `GET /api/agents`: every agent of the signed-in account's, with what each is doing, and the
/// asks that wait for the user.
async fn agents_page(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<agents::AgentsPage>, ApiError> {
    Ok(Json(chat.agents_page(user).await?))
}

/// Server-sent events: `sessions`, the whole list as `GET /api/sessions` gives it, at once and
/// then whenever it changes (`SessionsFollow`), until a `renew` ends it (`renewing`).
async fn sessions_events(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Response {
    let follow = SessionsFollow {
        _open: OpenStream::new(&chat.streams),
        changed: chat.list_changed.subscribe(),
        closed: chat.closed.subscribe(),
        chat,
        user,
        sent: None,
    };
    let events = stream::unfold(follow, |mut follow| async move {
        let event = follow.next().await?;
        Some((Ok::<_, Infallible>(event), follow))
    });
    Sse::new(renewing(events))
        .keep_alive(KeepAlive::new().interval(EVENTS_KEEPALIVE))
        .into_response()
}

/// 202 with the new session and its stored first message; the first turn runs on. Takes JSON
/// only, which is what keeps a web page on another origin from starting a paid turn with a form
/// post.
async fn create(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Json(input): Json<NewSession>,
) -> Result<(StatusCode, Json<NewSessionReply>), SessionError> {
    Ok((StatusCode::ACCEPTED, Json(chat.create(user, input).await?)))
}

#[derive(Deserialize)]
struct After {
    after: Option<i64>,
}

/// The session with entries with `id > after`, oldest first, at most 500; without `after`, the
/// newest 500.
async fn show(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Query(query): Query<After>,
) -> Result<Json<SessionState>, SessionError> {
    Ok(Json(chat.state(user, id, query.after).await?))
}

async fn update(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Json(input): Json<SessionUpdate>,
) -> Result<Json<Session>, SessionError> {
    Ok(Json(chat.update(user, id, input).await?))
}

/// 204 once the chat and its hires are gone (`Chat::delete`); 400 for a hire, 409 while its tree
/// is still stopping.
async fn delete_session(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<StatusCode, SessionError> {
    chat.delete(user, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 202 with the stored user entry and the turn running on, or, while a turn runs, with the
/// message queued for it. JSON only, like `create`.
async fn send(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Json(input): Json<NewChatMessage>,
) -> Result<(StatusCode, Json<SendReply>), SessionError> {
    let reply = chat.send(user, id, input.text, input.version_of).await?;
    Ok((StatusCode::ACCEPTED, Json(reply)))
}

/// The exact body of the session's next model call; 503 without the key it needs.
async fn next_request(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<Json<NextRequest>, SessionError> {
    Ok(Json(chat.next_request(user, id).await?))
}

/// The session as a JSON Lines download (`Chat::export`).
async fn export(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<Response, SessionError> {
    let lines = chat.export(user, id).await?;
    let headers = [
        (header::CONTENT_TYPE, "application/x-ndjson".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"director-chat-{id}.jsonl\""),
        ),
    ];
    Ok((headers, lines).into_response())
}

/// Everything the account has here, as a JSON Lines download (`Chat::export_account`).
async fn export_account(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Response, SessionError> {
    let lines = chat.export_account(user).await?;
    let headers = [
        (header::CONTENT_TYPE, "application/x-ndjson".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"director-account-{}.jsonl\"", user.0),
        ),
    ];
    Ok((headers, lines).into_response())
}

/// 204 once job `job` is told to stop: its end comes as a message, as any job's does. 404 for a
/// job that isn't running in that chat.
async fn stop_job(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path((id, job)): Path<(i64, i64)>,
) -> Result<StatusCode, SessionError> {
    chat.stop_job_for(user, id, job).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 204 once the session has no timer, whether or not it had one.
async fn cancel_timer(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<StatusCode, SessionError> {
    chat.cancel_timer(user, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 204 once queued message `queued` is taken back; 404 when its turn already took it.
async fn unqueue(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path((id, queued)): Path<(i64, i64)>,
) -> Result<StatusCode, SessionError> {
    chat.unqueue(user, id, queued).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The session with the newest 500 entries of the branch now on screen. 409 while a turn runs
/// or a tool call waits for a decision; 400 for an entry that isn't a user message here.
async fn branch(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Json(input): Json<ShowBranch>,
) -> Result<Json<SessionState>, SessionError> {
    Ok(Json(chat.show_branch(user, id, input.entry_id).await?))
}

/// 202 when the call was allowed and the turn runs on, 204 when it was denied. JSON only, like
/// `send`: an allow spends money.
async fn decide(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Json(input): Json<Decision>,
) -> Result<StatusCode, SessionError> {
    let allow = input.allow;
    chat.decide(user, id, input).await?;
    Ok(if allow {
        StatusCode::ACCEPTED
    } else {
        StatusCode::NO_CONTENT
    })
}

/// 202 with the stored message asking the model to make the denied call again; the turn runs on.
/// JSON only, like `send`. 400 when the call has no denial to run anyway on the branch on screen.
async fn run_anyway(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Json(input): Json<RunAnyway>,
) -> Result<(StatusCode, Json<ChatEntry>), SessionError> {
    let entry = chat.run_anyway(user, id, input.call_id).await?;
    Ok((StatusCode::ACCEPTED, Json(entry)))
}

/// 202 when the compaction turn has started; 409 while a turn runs or a call waits for a
/// decision. JSON only, like `send`: it spends money.
async fn compact(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Json(input): Json<CompactRequest>,
) -> Result<StatusCode, SessionError> {
    chat.compact(user, id, input.focus).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopRequest {}

async fn stop(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Json(_): Json<StopRequest>,
) -> Result<StatusCode, SessionError> {
    chat.stop(user, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn context(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<Json<SessionContext>, SessionError> {
    Ok(Json(chat.context(user, id).await?))
}

/// What a draft shows before its first message creates the session.
async fn defaults(State(chat): State<Arc<Chat>>) -> Json<SessionDefaults> {
    Json(SessionDefaults {
        model: chat.inference.default_model().to_owned(),
        provider: providers::DEFAULT_PROVIDER.to_owned(),
    })
}

async fn list_tools() -> Json<Vec<ToolsetInfo>> {
    Json(tools::toolsets())
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use director_machine::harness_runs::{ClaudeSession, Launch};
    use serde_json::Value;
    use tokio::sync::Notify;
    use tower::ServiceExt;

    use super::*;
    use crate::budget::AgentBudget;
    use crate::chat::test_support::{
        Harness, SEARCH, SESSION, STOPPED_UNPRICED, agent_budget, app, app_as, asks_go_to_the_user,
        assert_valid, awaiting, brief_by_hand, call, calls_reply, dangling_call, decide_call,
        decision_uri, delta, flagged, gated, give_folder, harness, harness_limited, hire,
        keyless_openrouter, kinds, make_foreman, message_at, messages_uri, notice_text, on_machine,
        patch_tools, paused_of, priced_harness, queued_of, read_prices_from_the_fake,
        read_prices_from_the_fake_limited, reply, results, retrying_after, review_reply, running,
        screen_reply, set_director_tools, streams_then_holds, team_of, text_reply,
        text_reply_with_tokens, timed, unattended_of, until, usd, vendor_model_prices, wait_on,
    };
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::openrouter::INFERENCE_KEY_VAR;
    use crate::pricing::PriceBook;
    use crate::sessions::tests::{insert_user, owner};

    #[tokio::test]
    async fn get_budget_reads_openrouter_and_its_result_reaches_the_model() {
        let h = harness(vec![
            calls_reply(&[("b1", "usage_openrouter_credits", "{}")]),
            text_reply("No OpenRouter keys are set."),
        ])
        .await;
        let entries = h.say("what have we spent?").await;

        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "assistant"]
        );
        let ChatEntry::ToolResult {
            tool_name,
            output,
            is_error,
            ..
        } = &entries[2]
        else {
            panic!("expected a tool result, got {:?}", entries[2]);
        };
        assert_eq!(tool_name, "usage_openrouter_credits");
        // Both sections failed, each naming the key to add, so the call is an error.
        assert!(is_error);
        assert!(output.contains("No OpenRouter Management key"), "{output}");
        assert!(output.contains("No OpenRouter API key"), "{output}");
        let sent = h.request_messages(1);
        assert_eq!(sent.last().unwrap()["role"], "tool");
        assert_eq!(sent.last().unwrap()["content"], output.as_str());
    }

    #[tokio::test]
    async fn a_plain_answer_is_stored_with_model_cost_and_tokens() {
        let h = harness(vec![text_reply("Hello!")]).await;
        let entries = h.say("hi").await;

        assert_eq!(kinds(&entries), ["user", "assistant"]);
        let ChatEntry::Assistant {
            text,
            model,
            cost,
            prompt_tokens,
            completion_tokens,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("Hello!"));
        assert_eq!(model, "vendor/model-answered");
        assert_eq!(cost.map(UsdNanos::nanos), Some(12_500));
        assert_eq!((*prompt_tokens, *completion_tokens), (Some(100), Some(20)));
        // Its spend counts toward the team whose key paid: the session's.
        let paid_by: Option<i64> =
            h.db.call(|conn| {
                conn.query_row(
                    "SELECT team_id FROM chat_entries WHERE kind = 'assistant'",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(paid_by, Some(team_of(&h.db, h.user).id));

        let messages = h.request_messages(0);
        assert_eq!(messages[0]["role"], "system");
        // The system prompt is the one the message's system entry froze, sent as it is.
        let prompt = messages[0]["content"].as_str().unwrap();
        assert_eq!(Some(prompt.to_owned()), h.system_prompt().await);
        assert!(prompt.starts_with(context::BASE_PROMPT), "{prompt}");
        assert!(prompt.contains("\n- Folders: none; "), "{prompt}");
        assert_eq!(messages[1], json!({ "role": "user", "content": "hi" }));
        assert_eq!(
            h.request_tools(0).unwrap(),
            [
                "usage_openrouter_credits",
                "history_search",
                "history_read",
                "wiki_list",
                "wiki_read",
                "wiki_search",
                "wiki_write",
                "wiki_edit",
                "wiki_delete",
                "models_pick",
                "wake_after",
                "context_compact",
                "web_fetch",
                "llm_map"
            ]
        );
    }

    #[tokio::test]
    async fn a_tool_call_runs_stores_its_result_and_the_model_answers() {
        let h = harness(vec![
            calls_reply(&[
                ("c1", "history_search", SEARCH),
                ("c2", "history_read", r#"{"from":1,"limit":1}"#),
            ]),
            text_reply("Nothing compacted, and your message."),
        ])
        .await;
        let entries = h.say("work it out").await;

        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "assistant"
            ]
        );
        assert_valid(&entries);
        let ChatEntry::ToolResult {
            tool_call_id,
            tool_name,
            output,
            is_error,
            ..
        } = &entries[2]
        else {
            panic!()
        };
        assert_eq!(
            (
                tool_call_id.as_str(),
                tool_name.as_str(),
                output.as_str(),
                *is_error
            ),
            ("c1", "history_search", tools::NOTHING_COMPACTED, false)
        );
        let ChatEntry::ToolResult {
            tool_call_id,
            output,
            ..
        } = &entries[3]
        else {
            panic!()
        };
        assert_eq!(tool_call_id, "c2");
        assert!(output.contains("\nwork it out\n"), "{output}");

        // The second request carries the first reply (tool calls and reasoning, passed back
        // unchanged) and both results.
        let second = h.request_messages(1);
        assert_eq!(second[2]["role"], "assistant");
        assert_eq!(second[2]["tool_calls"][0]["id"], "c1");
        assert_eq!(second[2]["reasoning_details"][0]["text"], "thinking");
        assert_eq!(second[3]["role"], "tool");
        assert_eq!(second[3]["tool_call_id"], "c1");
        assert_eq!(second[4]["tool_call_id"], "c2");
    }

    #[tokio::test]
    async fn folders_on_this_computer_run_nothing_for_anyone_but_the_operator() {
        let h = harness(vec![
            calls_reply(&[("c1", "files_list", r#"{"path":"."}"#)]),
            text_reply("Couldn't."),
        ])
        .await;
        let ws = dunce::canonicalize(h.files.path().join("ws")).unwrap();
        let folders = serde_json::to_string(&[ws.to_str().unwrap()]).unwrap();
        // However they were stored: the check when they're set refuses them. Bob is in a team of
        // the operator's org, so his chat uses the server owner's Ollama, but he isn't the operator.
        let ann = h.user;
        let (bob, session) =
            h.db.call(move |conn| {
                let bob = insert_user(conn, "bob@example.com");
                let org: i64 = conn.query_row(
                    "SELECT org_id FROM teams WHERE id = ?1",
                    [owner(conn, ann).team.id],
                    |row| row.get(0),
                )?;
                let team: i64 = conn.query_row(
                    "INSERT INTO teams (org_id, name) VALUES (?1, 'Everyone') RETURNING id",
                    [org],
                    |row| row.get(0),
                )?;
                conn.execute(
                    "INSERT INTO org_members (org_id, user_id, role) VALUES (?1, ?2, 'member')",
                    [org, bob.0],
                )?;
                conn.execute(
                    "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2)",
                    [team, bob.0],
                )?;
                let team = teams::usable(conn, bob, team)?.expect("its member may use it");
                let session = sessions::create(
                    conn,
                    sessions::Owner { user: bob, team },
                    "bob's",
                    "llama3.2:3b",
                    &Default::default(),
                    "ollama",
                    CallOptions::default(),
                )?;
                conn.execute(
                    "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                    rusqlite::params![folders, session.id],
                )?;
                Ok((bob, session.id))
            })
            .await
            .unwrap();
        h.chat
            .send(bob, session, "list it".into(), None)
            .await
            .unwrap();
        h.chat.wait_for_turn(session).await;
        let entries = h.transcript_of(session).await;

        let ChatEntry::ToolResult {
            output, is_error, ..
        } = &entries[2]
        else {
            panic!("{entries:?}")
        };
        assert!(is_error);
        assert!(
            output.starts_with(
                "not run: this computer's folders are only for the server's first account"
            ),
            "{output}"
        );
    }

    #[tokio::test]
    async fn bad_arguments_and_unknown_tools_become_error_results_and_the_loop_goes_on() {
        let h = harness(vec![
            calls_reply(&[
                ("a", "history_search", "{"),
                ("b", "frobnicate", "{}"),
                ("c", "history_search", r#"{"pattern":1}"#),
            ]),
            text_reply("Sorry, that failed."),
        ])
        .await;
        let entries = h.say("go").await;

        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "tool_result",
                "assistant"
            ]
        );
        for result in &entries[2..5] {
            let ChatEntry::ToolResult { is_error, .. } = result else {
                panic!()
            };
            assert!(is_error);
        }
        assert_eq!(
            h.fake.seen().len(),
            2,
            "the model saw the errors and got to answer"
        );
    }

    #[tokio::test]
    async fn the_200th_model_call_is_the_last_and_a_notice_says_how_to_go_on() {
        let calls = TURN_LIMITS.model_calls;
        let script = (0..=calls)
            .map(|i| calls_reply(&[(&format!("c{i}"), "history_search", SEARCH)]))
            .collect();
        let h = harness(script).await;
        let entries = h.say("loop forever").await;

        assert_eq!(h.fake.seen().len(), calls);
        assert_eq!(entries.len(), 1 + 2 * calls + 1);
        assert_eq!(
            notice_text(entries.last().unwrap()),
            "Stopped after 200 model calls without a final answer. Send a message to continue."
        );
        assert_valid(&entries);
    }

    /// A 4xx/5xx answer with an OpenRouter-shaped error message.
    fn failure(status: u16, message: &str) -> Reply {
        Reply::json(status, json!({ "error": { "message": message } }))
    }

    #[tokio::test]
    async fn a_rate_limited_call_is_tried_again_after_the_wait_it_asks_for() {
        // Retry-After wins over the turn's own wait, which would outlast the test.
        let limited = failure(429, "slow down").header("retry-after", "0");
        let limits = retrying_after(Duration::from_secs(600));
        let h = harness_limited(vec![limited, text_reply("done")], limits).await;
        let entries = h.say("go").await;

        assert_eq!(kinds(&entries), ["user", "notice", "assistant"]);
        assert_eq!(
            notice_text(&entries[1]),
            "Trying the model call again in 0 s (attempt 2 of 4). It failed: the provider is \
             limiting this key's rate: slow down"
        );
        assert_eq!(h.fake.seen().len(), 2);
    }

    #[tokio::test]
    async fn a_call_that_keeps_failing_ends_the_turn_after_four_attempts() {
        let script = vec![
            failure(503, "busy"),
            failure(502, "busy"),
            failure(429, "busy"),
            failure(503, "still busy"),
            text_reply("never sent"),
        ];
        let h = harness_limited(script, retrying_after(Duration::from_millis(1))).await;
        let entries = h.say("go").await;

        assert_eq!(h.fake.seen().len(), MODEL_ATTEMPTS as usize);
        let notices: Vec<&str> = entries[1..].iter().map(notice_text).collect();
        assert_eq!(
            notices,
            [
                "Trying the model call again in 1 s (attempt 2 of 4). It failed: the model is \
                 unavailable: busy",
                "Trying the model call again in 1 s (attempt 3 of 4). It failed: the model is \
                 unavailable: busy",
                "Trying the model call again in 1 s (attempt 4 of 4). It failed: the provider \
                 is limiting this key's rate: busy",
                "The model call failed: the model is unavailable: still busy",
            ]
        );
    }

    #[test]
    fn retries_wait_longer_each_time_up_to_a_minute_and_only_for_errors_that_pass() {
        let first = Duration::from_secs(2);
        let down = ChatError::Unavailable("down".into());
        let waits: Vec<Option<Duration>> = (1..=4).map(|n| retry_wait(&down, n, first)).collect();
        let secs = |s| Some(Duration::from_secs(s));
        assert_eq!(waits, [secs(2), secs(4), secs(8), None]);
        let asked = |s| ChatError::RateLimited {
            message: "slow".into(),
            retry_after: Some(Duration::from_secs(s)),
        };
        assert_eq!(retry_wait(&asked(5), 3, first), secs(5));
        assert_eq!(retry_wait(&asked(3_600), 1, first), Some(MAX_RETRY_WAIT));
        let unasked = ChatError::RateLimited {
            message: "slow".into(),
            retry_after: None,
        };
        assert_eq!(retry_wait(&unasked, 2, first), secs(4));
        for lasting in [
            ChatError::Timeout(Duration::from_secs(120)),
            ChatError::Refused {
                status: 400,
                message: "bad".into(),
            },
            ChatError::BadResponse("junk".into()),
            ChatError::PaymentRequired("broke".into()),
            ChatError::NotConfigured(NotReady::NoKey("KEY")),
        ] {
            assert_eq!(retry_wait(&lasting, 1, first), None, "{lasting:?}");
        }
    }

    #[tokio::test]
    async fn a_refused_call_is_not_tried_again() {
        let script = vec![failure(400, "bad request"), text_reply("never sent")];
        let h = harness_limited(script, retrying_after(Duration::ZERO)).await;
        let entries = h.say("go").await;

        assert_eq!(kinds(&entries), ["user", "notice"]);
        assert_eq!(h.fake.seen().len(), 1);
    }

    #[tokio::test]
    async fn a_reply_that_fails_mid_stream_is_dropped_and_tried_again() {
        let failed = Reply::sse(&[
            delta(json!({ "role": "assistant", "content": "Hal" })),
            json!({ "error": { "code": 502, "message": "Provider disconnected" },
                    "choices": [{ "index": 0, "delta": { "content": "" }, "finish_reason": "error" }] }),
        ]);
        let script = vec![failed, text_reply("Whole.")];
        let h = harness_limited(script, retrying_after(Duration::ZERO)).await;
        let entries = h.say("go").await;

        assert_eq!(kinds(&entries), ["user", "notice", "assistant"]);
        assert_eq!(
            notice_text(&entries[1]),
            "Trying the model call again in 0 s (attempt 2 of 4). What it had sent is dropped; \
             the provider may still bill it. It failed: the model is unavailable: Provider \
             disconnected"
        );
        let ChatEntry::Assistant { text, .. } = &entries[2] else {
            panic!("expected the reply");
        };
        assert_eq!(text.as_deref(), Some("Whole."));
    }

    #[tokio::test]
    async fn stop_during_a_retry_wait_ends_the_turn_without_another_call() {
        let script = vec![failure(503, "busy"), text_reply("never sent")];
        let h = harness_limited(script, retrying_after(Duration::from_secs(600))).await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .expect("turn starts");
        tokio::time::timeout(Duration::from_secs(10), async {
            while h.transcript().await.len() < 2 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the retry notice comes within 10 s");
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.ended(SESSION).await;

        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "notice", "notice"]);
        assert_eq!(notice_text(&entries[2]), "Stopped.");
        assert_eq!(h.fake.seen().len(), 1);
    }

    #[tokio::test]
    async fn a_turn_past_its_time_limit_makes_no_more_model_calls() {
        let limits = TurnLimits {
            time: Duration::ZERO,
            ..TURN_LIMITS
        };
        let h = harness_limited(vec![text_reply("never sent")], limits).await;
        let entries = h.say("go").await;

        assert!(h.fake.seen().is_empty());
        assert_eq!(kinds(&entries), ["user", "notice"]);
        assert_eq!(
            notice_text(&entries[1]),
            "Stopped after 0 minutes without a final answer: the turn's time limit. Send a \
             message to continue."
        );
        assert_eq!(hours_or_minutes(TURN_LIMITS.time), "2 hours");
        assert_eq!(hours_or_minutes(Duration::from_secs(3600)), "1 hour");
        assert_eq!(hours_or_minutes(Duration::from_secs(90 * 60)), "90 minutes");
    }

    #[tokio::test]
    async fn more_tool_calls_than_the_cap_get_not_run_results() {
        let calls: Vec<(String, &str, &str)> = (0..MAX_TOOL_CALLS_PER_REPLY + 1)
            .map(|i| (format!("c{i}"), "history_search", SEARCH))
            .collect();
        let refs: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, n, a)| (id.as_str(), *n, *a))
            .collect();
        let h = harness(vec![calls_reply(&refs), text_reply("ok")]).await;
        let entries = h.say("many").await;

        let errors: Vec<bool> = entries
            .iter()
            .filter_map(|e| match e {
                ChatEntry::ToolResult { is_error, .. } => Some(*is_error),
                _ => None,
            })
            .collect();
        assert_eq!(errors.len(), MAX_TOOL_CALLS_PER_REPLY + 1);
        assert_eq!(errors.iter().filter(|e| **e).count(), 1);
        assert!(*errors.last().unwrap());
        assert_valid(&entries);
    }

    #[tokio::test]
    async fn stop_during_a_model_call_cuts_it_and_the_next_message_works() {
        let slot: Arc<std::sync::OnceLock<Arc<Chat>>> = Arc::new(std::sync::OnceLock::new());
        let hook_slot = Arc::clone(&slot);
        let h = harness(vec![
            // Stopped as it arrives, and never answered.
            calls_reply(&[
                ("a", "history_search", SEARCH),
                ("b", "history_search", SEARCH),
            ])
            .on_request(move || hook_slot.get().unwrap().stop_turn(SESSION))
            .wait_for(Arc::new(Notify::new())),
            text_reply("back again"),
        ])
        .await;
        slot.set(Arc::clone(&h.chat)).ok().unwrap();

        h.chat
            .send(h.user, SESSION, "start something".into(), None)
            .await
            .unwrap();
        h.ended(SESSION).await;
        let entries = h.transcript().await;
        // Nothing had streamed: an empty reply, which records the call.
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant {
            text,
            thinking,
            tool_calls,
            cost,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert_eq!((text, thinking, cost), (&None, &None, &None));
        assert!(tool_calls.is_empty());
        assert_eq!(notice_text(&entries[2]), STOPPED_UNPRICED);
        let spend = h.chat.context(h.user, SESSION).await.unwrap().spend;
        assert_eq!((spend.model_calls, spend.unpriced_calls), (1, 1));

        let entries = h.say("hello again").await;
        assert_eq!(kinds(&entries)[3..], ["user", "assistant"]);
        assert_valid(&entries);
        // The empty reply isn't sent back.
        let roles: Vec<Value> = h
            .request_messages(1)
            .iter()
            .map(|message| message["role"].clone())
            .collect();
        assert_eq!(roles, ["system", "user", "user"]);
    }

    #[tokio::test]
    async fn stop_during_a_streamed_reply_cuts_the_call_and_keeps_what_streamed() {
        let h = harness(vec![
            streams_then_holds(&[
                delta(json!({ "reasoning": "Greet." })),
                delta(json!({ "content": "Hel" })),
            ]),
            text_reply("lo again."),
        ])
        .await;
        h.chat
            .send(h.user, SESSION, "hi".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Hel").await;
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.ended(SESSION).await;

        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant {
            text,
            thinking,
            tool_calls,
            model,
            cost,
            prompt_tokens,
            completion_tokens,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert_eq!(
            (text.as_deref(), thinking.as_deref()),
            (Some("Hel"), Some("Greet."))
        );
        assert!(tool_calls.is_empty());
        // No reply reported a model or usage: the session's model, unpriced.
        assert_eq!(
            (model.as_str(), cost, prompt_tokens, completion_tokens),
            ("vendor/model", &None, &None, &None)
        );
        assert_eq!(notice_text(&entries[2]), STOPPED_UNPRICED);
        // The request was dropped: the fake sees its connection close.
        tokio::time::timeout(Duration::from_secs(5), async {
            while h.fake.abandoned() == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the call's connection was closed");

        // The model sees the cut reply as its own, so it can carry on from it.
        let entries = h.say("go on").await;
        assert_eq!(kinds(&entries)[3..], ["user", "assistant"]);
        assert_eq!(
            h.request_messages(1)[2],
            json!({ "role": "assistant", "content": "Hel" })
        );
    }

    #[tokio::test]
    async fn stop_while_a_tool_call_streams_keeps_the_text_and_no_call() {
        let h = harness(vec![streams_then_holds(&[
            delta(json!({ "content": "Let me check" })),
            delta(json!({ "tool_calls": [{ "index": 0, "id": "c1", "type": "function",
                                           "function": { "name": "history_search", "arguments": "{\"pattern\":" } }] })),
            // Text after the call's first part, so the test knows that part has arrived.
            delta(json!({ "content": "." })),
        ])])
        .await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Let me check.").await;
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.ended(SESSION).await;

        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant {
            text, tool_calls, ..
        } = &entries[1]
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("Let me check."));
        assert!(tool_calls.is_empty());
    }

    #[tokio::test]
    async fn a_reply_that_has_arrived_is_kept_whole_when_stop_comes_while_it_is_priced() {
        let slot: Arc<std::sync::OnceLock<Arc<Chat>>> = Arc::new(std::sync::OnceLock::new());
        let hook_slot = Arc::clone(&slot);
        let models = Reply::json(
            200,
            json!({ "data": [{ "id": "claude-haiku-5-5" }], "has_more": false }),
        );
        let claude = Reply::json(
            200,
            json!({
                "type": "message",
                "model": "claude-haiku-5-5-20261007",
                "content": [
                    { "type": "tool_use", "id": "toolu_a", "name": "history_search", "input": { "pattern": "x" } },
                    { "type": "tool_use", "id": "toolu_b", "name": "history_search", "input": { "pattern": "x" } },
                ],
                "stop_reason": "tool_use",
                "usage": { "input_tokens": 30, "output_tokens": 5 },
            }),
        );
        // OpenRouter's catalog, read to price the reply: Stop lands while it is read.
        let catalog = Reply::json(200, json!({ "data": [] }))
            .on_request(move || hook_slot.get().unwrap().stop_turn(SESSION));
        let mut h = harness(vec![models, claude, catalog]).await;
        // Unlike the harness's, this price book reads the fake.
        let keys = Keys::detached(&[(crate::anthropic::KEY_VAR, "sk-ant-test")]);
        let catalog_reader = OpenRouter::new(h.fake.base.clone(), Arc::clone(&keys)).unwrap();
        let base = h.fake.base.clone();
        let inference = Inference::new(
            keys,
            PriceBook::new(Arc::new(catalog_reader)),
            "vendor/model".into(),
            Arc::clone(&h.chat.env.machines),
            move |_| Some(base.clone()),
        );
        h.chat = Arc::new(Chat::new(
            h.db.clone(),
            Arc::new(inference),
            keyless_openrouter(),
            Arc::clone(&h.chat.env.machines),
            DEFAULT_MAX_TURNS,
        ));
        slot.set(Arc::clone(&h.chat)).ok().unwrap();
        let fields = json!({ "provider": "anthropic", "model": "claude-haiku-5-5" });
        let uri = format!("/sessions/{SESSION}");
        let (status, _) = call(&app(&h), Method::PATCH, &uri, Some(fields)).await;
        assert_eq!(status, StatusCode::OK);

        let entries = h.say("start something").await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "tool_result", "notice"]
        );
        let ChatEntry::Assistant { tool_calls, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(tool_calls.len(), 2);
        for result in &entries[2..4] {
            let ChatEntry::ToolResult {
                output, is_error, ..
            } = result
            else {
                panic!()
            };
            assert!(*is_error && output.contains("stopped"), "{output}");
        }
        assert_eq!(notice_text(&entries[4]), "Stopped.");
        assert_eq!(h.fake.seen().len(), 3, "no model call after the stop");
    }

    #[tokio::test]
    async fn a_cut_reply_from_a_local_model_costs_nothing() {
        let h = harness(vec![streams_then_holds(&[delta(
            json!({ "content": "Hel" }),
        )])])
        .await;
        let fields = json!({ "provider": "ollama", "model": "llama3.2:3b" });
        let uri = format!("/sessions/{SESSION}");
        let (status, _) = call(&app(&h), Method::PATCH, &uri, Some(fields)).await;
        assert_eq!(status, StatusCode::OK);
        h.chat
            .send(h.user, SESSION, "hi".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Hel").await;
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.ended(SESSION).await;

        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant { cost, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(cost.map(UsdNanos::nanos), Some(0));
        assert_eq!(notice_text(&entries[2]), "Stopped.");
    }

    #[test]
    fn a_cut_reply_keeps_only_streamed_text_that_isnt_blank() {
        // Blank text is dropped, as `anthropic::message_from` drops a whole reply's.
        let live = Live {
            call: 1,
            thinking: "Hm.".into(),
            text: "\n\n ".into(),
            ..Live::default()
        };
        let cut = cut_reply(&live, "vendor/model", None);
        assert_eq!((cut.text, cut.thinking.as_deref()), (None, Some("Hm.")));
    }

    #[tokio::test]
    async fn shutdown_during_a_streamed_reply_cuts_it_and_keeps_what_streamed() {
        let h = harness(vec![streams_then_holds(&[delta(
            json!({ "content": "Hel" }),
        )])])
        .await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Hel").await;

        // Well inside `SHUTDOWN_GRACE`, which a turn waiting for its reply would use up.
        tokio::time::timeout(Duration::from_secs(1), h.chat.shutdown())
            .await
            .expect("shutdown cuts the call instead of waiting for it");
        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        let ChatEntry::Assistant { text, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("Hel"));
        assert_eq!(
            notice_text(&entries[2]),
            "Stopped as the server shut down while the model was replying; the call's cost \
             wasn't reported."
        );
        assert_eq!(h.chat.running_turns(), 0);
    }

    #[tokio::test]
    async fn a_model_error_writes_a_notice_and_the_transcript_stays_valid() {
        let h = harness(vec![
            Reply::json(
                402,
                json!({ "error": { "code": 402, "message": "Insufficient credits" } }),
            ),
            text_reply("fine now"),
        ])
        .await;
        let entries = h.say("hi").await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let text = notice_text(&entries[1]);
        assert!(
            text.contains("out of credits") && text.contains("Insufficient credits"),
            "{text}"
        );

        let entries = h.say("again").await;
        assert_eq!(kinds(&entries), ["user", "notice", "user", "assistant"]);
        // The failed turn's user message is still part of the conversation the model sees.
        let messages = h.request_messages(1);
        assert_eq!(messages[1]["content"], "hi");
        assert_eq!(messages[2]["content"], "again");
    }

    #[tokio::test]
    async fn an_empty_reply_is_recorded_with_its_cost_and_flagged() {
        let h = harness(vec![reply(
            json!({ "role": "assistant", "content": "" }),
            "length",
        )])
        .await;
        let entries = h.say("hi").await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice", "notice"]);
        let ChatEntry::Assistant {
            text,
            tool_calls,
            cost,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert!(text.is_none() && tool_calls.is_empty());
        assert_eq!(cost.map(UsdNanos::nanos), Some(12_500));
        assert!(notice_text(&entries[2]).contains("token limit"));
        assert!(notice_text(&entries[3]).contains("empty reply"));
    }

    #[tokio::test]
    async fn two_sessions_have_separate_histories_and_repairs() {
        let h = harness(vec![text_reply("to beta"), text_reply("to alpha")]).await;
        let other = h.new_session("vendor/model").await;
        h.db.call(|conn| {
            chat_store::insert_user(conn, SESSION, "alpha, interrupted", None)?;
            chat_store::insert_assistant(conn, SESSION, None, "openrouter", None, &dangling_call())
        })
        .await
        .unwrap();

        // A message in the other session sees none of alpha, and doesn't repair it.
        h.say_in(other, "beta").await;
        let sent = h.request_messages(0);
        assert_eq!(sent.len(), 2, "system prompt and beta only: {sent:?}");
        assert_eq!(sent[1]["content"], "beta");
        assert_eq!(kinds(&h.transcript().await), ["user", "assistant"]);

        // A message in alpha repairs alpha and sees none of beta.
        let entries = h.say("alpha again").await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "notice",
                "user",
                "assistant"
            ]
        );
        let sent = h.request_messages(1);
        let texts: Vec<&str> = sent.iter().filter_map(|m| m["content"].as_str()).collect();
        assert!(!texts.iter().any(|t| t.contains("beta")), "{texts:?}");
        assert!(texts.contains(&"alpha, interrupted"));
        assert_eq!(kinds(&h.transcript_of(other).await), ["user", "assistant"]);
    }

    #[tokio::test]
    async fn turns_in_two_sessions_overlap_and_each_answers_its_own() {
        let g = gated(vec![text_reply("one done"), text_reply("two done")]);
        let h = harness(g.replies).await;
        let other = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, SESSION, "first".into(), None)
            .await
            .unwrap();
        h.chat
            .send(h.user, other, "second".into(), None)
            .await
            .unwrap();

        // Both model calls reached the endpoint and neither has been answered: the turns are
        // running at the same time.
        g.arrived.wait(0).await;
        g.arrived.wait(1).await;
        assert_eq!(h.chat.running_turns(), 2);
        for gate in &g.gates {
            gate.notify_one();
        }
        h.chat.wait_idle().await;

        let mut asked: Vec<String> = (0..2)
            .map(|n| {
                h.request_messages(n)[1]["content"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        asked.sort();
        assert_eq!(asked, ["first", "second"]);
        for session in [SESSION, other] {
            let entries = h.transcript_of(session).await;
            assert_eq!(kinds(&entries), ["user", "assistant"], "session {session}");
        }
    }

    #[tokio::test]
    async fn stopping_one_session_leaves_another_session_running() {
        let g = gated(vec![
            calls_reply(&[("a", "history_search", SEARCH)]),
            calls_reply(&[("b", "history_search", SEARCH)]),
        ]);
        // The session that runs on makes one more call, which answers.
        let mut script = g.replies;
        script.push(text_reply("done"));
        let h = harness(script).await;
        let other = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        h.chat.send(h.user, other, "go".into(), None).await.unwrap();
        g.arrived.wait(0).await;
        g.arrived.wait(1).await;

        // The stopped session's call is cut while both replies are held back.
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.ended(SESSION).await;
        for gate in &g.gates {
            gate.notify_one();
        }
        h.chat.wait_idle().await;

        // The stopped session's reply never arrived; the other session's tool call ran.
        let stopped = h.transcript().await;
        assert_eq!(kinds(&stopped), ["user", "assistant", "notice"]);
        assert_eq!(notice_text(&stopped[2]), STOPPED_UNPRICED);
        assert_eq!(
            h.fake.seen().len(),
            3,
            "two first calls, and one more from the session that wasn't stopped"
        );
        let others = h.transcript_of(other).await;
        assert_eq!(
            kinds(&others),
            ["user", "assistant", "tool_result", "assistant"]
        );
        // Either reply can be the other session's: the two requests race to the fake.
        let ran: Vec<(String, bool)> = results(&others)
            .into_iter()
            .map(|(_, output, is_error)| (output, is_error))
            .collect();
        assert_eq!(ran, [(tools::NOTHING_COMPACTED.to_owned(), false)]);
    }

    #[tokio::test]
    async fn shutdown_stops_every_running_turn() {
        let g = gated(vec![
            calls_reply(&[("a", "history_search", SEARCH)]),
            calls_reply(&[("b", "history_search", SEARCH)]),
        ]);
        let h = harness(g.replies).await;
        let other = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        h.chat.send(h.user, other, "go".into(), None).await.unwrap();
        g.arrived.wait(0).await;
        g.arrived.wait(1).await;

        // Both calls are cut; their replies are never released.
        tokio::time::timeout(Duration::from_secs(1), h.chat.shutdown())
            .await
            .expect("shutdown cuts the calls instead of waiting for them");

        for session in [SESSION, other] {
            let entries = h.transcript_of(session).await;
            assert_eq!(
                kinds(&entries),
                ["user", "assistant", "notice"],
                "session {session}"
            );
        }
        assert_eq!(h.chat.running_turns(), 0);
    }

    #[tokio::test]
    async fn once_shutdown_begins_a_message_is_a_503_and_stores_nothing() {
        let h = harness(vec![]).await;
        h.chat.shutdown().await;
        let (status, body) = call(
            &app(&h),
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "hi" })),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(h.transcript().await.is_empty());
        assert!(h.fake.seen().is_empty());
    }

    #[tokio::test]
    async fn a_start_storing_its_message_as_shutdown_begins_starts_stopped_and_is_waited_for() {
        let h = harness(vec![]).await;
        let reservation = h.chat.reserve(SESSION).unwrap();
        let chat = Arc::clone(&h.chat);
        let shutdown = tokio::spawn(async move { chat.shutdown().await });
        // Shutdown waits for the start.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!shutdown.is_finished());

        h.chat.launch(reservation, SESSION, Start::Message);
        tokio::time::timeout(Duration::from_secs(1), shutdown)
            .await
            .expect("shutdown returns once the start's turn has ended")
            .unwrap();
        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["notice"]);
        assert_eq!(notice_text(&entries[0]), "Stopped as the server shut down.");
        assert!(h.fake.seen().is_empty(), "no model call");
    }

    /// Stop while a turn is starting (storing its message, or reading its folders' instructions
    /// on a machine) reaches it: it starts stopped, and makes no call.
    #[tokio::test]
    async fn stop_while_a_turn_starts_reaches_it_and_no_call_is_made() {
        let h = harness(vec![]).await;
        let reservation = h.chat.reserve(SESSION).unwrap();
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.chat.launch(reservation, SESSION, Start::Message);
        h.ended(SESSION).await;
        let entries = h.transcript().await;
        assert_eq!(kinds(&entries), ["notice"]);
        assert_eq!(notice_text(&entries[0]), "Stopped.");
        assert!(h.fake.seen().is_empty(), "no model call");
    }

    // Routes.

    #[tokio::test]
    async fn posts_need_a_json_content_type() {
        let h = harness(vec![]).await;
        let request = Request::builder()
            .method(Method::POST)
            .uri(messages_uri(SESSION))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("text=hi"))
            .unwrap();
        let response = app(&h).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert!(h.transcript().await.is_empty());
        let request = Request::builder()
            .method(Method::POST)
            .uri("/sessions")
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from("{}"))
            .unwrap();
        let response = app(&h).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    #[tokio::test]
    async fn another_users_session_is_404_everywhere_and_nothing_happens() {
        let h = harness(vec![text_reply("never sent")]).await;
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let theirs = app_as(&h, bob);
        let uri = format!("/sessions/{SESSION}");

        for (method, path, body) in [
            (Method::GET, uri.clone(), None),
            (Method::PATCH, uri.clone(), Some(json!({ "model": "a/b" }))),
            (
                Method::POST,
                messages_uri(SESSION),
                Some(json!({ "text": "hello" })),
            ),
            (Method::POST, format!("{uri}/stop"), Some(json!({}))),
            (Method::GET, format!("{uri}/context"), None),
            (Method::GET, format!("{uri}/events"), None),
            // A session that doesn't exist at all answers the same way.
            (Method::GET, "/sessions/999".to_owned(), None),
        ] {
            let (status, body) = call(&theirs, method.clone(), &path, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
            assert_eq!(body["error"], "no such session");
        }
        let (status, listed) = call(&theirs, Method::GET, "/sessions", None).await;
        assert_eq!((status, listed), (StatusCode::OK, json!([])));

        // Nothing started, stored or changed for the owner either.
        assert!(h.fake.seen().is_empty());
        assert!(h.transcript().await.is_empty());
        let (_, mine) = call(&app(&h), Method::GET, &uri, None).await;
        assert_eq!(mine["session"]["model"], "vendor/model");
        let (_, listed) = call(&app(&h), Method::GET, "/sessions", None).await;
        assert_eq!(listed.as_array().unwrap().len(), 1);
    }

    /// Sends `text` to `SESSION` while its turn runs, expecting it queued.
    /// A fake Codex behind `Machines::serve_fake_harness`: it answers the handshake, and in each
    /// turn asks to run `command`, then runs it if accepted, skips it if declined, and stops if
    /// cancelled. What it was sent goes in `heard`.
    fn fake_codex(command: &'static str, heard: Arc<Mutex<Vec<Value>>>) -> machines::FakeCli {
        fake_codex_holding(FakeCall::Command(command), heard, None)
    }

    /// What a fake Codex asks to do in each turn.
    #[derive(Clone, Copy)]
    enum FakeCall {
        Command(&'static str),
        /// A file change that adds this path.
        Change(&'static str),
    }

    /// `fake_codex`, asking for `call`, whose turns, once it is decided, wait for `hold` before
    /// they end, or end interrupted on a `turn/interrupt`.
    fn fake_codex_holding(
        call: FakeCall,
        heard: Arc<Mutex<Vec<Value>>>,
        hold: Option<Arc<tokio::sync::Notify>>,
    ) -> machines::FakeCli {
        Arc::new(move |_launch, mut input, output| {
            let (heard, hold) = (Arc::clone(&heard), hold.clone());
            Box::pin(async move {
                let send = |value: Value| {
                    let _ = output.send(value.to_string());
                };
                let item =
                    |method: &str, item: Value| json!({"method": method, "params": {"item": item}});
                let mut runs = 0;
                while let Some(Some(line)) = input.recv().await {
                    let message: Value = serde_json::from_str(&line).unwrap();
                    heard.lock().unwrap().push(message.clone());
                    let id = message["id"].clone();
                    match message["method"].as_str() {
                        Some("initialize") => {
                            send(json!({"id": id, "result": {"userAgent": "director/0.153.4"}}));
                        }
                        Some("thread/start" | "thread/resume") => {
                            send(json!({"id": id, "result": {"thread": {"id": "thread-1"}}}));
                        }
                        Some("turn/start") => {
                            runs += 1;
                            let exec = format!("exec-{runs}");
                            send(
                                json!({"id": id, "result": {"turn": {"id": format!("turn-{runs}")}}}),
                            );
                            let (started, asked) = match call {
                                FakeCall::Command(command) => (
                                    json!({"type": "commandExecution", "id": exec,
                                        "command": command, "cwd": "C:\\work", "status": "inProgress"}),
                                    json!({"id": 100 + runs,
                                        "method": "item/commandExecution/requestApproval",
                                        "params": {"itemId": exec, "command": command, "cwd": "C:\\work"}}),
                                ),
                                FakeCall::Change(path) => (
                                    json!({"type": "fileChange", "id": exec, "status": "inProgress",
                                        "changes": [{"path": path, "kind": {"type": "add"}}]}),
                                    json!({"id": 100 + runs, "method": "item/fileChange/requestApproval",
                                        "params": {"itemId": exec}}),
                                ),
                            };
                            send(item("item/started", started.clone()));
                            send(asked);
                            let Some(Some(answer)) = input.recv().await else {
                                return None;
                            };
                            let answer: Value = serde_json::from_str(&answer).unwrap();
                            heard.lock().unwrap().push(answer.clone());
                            let decision =
                                answer["result"]["decision"].as_str().unwrap().to_owned();
                            let mut done = started;
                            let status = if decision == "accept" {
                                "completed"
                            } else {
                                "declined"
                            };
                            done["status"] = json!(status);
                            done["exitCode"] = json!(0);
                            done["aggregatedOutput"] = json!("ran\n");
                            send(item("item/completed", done));
                            if decision != "cancel" {
                                let said = json!({"type": "agentMessage", "id": format!("msg-{runs}"),
                                    "text": format!("{decision}ed")});
                                send(item("item/completed", said));
                            }
                            send(
                                json!({"method": "thread/tokenUsage/updated", "params": {"tokenUsage": {
                                "total": {"inputTokens": 1000 * runs, "outputTokens": 10 * runs,
                                          "cachedInputTokens": 500 * runs}}}}),
                            );
                            let mut interrupted = decision == "cancel";
                            if let Some(hold) = &hold {
                                tokio::select! {
                                    () = hold.notified() => {}
                                    Some(Some(line)) = input.recv() => {
                                        let message: Value = serde_json::from_str(&line).unwrap();
                                        interrupted = message["method"] == "turn/interrupt";
                                        heard.lock().unwrap().push(message);
                                    }
                                }
                            }
                            let status = if interrupted {
                                "interrupted"
                            } else {
                                "completed"
                            };
                            send(
                                json!({"method": "turn/completed", "params": {"turn": {"status": status}}}),
                            );
                        }
                        _ => {}
                    }
                }
                None
            })
        })
    }

    /// A worker on Codex in `C:\work` on machine TOWER, which offers it, with shell_run's policy
    /// `policy`: its session and machine.
    async fn codex_worker(h: &Harness, policy: &'static str) -> (i64, i64) {
        harness_worker(h, "codex", policy).await
    }

    /// A worker on `provider`'s harness in `C:\work` on machine TOWER, which offers it, with
    /// shell_run's policy `policy`: its session and machine.
    async fn harness_worker(
        h: &Harness,
        provider: &'static str,
        policy: &'static str,
    ) -> (i64, i64) {
        let user = h.user;
        let (kind, model) = match provider {
            "codex" => ("codex", "gpt-5.6-luna"),
            _ => ("claude", "haiku"),
        };
        h.db.call(move |conn| {
            let report = format!(
                r#"[{{"kind":"{kind}","version":"1","models":[],"problems":[],"warnings":[]}}]"#
            );
            let machine: i64 = conn.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash, harnesses_json)
                 VALUES (?1, 'TOWER', 'windows', 'hash', ?2) RETURNING id",
                rusqlite::params![user.0, report],
                |row| row.get(0),
            )?;
            let session = sessions::create(
                conn,
                owner(conn, user),
                "worker",
                model,
                &Default::default(),
                provider,
                CallOptions::default(),
            )?;
            let policies = format!(r#"{{"shell_run":"{policy}"}}"#);
            conn.execute(
                r#"UPDATE chat_sessions SET machine_id = ?2, folders = '["C:\\work"]',
                       tool_policies = ?3 WHERE id = ?1"#,
                rusqlite::params![session.id, machine, policies],
            )?;
            Ok((session.id, machine))
        })
        .await
        .unwrap()
    }

    /// A Claude Code conversation the fake one no longer has.
    const GONE_CONVERSATION: &str = "00000000-0000-4000-8000-000000000000";

    /// A fake Claude Code behind `Machines::serve_fake_harness`, as the recordings show the real
    /// one: on each message it asks to run `command`; allowed, it runs it and reports; denied with
    /// an interrupt, its turn ends as an error, and it exits 1 once its input closes. Resuming
    /// `GONE_CONVERSATION`, it ends at once saying so. Its launches and what it was sent go in
    /// `heard`.
    fn fake_claude(command: &'static str, heard: Arc<Mutex<Vec<Value>>>) -> machines::FakeCli {
        Arc::new(move |launch, mut input, output| {
            let heard = Arc::clone(&heard);
            Box::pin(async move {
                heard
                    .lock()
                    .unwrap()
                    .push(serde_json::to_value(&launch).unwrap());
                let send = |value: Value| {
                    let _ = output.send(value.to_string());
                };
                let Launch::Claude { session, .. } = launch else {
                    panic!("{launch:?}")
                };
                let id = match session {
                    ClaudeSession::Resume(id) if id == GONE_CONVERSATION => {
                        send(
                            json!({"type": "result", "subtype": "error_during_execution",
                            "is_error": true, "num_turns": 0,
                            "usage": {"input_tokens": 0, "cache_creation_input_tokens": 0,
                                      "cache_read_input_tokens": 0, "output_tokens": 0},
                            "errors": [format!("No conversation found with session ID: {id}")]}),
                        );
                        return Some("it exited (exit code: 1)".to_owned());
                    }
                    ClaudeSession::New(id) | ClaudeSession::Resume(id) => id,
                };
                let (mut runs, mut failed) = (0, false);
                while let Some(Some(line)) = input.recv().await {
                    let message: Value = serde_json::from_str(&line).unwrap();
                    heard.lock().unwrap().push(message.clone());
                    if message["type"] != "user" {
                        continue;
                    }
                    runs += 1;
                    send(json!({"type": "system", "subtype": "init", "session_id": id}));
                    let call = format!("toolu_{runs}");
                    let bash = json!({"command": command, "description": "Run it"});
                    send(
                        json!({"type": "assistant", "message": {"id": format!("msg_{runs}a"),
                        "content": [{"type": "tool_use", "id": call, "name": "Bash", "input": bash}]}}),
                    );
                    send(
                        json!({"type": "control_request", "request_id": format!("req-{runs}"),
                        "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": bash,
                                    "tool_use_id": call}}),
                    );
                    let Some(Some(answer)) = input.recv().await else {
                        return None;
                    };
                    let answer: Value = serde_json::from_str(&answer).unwrap();
                    heard.lock().unwrap().push(answer.clone());
                    let decided = &answer["response"]["response"];
                    let usage = json!({"input_tokens": 10 * runs, "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 1000 * runs, "output_tokens": 5 * runs});
                    let result = |output: &str, is_error: bool| {
                        json!({"type": "user", "message": {"role": "user", "content": [
                            {"type": "tool_result", "tool_use_id": call, "content": output,
                             "is_error": is_error}]}})
                    };
                    failed = decided["interrupt"] == true;
                    if failed {
                        send(result(
                            "The user doesn't want to proceed with this tool use.",
                            true,
                        ));
                        send(
                            json!({"type": "user", "message": {"role": "user", "content": [
                            {"type": "text", "text": "[Request interrupted by user for tool use]"}]}}),
                        );
                        send(
                            json!({"type": "result", "subtype": "error_during_execution",
                            "is_error": true, "errors": ["[ede_diagnostic] stop_reason=tool_use"],
                            "usage": usage}),
                        );
                        continue;
                    }
                    let (output, said) = match decided["behavior"].as_str() {
                        Some("allow") => ("ran".to_owned(), "It ran."),
                        _ => (
                            decided["message"].as_str().unwrap().to_owned(),
                            "It didn't run.",
                        ),
                    };
                    send(result(&output, decided["behavior"] != "allow"));
                    send(
                        json!({"type": "assistant", "message": {"id": format!("msg_{runs}b"),
                        "content": [{"type": "text", "text": said}]}}),
                    );
                    send(
                        json!({"type": "result", "subtype": "success", "is_error": false,
                        "result": said, "usage": usage}),
                    );
                }
                failed.then(|| "it exited (exit code: 1)".to_owned())
            })
        })
    }

    /// A worker on Claude Code: its message starts a new conversation on its machine; a command
    /// its policy asks about waits for the user, with Claude Code denied and interrupted, and its
    /// exit 1 after that adds nothing; allowing it resumes the same conversation, which makes the
    /// call again, once, without review; the turn's tokens go on its last reply.
    #[tokio::test]
    async fn a_claude_code_worker_asks_through_director_and_runs_what_the_user_allows() {
        let h = harness(vec![]).await;
        let (session, machine) = harness_worker(&h, "claude-code", "ask").await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_claude("npm test", Arc::clone(&heard));
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        let entries = h.say_in(session, "Run the tests.").await;
        assert_eq!(kinds(&entries), ["user", "assistant"], "{entries:?}");
        let ChatEntry::Assistant { tool_calls, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(tool_calls[0].name, "Bash");
        let awaiting = h
            .chat
            .owned(h.user, session)
            .await
            .unwrap()
            .awaiting_approval;
        assert_eq!(awaiting.as_deref(), Some("toolu_1"));
        let sent = heard.lock().unwrap().clone();
        let conversation = sent[0]["session"]["new"].as_str().unwrap().to_owned();
        assert_eq!(sent[0]["kind"], "claude");
        assert_eq!(sent[0]["model"], "haiku");
        let message = sent.iter().find(|line| line["type"] == "user").unwrap();
        assert_eq!(message["message"]["content"], "Run the tests.");
        assert_eq!(
            sent.last().unwrap()["response"]["response"],
            json!({"behavior": "deny", "message": "Waiting for the user's approval.",
                   "interrupt": true})
        );

        h.chat
            .decide(
                h.user,
                session,
                Decision {
                    call_id: "toolu_1".to_owned(),
                    allow: true,
                },
            )
            .await
            .unwrap();
        h.chat.wait_for_turn(session).await;
        let entries = h.transcript_of(session).await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "assistant",
                "tool_result",
                "assistant"
            ],
            "{entries:?}"
        );
        assert_valid(&entries);
        let sent = heard.lock().unwrap().clone();
        let launches: Vec<&Value> = sent
            .iter()
            .filter(|line| line["kind"] == "claude")
            .collect();
        assert_eq!(launches[1]["session"]["resume"], conversation.as_str());
        let again = sent
            .iter()
            .filter(|line| line["type"] == "user")
            .nth(1)
            .unwrap();
        // Not naming the folder it runs in anyway: told it, Claude Code changes into it first, and
        // the command no longer matches the one allowed.
        assert_eq!(
            again["message"]["content"],
            "Your call waited for a decision. Allowed by the user.\nMake it again now, exactly as \
             it was: `npm test`."
        );
        // Made again once, with no review: the one call the user allowed.
        assert_eq!(
            sent.last().unwrap()["response"]["response"]["behavior"],
            "allow"
        );
        let ChatEntry::Assistant {
            text,
            cost,
            prompt_tokens,
            completion_tokens,
            ..
        } = &entries[5]
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("It ran."));
        assert_eq!(*cost, Some(UsdNanos::ZERO));
        // The second process's turn: 10 new and 1000 cached prompt tokens.
        assert_eq!((*prompt_tokens, *completion_tokens), (Some(1010), Some(5)));
    }

    /// A conversation Claude Code no longer has is said so, and the turn starts a new one in its
    /// place, which is kept for the next turn.
    #[tokio::test]
    async fn a_claude_code_conversation_that_is_gone_starts_anew_and_says_so() {
        let h = harness(vec![]).await;
        let (session, machine) = harness_worker(&h, "claude-code", "ask").await;
        h.db.call(move |conn| sessions::set_harness_session(conn, session, GONE_CONVERSATION))
            .await
            .unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_claude("npm test", Arc::clone(&heard));
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        let entries = h.say_in(session, "Run the tests.").await;
        assert_eq!(
            kinds(&entries),
            ["user", "notice", "assistant"],
            "{entries:?}"
        );
        assert_eq!(
            notice_text(&entries[1]),
            format!(
                "Claude Code couldn't resume this chat's conversation (No conversation found \
                 with session ID: {GONE_CONVERSATION}), so it starts a new one: it doesn't \
                 remember what came before."
            )
        );
        let sent = heard.lock().unwrap().clone();
        let launches: Vec<&Value> = sent
            .iter()
            .filter(|line| line["kind"] == "claude")
            .collect();
        assert_eq!(launches.len(), 2);
        assert_eq!(launches[0]["session"]["resume"], GONE_CONVERSATION);
        let new = launches[1]["session"]["new"].as_str().unwrap().to_owned();
        // The new one's message is the same.
        let message = sent.iter().find(|line| line["type"] == "user").unwrap();
        assert_eq!(message["message"]["content"], "Run the tests.");
        let stored =
            h.db.call(move |conn| sessions::harness_session(conn, session))
                .await
                .unwrap();
        assert_eq!(stored, Some(new));
    }

    /// Waits until the fake CLI has heard Director's answer `decision`, at most 10 s.
    async fn heard_decision(heard: &Mutex<Vec<Value>>, decision: &str) {
        let heard_it = async {
            while !heard
                .lock()
                .unwrap()
                .iter()
                .any(|line| line["result"]["decision"] == decision)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), heard_it)
            .await
            .expect("decided within 10 s");
    }

    /// A command the sentinel denies is declined with its reason, the CLI's turn goes on, and
    /// nothing waits for the user.
    #[tokio::test]
    async fn a_codex_command_the_sentinel_denies_is_declined_and_its_turn_goes_on() {
        let h = harness(vec![]).await;
        let (session, machine) = codex_worker(&h, "allow").await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_codex("rm -rf /", Arc::clone(&heard));
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        let entries = h.say_in(session, "Clean up.").await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "assistant"],
            "{entries:?}"
        );
        let ChatEntry::ToolResult {
            output, is_error, ..
        } = &entries[2]
        else {
            panic!()
        };
        assert_eq!((output.as_str(), *is_error), ("declined", true));
        assert_eq!(
            heard.lock().unwrap().last().unwrap()["result"]["decision"],
            "decline"
        );
        let awaiting = h
            .chat
            .owned(h.user, session)
            .await
            .unwrap()
            .awaiting_approval;
        assert_eq!(awaiting, None);
    }

    /// Where its policy lets a worker change files, a change inside its folders runs; one outside
    /// them, or to a protected name, waits for the user. TOWER runs Windows, so its paths read
    /// by Windows rules on any server.
    #[tokio::test]
    async fn a_codex_change_outside_its_folders_or_to_a_protected_name_waits_for_the_user() {
        for (path, asks) in [
            (r"C:\work\notes.md", false),
            (r"C:\elsewhere\notes.md", true),
            (r"C:\work\.env", true),
        ] {
            let h = harness(vec![]).await;
            let (session, machine) = codex_worker(&h, "allow").await;
            let heard = Arc::new(Mutex::new(Vec::new()));
            let machines = Arc::clone(&h.chat.env.machines);
            let cli = fake_codex_holding(FakeCall::Change(path), Arc::clone(&heard), None);
            let _machine =
                tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

            h.say_in(session, "Write the notes.").await;
            let decision = heard.lock().unwrap().last().unwrap()["result"]["decision"].clone();
            assert_eq!(decision, if asks { "cancel" } else { "accept" }, "{path}");
            let awaiting = h
                .chat
                .owned(h.user, session)
                .await
                .unwrap()
                .awaiting_approval;
            assert_eq!(awaiting.is_some(), asks, "{path}");
        }
    }

    /// A message sent while Codex works goes in after its turn, in the same process; Stop then
    /// interrupts the next turn, which ends saying so.
    #[tokio::test]
    async fn a_message_sent_meanwhile_reaches_the_same_codex_and_stop_interrupts_it() {
        // The cheap stage passes each command.
        let h = harness(vec![screen_reply(0.0), screen_reply(0.0)]).await;
        let (session, machine) = codex_worker(&h, "allow").await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let hold = Arc::new(tokio::sync::Notify::new());
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_codex_holding(
            FakeCall::Command("npm test"),
            Arc::clone(&heard),
            Some(Arc::clone(&hold)),
        );
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        h.chat
            .send(h.user, session, "Run the tests.".into(), None)
            .await
            .unwrap();
        heard_decision(&heard, "accept").await;
        h.chat
            .send(h.user, session, "And the docs.".into(), None)
            .await
            .unwrap();
        hold.notify_one();
        // Its second turn, on the queued message, asks and is allowed; Stop interrupts it.
        let second = async {
            while heard
                .lock()
                .unwrap()
                .iter()
                .filter(|line| line["result"]["decision"] == "accept")
                .count()
                < 2
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), second)
            .await
            .unwrap();
        h.chat.stop(h.user, session).await.unwrap();
        h.chat.wait_for_turn(session).await;

        let heard = heard.lock().unwrap().clone();
        let methods: Vec<&str> = heard
            .iter()
            .filter_map(|line| line["method"].as_str())
            .collect();
        assert_eq!(
            methods
                .iter()
                .filter(|method| **method == "initialize")
                .count(),
            1,
            "{methods:?}"
        );
        let turns: Vec<&Value> = heard
            .iter()
            .filter(|line| line["method"] == "turn/start")
            .collect();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[1]["params"]["input"][0]["text"], "And the docs.");
        assert!(methods.contains(&"turn/interrupt"), "{methods:?}");
        let entries = h.transcript_of(session).await;
        assert_valid(&entries);
        assert_eq!(notice_text(entries.last().unwrap()), "Stopped.");
    }

    /// A worker on Codex: its message starts the CLI on its machine; a command its policy asks
    /// about waits for the user with the CLI told no, and nothing of it stored as run; allowing
    /// it starts a turn that makes it again, once, without review; every reply costs nothing and
    /// the turn's tokens go on its last.
    #[tokio::test]
    async fn a_codex_worker_asks_through_director_and_runs_what_the_user_allows() {
        let h = harness(vec![]).await;
        let user = h.user;
        let session = h
            .db
            .call(move |conn| {
                let report = r#"[{"kind":"codex","version":"0.153.4","models":[],"problems":[],"warnings":[]}]"#;
                let machine: i64 = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash, harnesses_json)
                     VALUES (?1, 'TOWER', 'windows', 'hash', ?2) RETURNING id",
                    rusqlite::params![user.0, report],
                    |row| row.get(0),
                )?;
                let session = sessions::create(
                    conn,
                    owner(conn, user),
                    "worker",
                    "gpt-5.6-luna",
                    &Default::default(),
                    "codex",
                    CallOptions::default(),
                )?;
                conn.execute(
                    r#"UPDATE chat_sessions SET machine_id = ?2, folders = '["C:\\work"]',
                           tool_policies = '{"shell_run":"ask"}' WHERE id = ?1"#,
                    rusqlite::params![session.id, machine],
                )?;
                Ok((session.id, machine))
            })
            .await
            .unwrap();
        let (session, machine) = session;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_codex("npm test", Arc::clone(&heard));
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        let entries = h.say_in(session, "Run the tests.").await;
        assert_eq!(kinds(&entries), ["user", "assistant"], "{entries:?}");
        let ChatEntry::Assistant { tool_calls, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(tool_calls[0].name, "shell");
        assert_eq!(tool_calls[0].id, "exec-1");
        let awaiting = h.chat.owned(user, session).await.unwrap().awaiting_approval;
        assert_eq!(awaiting.as_deref(), Some("exec-1"));
        let sent = heard.lock().unwrap().clone();
        let turn = sent
            .iter()
            .find(|line| line["method"] == "turn/start")
            .unwrap();
        assert_eq!(turn["params"]["input"][0]["text"], "Run the tests.");
        assert_eq!(sent.last().unwrap()["result"]["decision"], "cancel");

        h.chat
            .decide(
                user,
                session,
                Decision {
                    call_id: "exec-1".to_owned(),
                    allow: true,
                },
            )
            .await
            .unwrap();
        h.chat.wait_for_turn(session).await;
        let entries = h.transcript_of(session).await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "assistant",
                "tool_result",
                "assistant"
            ]
        );
        assert_valid(&entries);
        let sent = heard.lock().unwrap().clone();
        let again = sent
            .iter()
            .filter(|line| line["method"] == "turn/start")
            .nth(1)
            .unwrap();
        assert_eq!(
            again["params"]["input"][0]["text"],
            "Your call waited for a decision. Allowed by the user.\nMake it again now, exactly as \
             it was: `npm test`."
        );
        // Made again once, with no review: the one call the user allowed.
        assert_eq!(sent.last().unwrap()["result"]["decision"], "accept");
        let ChatEntry::ToolResult {
            output, is_error, ..
        } = &entries[4]
        else {
            panic!()
        };
        assert_eq!((output.as_str(), *is_error), ("ran\n", false));
        let ChatEntry::Assistant {
            text,
            cost,
            prompt_tokens,
            ..
        } = &entries[5]
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("accepted"));
        assert_eq!(*cost, Some(UsdNanos::ZERO));
        // The second process's own count: its turn's tokens.
        assert_eq!(*prompt_tokens, Some(1000));
        let (provider, on): (String, Option<i64>) =
            h.db.call(move |conn| {
                conn.query_row(
                    "SELECT provider, model_machine_id FROM chat_entries
                     WHERE session_id = ?1 AND kind = 'assistant' ORDER BY id DESC LIMIT 1",
                    [session],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await
            .unwrap();
        // Its machine is its chat's, which the ledger reads: the column is the `machine`
        // provider's alone.
        assert_eq!((provider.as_str(), on), ("codex", None));

        // Its history is the CLI's: nothing here to compact, show, edit or branch, and it stays
        // on its harness.
        let invalid = |result: Result<(), SessionError>| match result {
            Err(SessionError::Invalid(why)) => why,
            other => panic!("{other:?}"),
        };
        let why = invalid(h.chat.compact(user, session, None).await);
        assert!(why.starts_with("Codex keeps its own history"), "{why}");
        invalid(h.chat.next_request(user, session).await.map(|_| ()));
        invalid(
            h.chat
                .send(user, session, "again".into(), Some(1))
                .await
                .map(|_| ()),
        );
        invalid(h.chat.show_branch(user, session, 1).await.map(|_| ()));
        let elsewhere: SessionUpdate =
            serde_json::from_value(json!({"provider": "openrouter", "model": "vendor/model"}))
                .unwrap();
        let why = invalid(h.chat.update(user, session, elsewhere).await.map(|_| ()));
        assert!(why.contains("stays on its harness"), "{why}");
    }

    #[tokio::test]
    async fn a_session_can_start_again_after_its_turn_ends() {
        let h = harness(vec![text_reply("one"), text_reply("two")]).await;
        h.say("a").await;
        h.say("b").await;
        assert_eq!(h.chat.running_turns(), 0);
        assert_eq!(h.transcript().await.len(), 4);
    }

    /// What a compaction leaves in the transcript after "first" (answered at length) and "second".
    const COMPACTED: [&str; 7] = [
        "user",
        "system",
        "assistant",
        "user",
        "compaction",
        "system",
        "assistant",
    ];

    #[tokio::test]
    async fn a_conversation_near_the_window_is_compacted_before_the_call() {
        // 25,000 tokens of answer, reported as 120,000: past the assumed window's threshold.
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply_with_tokens(&long, 120_000, 20),
            text_reply("Summary of it."),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        assert_eq!(kinds(&h.full_transcript_of(SESSION).await), COMPACTED);
        // The summary call: its own instructions, the part before the long answer, no tools.
        let summary_call = h.request_messages(1);
        assert_eq!(summary_call[0]["content"], compaction::SUMMARY_PROMPT);
        assert_eq!(
            summary_call[1]["content"],
            "<conversation>\n[User]: first\n</conversation>"
        );
        assert!(h.fake.seen()[1].body.get("tools").is_none());
        // Then the call it made room for: the summary, the request the cut fell inside of, and
        // what was kept.
        let after = h.request_messages(2);
        // The summary ends saying the rest can still be found (`compaction::RECALL_NOTE`).
        let summary = format!("Summary of it.{}", compaction::RECALL_NOTE);
        assert_eq!(
            after[1]["content"],
            compaction::summary_message(&summary).as_str()
        );
        assert_eq!(after[2]["content"], "first");
        assert_eq!(after[3]["content"], long.as_str());
        assert_eq!(after.last().unwrap()["content"], "second");
        // The summary call counts in the spend and shows among the calls.
        let (_, context) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{SESSION}/context"),
            None,
        )
        .await;
        assert_eq!(context["spend"]["model_calls"], 3);
        let summaries: Vec<&Value> = context["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| &call["summary"])
            .collect();
        // Newest first: the reply, the summary, the first reply.
        assert_eq!(summaries, [&json!(false), &json!(true), &json!(false)]);
    }

    /// A summary call that writes nothing still counts in the spend: its empty reply is stored,
    /// where no request sends it, and the turn stops with a notice.
    #[tokio::test]
    async fn a_summary_call_that_writes_nothing_still_counts_in_the_spend() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply_with_tokens(&long, 120_000, 20),
            text_reply(" "),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        let entries = h.full_transcript_of(SESSION).await;
        assert_eq!(
            kinds(&entries),
            ["user", "system", "assistant", "user", "assistant", "notice"]
        );
        assert_eq!(
            notice_text(entries.last().unwrap()),
            "Stopped: the conversation is too long for vendor/model, and compacting it failed: \
             the model wrote no summary (finish reason: Stop)."
        );
        let (_, context) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{SESSION}/context"),
            None,
        )
        .await;
        assert_eq!(context["spend"]["model_calls"], 2);
        let history =
            h.db.call(|conn| chat_store::history(conn, SESSION))
                .await
                .unwrap();
        assert_eq!(history.messages.len(), 3, "first, its answer, second");
    }

    #[tokio::test]
    async fn a_call_refused_as_too_long_is_compacted_and_made_again() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply(&long),
            failure(400, "prompt is too long: 210000 tokens > 200000 maximum"),
            text_reply("Summary."),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        assert_eq!(kinds(&h.full_transcript_of(SESSION).await), COMPACTED);
        assert_eq!(h.fake.seen().len(), 4);
        let summary = format!("Summary.{}", compaction::RECALL_NOTE);
        assert_eq!(
            h.request_messages(3)[1]["content"],
            compaction::summary_message(&summary).as_str()
        );
    }

    /// After a compaction the model finds what only the compacted part held, reads it word for
    /// word, and is told when an id isn't in the conversation. Before one, a search says there
    /// is nothing to search.
    #[tokio::test]
    async fn after_a_compaction_the_history_tools_find_and_read_what_it_took_out() {
        let long = "a".repeat(100_000);
        let early = [("h0", "history_search", r#"{"pattern":"x"}"#)];
        let later = [
            ("h1", "history_search", r#"{"pattern":"code word"}"#),
            ("h2", "history_read", r#"{"from":1,"limit":2}"#),
            ("h3", "history_read", r#"{"from":999}"#),
        ];
        let h = harness(vec![
            calls_reply(&early),
            text_reply("Noted."),
            text_reply_with_tokens(&long, 120_000, 20),
            text_reply("Summary."),
            calls_reply(&later),
            text_reply("It was PLUM."),
        ])
        .await;
        h.say("The code word is PLUM.").await; // 1, and its system entry 2
        h.say("next").await;
        // Compacted: everything before the long reply, which is kept with its request.
        let entries = h.say("What was the code word?").await;

        let got = results(&entries);
        assert_eq!(got.len(), 4, "{got:?}");
        assert_eq!(
            got[0].1,
            "Nothing in this conversation has been compacted: all of it is still in your \
             context."
        );
        let (search, read, missing) = (&got[1].1, &got[2].1, &got[3]);
        assert!(
            search.starts_with("1 entry of what was compacted, newest first:\n#1 user, "),
            "{search}"
        );
        assert!(search.contains(": The code word is PLUM.\n"), "{search}");
        assert!(read.starts_with("#1 user, "), "{read}");
        assert!(
            read.contains("\nThe code word is PLUM.\n\n#3 reply, "),
            "{read}"
        );
        assert!(
            read.ends_with("\n[call] history_search {\"pattern\":\"x\"}\n\n(Read on with from 4.)"),
            "{read}"
        );
        assert!(
            missing.2
                && missing
                    .1
                    .starts_with("there is no entry #999 in this conversation"),
            "{missing:?}"
        );
        // The summary the model was sent says the tools are there.
        let summary = format!("Summary.{}", compaction::RECALL_NOTE);
        assert_eq!(
            h.request_messages(4)[1]["content"],
            compaction::summary_message(&summary).as_str()
        );
    }

    /// A chat with the Director searches and reads the whole conversation of an agent below a
    /// manager it hired, and is refused another account's agent.
    #[tokio::test]
    async fn the_director_reads_the_history_of_any_agent_its_chats_hired() {
        // Sessions 2 to 4 are the hires below; another account's chat and its hire come after.
        let calls = [
            ("h1", "history_search", r#"{"pattern":"PLUM","agent":3}"#),
            ("h2", "history_read", r#"{"from":1,"agent":3}"#),
            ("h3", "history_search", r#"{"pattern":"PLUM","agent":6}"#),
        ];
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&calls),
            text_reply("Seen."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 10_000_000).await;
        let worker = hire(&h, manager, "worker", 1_000_000).await;
        hire(&h, SESSION, "worker", 1_000_000).await;
        let theirs =
            h.db.call(move |conn| {
                let bob = sessions::tests::insert_user(conn, "bob@example.com");
                let team = owner(conn, bob).team.id;
                conn.execute(
                    "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role,
                                                budget_nanos, parent_id)
                     VALUES (5, ?1, ?2, 'Bob', 'm', 'foreman', 100, NULL),
                            (6, ?1, ?2, 'Bob''s', 'm', 'worker', 10, 5)",
                    rusqlite::params![bob.0, team],
                )?;
                chat_store::queue_from(conn, worker, manager, "The code word is PLUM.")?;
                chat_store::deliver_queued(conn, worker)?;
                chat_store::queue_from(conn, 6, 5, "PLUM for Bob.")?;
                chat_store::deliver_queued(conn, 6)?;
                conn.query_row(
                    "SELECT MIN(id) FROM chat_entries WHERE session_id = ?1",
                    [worker],
                    |row| row.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        assert_eq!((worker, theirs), (3, 1), "the script names these ids");

        let got = results(&h.say("What did the worker hear?").await);
        let (search, read, refused) = (&got[0], &got[1], &got[2]);
        assert!(
            search
                .1
                .starts_with("1 entry of agent #3's conversation, newest first:\n#1 user, "),
            "{search:?}"
        );
        assert!(
            search.1.ends_with(
                "history_read with from set to an id and agent 3 reads on from that entry."
            ),
            "{search:?}"
        );
        assert!(
            read.1.starts_with("#1 user, ") && read.1.contains("\nThe code word is PLUM."),
            "{read:?}"
        );
        assert_eq!(
            (refused.1.as_str(), refused.2),
            (
                "no agent #6 works below you; agents_overview lists the ones that do",
                true
            )
        );
    }

    #[tokio::test]
    async fn a_second_refusal_for_length_in_a_turn_ends_it() {
        let long = "a".repeat(100_000);
        let too_long = || failure(400, "prompt is too long: 210000 tokens > 200000 maximum");
        let h = harness(vec![
            text_reply(&long),
            too_long(),
            text_reply("Summary."),
            too_long(),
            text_reply("never sent"),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;

        let entries = h.full_transcript_of(SESSION).await;
        assert_eq!(kinds(&entries)[4..], ["compaction", "system", "notice"]);
        assert_eq!(
            notice_text(entries.last().unwrap()),
            "The model call failed: the request was refused (400): prompt is too long: 210000 \
             tokens > 200000 maximum"
        );
        assert_eq!(h.fake.seen().len(), 4);
    }

    #[tokio::test]
    async fn context_compact_compacts_once_the_step_is_done_and_the_turn_goes_on() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply(&long),
            calls_reply(&[
                ("c1", "context_compact", r#"{"focus":"the plan"}"#),
                ("c2", "history_search", SEARCH),
            ]),
            text_reply("Summary."),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        let entries = h.say("second").await;

        let got = results(&entries);
        assert_eq!(
            (got[0].1.as_str(), got[0].2),
            (compaction::COMPACT_SCHEDULED, false)
        );
        assert_eq!(
            got[1].1,
            tools::NOTHING_COMPACTED,
            "the step finished first"
        );
        let summary_request = h.request_messages(2);
        assert!(
            summary_request[1]["content"]
                .as_str()
                .unwrap()
                .ends_with("</conversation>\n\nAdditional focus: the plan")
        );
        let after = h.request_messages(3);
        assert!(
            after[1]["content"]
                .as_str()
                .unwrap()
                .starts_with("The conversation before this point was compacted"),
            "{after:?}"
        );
        let kinds = kinds(&h.full_transcript_of(SESSION).await);
        assert_eq!(
            kinds[kinds.len() - 5..],
            [
                "tool_result",
                "tool_result",
                "compaction",
                "system",
                "assistant"
            ]
        );
        assert_eq!(
            h.fake.seen().len(),
            4,
            "no message from the user was needed"
        );
    }

    #[tokio::test]
    async fn context_compact_in_a_short_chat_answers_that_there_is_nothing_to_compact() {
        let h = harness(vec![
            calls_reply(&[("c1", "context_compact", "{}")]),
            text_reply("ok"),
        ])
        .await;
        let entries = h.say("hello").await;

        assert_eq!(
            results(&entries),
            [("c1".into(), compaction::NOTHING_TO_COMPACT.into(), true)]
        );
        assert_eq!(
            kinds(&entries)[1..],
            ["assistant", "tool_result", "assistant"]
        );
        assert_eq!(h.fake.seen().len(), 2, "no summary call");
    }

    #[tokio::test]
    async fn past_half_of_what_fits_the_steps_first_result_ends_with_a_context_note() {
        // The window is assumed (128k), less the 16,384 kept for the reply: 111,616 fit.
        let h = harness(vec![
            text_reply_with_tokens("ok", 60_000, 10),
            calls_reply(&[
                ("c1", "history_search", SEARCH),
                ("c2", "history_search", SEARCH),
            ]),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        let got = results(&h.say("second").await);

        let note = "[Context: 53% of what fits before compaction (60k of 112k tokens). Compact at \
                    a natural break with context_compact.]";
        assert_eq!(got[0].1, format!("{}\n\n{note}", tools::NOTHING_COMPACTED));
        assert_eq!(got[1].1, tools::NOTHING_COMPACTED, "only the first result");
    }

    #[tokio::test]
    async fn web_fetch_reads_a_url_the_user_gave_and_asks_before_one_only_the_model_wrote() {
        let site = crate::web::tests::site().await;
        let page = format!("http://{site}/page");
        let made_up = format!("http://{site}/text?note=secret");
        let fetch = |url: &str| json!({ "url": url }).to_string();
        let h = harness(vec![
            calls_reply(&[("c1", "web_fetch", &fetch(&format!("{page}#intro")))]),
            text_reply("Read."),
            calls_reply(&[("c2", "web_fetch", &fetch(&made_up))]),
            text_reply("Done."),
        ])
        .await;
        let got = results(&h.say(&format!("Summarize {page}, please.")).await);
        assert!(
            got[0].1.starts_with(&format!("{page}\n\n")) && got[0].1.contains("# Hello"),
            "{got:?}"
        );
        assert!(!got[0].2);

        h.say("And the other page?").await;
        assert_eq!(
            awaiting(&h).await.as_deref(),
            Some("c2"),
            "only the user may allow it"
        );
        decide_call(&h, "c2", true).await;
        let got = results(&h.transcript().await);
        assert_eq!(got[1].1, format!("{made_up}\n\nplain text"));
    }

    /// The item each of the fake's requests `calls` carried, and the reply it got: requests and
    /// replies pair in the order the requests came.
    fn mapped_items(
        h: &Harness,
        calls: std::ops::Range<usize>,
        replies: &[&str],
    ) -> Vec<(String, String)> {
        calls
            .zip(replies)
            .map(|(n, reply)| {
                let item = h.request_messages(n)[1]["content"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                (item, (*reply).to_owned())
            })
            .collect()
    }

    #[tokio::test]
    async fn llm_map_calls_the_model_once_an_item_and_returns_the_results_in_order() {
        let map = json!({ "prompt": "Upper-case it.", "items": ["a", "b", "c"] }).to_string();
        let h = harness(vec![
            calls_reply(&[("c1", "llm_map", &map)]),
            text_reply("R1"),
            text_reply("R2"),
            text_reply("R3"),
            text_reply("Mapped."),
        ])
        .await;
        let got = results(&h.say("Map them.").await);

        assert_eq!(h.request_messages(1)[0]["content"], "Upper-case it.");
        let mut by_item = mapped_items(&h, 1..4, &["R1", "R2", "R3"]);
        by_item.sort();
        let lines: Vec<String> = by_item
            .iter()
            .enumerate()
            .map(|(i, (_, reply))| format!(r#"{{"i":{i},"ok":true,"result":"{reply}"}}"#))
            .collect();
        let (summary, rest) = got[0].1.split_once('\n').unwrap();
        assert!(
            summary.starts_with("3 of 3 items done on OpenRouter vendor/model, for $"),
            "{summary}"
        );
        assert_eq!(rest, lines.join("\n"));
        assert!(!got[0].2);
        let spent =
            h.db.call(|conn| {
                conn.query_row(
                    "SELECT provider, model, calls, cost_nanos, prompt_tokens FROM tool_spend",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    },
                )
            })
            .await
            .unwrap();
        assert_eq!(
            spent,
            (
                "openrouter".into(),
                "vendor/model".into(),
                3,
                3 * 12_500,
                300
            )
        );
    }

    #[tokio::test]
    async fn llm_map_never_has_more_than_8_calls_in_flight() {
        let items: Vec<String> = (0..10).map(|i| format!("item {i}")).collect();
        let map = json!({ "prompt": "p", "items": items }).to_string();
        let g = gated((0..10).map(|i| text_reply(&format!("R{i}"))).collect());
        let mut script = vec![calls_reply(&[("c1", "llm_map", &map)])];
        script.extend(g.replies);
        script.push(text_reply("Done."));
        let h = harness(script).await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        for i in 0..8 {
            g.arrived.wait(i).await;
        }
        let ninth = tokio::time::timeout(Duration::from_millis(300), g.arrived.0[8].notified());
        assert!(
            ninth.await.is_err(),
            "a ninth call started with 8 in flight"
        );
        g.gates[0].notify_one();
        g.arrived.wait(8).await;
        for gate in &g.gates[1..] {
            gate.notify_one();
        }
        h.ended(SESSION).await;
        let got = results(&h.transcript().await);
        assert!(got[0].1.starts_with("10 of 10 items done"), "{got:?}");
    }

    #[tokio::test]
    async fn stop_during_llm_map_keeps_the_finished_items_and_cuts_the_rest() {
        let map = json!({ "prompt": "p", "items": ["a", "b", "c"] }).to_string();
        let g = gated(vec![text_reply("R0"), text_reply("R1"), text_reply("R2")]);
        let mut script = vec![calls_reply(&[("c1", "llm_map", &map)])];
        script.extend(g.replies);
        let h = harness(script).await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        for i in 0..3 {
            g.arrived.wait(i).await;
        }
        g.gates[0].notify_one();
        // Time for the released reply to land; the others hold until they are cut.
        tokio::time::sleep(Duration::from_millis(500)).await;
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.ended(SESSION).await;

        let got = results(&h.transcript().await);
        let (summary, lines) = got[0].1.split_once('\n').unwrap();
        assert!(summary.starts_with("1 of 3 items done"), "{summary}");
        assert_eq!(lines.matches("stopped while the model replied").count(), 2);
        let calls =
            h.db.call(|conn| {
                conn.query_row("SELECT calls FROM tool_spend", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(calls, 3, "the finished call and the two cut are paid for");
    }

    #[tokio::test]
    async fn llm_map_reads_its_items_from_a_file_and_writes_its_results_to_one() {
        let map = json!({ "prompt": "p", "input": "items.jsonl", "output": "out/results.jsonl",
                          "json": true })
        .to_string();
        let h = harness(vec![
            calls_reply(&[("c1", "llm_map", &map)]),
            text_reply("{\"n\": 1}"),
            text_reply("not json"),
            text_reply("Wrote them."),
        ])
        .await;
        let ws = dunce::canonicalize(h.files.path().join("ws")).unwrap();
        std::fs::write(ws.join("items.jsonl"), "\"first\"\n{\"second\": 2}\n").unwrap();
        let folders = json!([ws]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();
        let got = results(&h.say("Map the file.").await);

        assert_eq!(
            got[0].1,
            "1 of 2 items done on OpenRouter vendor/model, for $0.000025. The results are in \
             out/results.jsonl, a line per item in order."
        );
        let pairs = mapped_items(&h, 1..3, &["{\"n\": 1}", "not json"]);
        let first_ok = pairs
            .iter()
            .any(|(item, reply)| item == "first" && reply.starts_with('{'));
        let written = std::fs::read_to_string(ws.join("out").join("results.jsonl")).unwrap();
        let lines: Vec<Value> = written
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let (good, bad) = if first_ok { (0, 1) } else { (1, 0) };
        assert_eq!(
            lines[good],
            json!({ "i": good, "ok": true, "result": { "n": 1 } })
        );
        assert_eq!(lines[bad]["ok"], false);
        assert!(
            lines[bad]["error"]
                .as_str()
                .unwrap()
                .starts_with("not JSON")
        );
    }

    #[tokio::test]
    async fn llm_map_refuses_a_map_whose_worst_case_the_allowance_cant_hold() {
        let map = json!({ "prompt": "p", "items": ["a", "b", "c"] }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("c1", "llm_map", &map)]),
            text_reply("Too dear."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        // Three replies of up to 1,000 tokens at $5 a million: $0.015 at least.
        make_foreman(&h, SESSION, 10_000_000).await;
        let got = results(&h.say("Map them.").await);
        assert!(
            got[0]
                .1
                .starts_with("not run: the map could cost up to $0.015"),
            "{got:?}"
        );
        assert_eq!(
            h.fake.seen().len(),
            3,
            "the prices, then two turn calls: no map call"
        );
    }

    #[tokio::test]
    async fn the_defaults_route_names_the_model_and_provider_a_new_session_gets() {
        let h = harness(vec![]).await;
        let (status, body) = call(&app(&h), Method::GET, "/sessions/defaults", None).await;
        assert_eq!(
            (status, body),
            (
                StatusCode::OK,
                json!({ "model": "vendor/model", "provider": "openrouter" })
            )
        );
    }

    #[tokio::test]
    async fn the_tools_route_lists_each_toolset_with_its_tools_and_whether_they_write() {
        let h = harness(vec![]).await;
        let (status, body) = call(&app(&h), Method::GET, "/tools", None).await;
        assert_eq!(status, StatusCode::OK);
        let sets: Vec<(&str, &str)> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["id"].as_str().unwrap(), s["label"].as_str().unwrap()))
            .collect();
        assert_eq!(
            sets,
            [
                ("usage", "Usage"),
                ("history", "History"),
                ("wiki", "Wiki"),
                ("notes", "Notes"),
                ("files", "Files"),
                ("shell", "Shell"),
                ("agents", "Agents"),
                ("models", "Models"),
                ("wake", "Wake"),
                ("context", "Context"),
                ("web", "Web"),
                ("llm", "LLM"),
                ("python", "Python"),
                ("terminal", "Terminal")
            ]
        );
        let needs: Vec<(bool, bool, bool)> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["needs_folder"].as_bool().unwrap(),
                    s["hirers_only"].as_bool().unwrap(),
                    s["directors_only"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            needs,
            [
                (false, false, false),
                (false, false, false),
                (false, false, false),
                (false, false, true),
                (true, false, false),
                (true, false, false),
                (false, true, false),
                // models
                (false, false, false),
                (false, false, false),
                (false, false, false),
                (false, false, false),
                (false, false, false),
                (true, false, false),
                (true, false, false)
            ]
        );
        let tools: Vec<&Value> = body
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["tools"].as_array().unwrap())
            .collect();
        let summary: Vec<(&str, bool)> = tools
            .iter()
            .map(|t| (t["name"].as_str().unwrap(), t["writes"].as_bool().unwrap()))
            .collect();
        assert_eq!(
            summary,
            [
                ("usage_openrouter_credits", false),
                ("history_search", false),
                ("history_read", false),
                ("wiki_list", false),
                ("wiki_read", false),
                ("wiki_search", false),
                ("wiki_write", true),
                ("wiki_edit", true),
                ("wiki_delete", true),
                ("notes_read", false),
                ("notes_write", true),
                ("notes_edit", true),
                ("files_list", false),
                ("files_read", false),
                ("files_search", false),
                ("files_write", true),
                ("files_edit", true),
                ("shell_run", true),
                ("shell_start", true),
                ("shell_stop", true),
                ("agents_delegate", true),
                ("agents_overview", false),
                ("agents_decide", true),
                ("models_pick", false),
                ("wake_after", true),
                ("context_compact", false),
                ("web_search", false),
                ("web_fetch", false),
                ("llm_map", true),
                ("python_run", true),
                ("terminal_send", true)
            ]
        );
        assert_eq!(body[4]["tools"].as_array().unwrap().len(), 5);
        assert!(
            tools
                .iter()
                .all(|t| !t["summary"].as_str().unwrap().is_empty())
        );
    }

    #[tokio::test]
    async fn the_file_tools_work_only_in_the_chats_folders_and_protected_names_ask() {
        let h = harness(vec![
            calls_reply(&[("c1", "files_read", r#"{"path":"notes.md"}"#)]),
            text_reply("no folders"),
            calls_reply(&[
                ("c2", "files_list", r#"{"path":"."}"#),
                ("c3", "files_read", r#"{"path":"notes.md","offset":2}"#),
                ("c4", "files_read", r#"{"path":"../data/secret.key"}"#),
                ("c5", "files_search", r#"{"pattern":"first|TOKEN"}"#),
                ("c6", "files_read", r#"{"path":".env"}"#),
            ]),
            text_reply("done"),
        ])
        .await;
        let ws = h.files.path().join("ws");
        std::fs::write(ws.join("notes.md"), "first\nsecond\n").unwrap();
        std::fs::write(ws.join(".env"), "TOKEN=x").unwrap();
        std::fs::write(h.files.path().join("data/secret.key"), "k").unwrap();

        // With no folders: the file tools aren't offered, and a call anyway doesn't run.
        let entries = h.say("read my notes").await;
        assert!(
            !h.request_tools(0)
                .unwrap()
                .contains(&"files_read".to_owned())
        );
        assert_eq!(
            results(&entries),
            [(
                "c1".to_owned(),
                "files_read needs a folder, and the chat has none".to_owned(),
                true
            )]
        );

        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();

        // With one: they're offered and read inside it; the data directory is refused, a search
        // passes over a protected name, and reading one waits for the user although files_read
        // is allowed.
        let entries = h.say("now?").await;
        let offered = h.request_tools(2).unwrap();
        assert!(offered.ends_with(&[
            "files_list".to_owned(),
            "files_read".to_owned(),
            "files_search".to_owned(),
            "files_write".to_owned(),
            "files_edit".to_owned(),
            "shell_run".to_owned(),
            "shell_start".to_owned(),
            "shell_stop".to_owned(),
            "models_pick".to_owned(),
            "wake_after".to_owned(),
            "context_compact".to_owned(),
            "web_fetch".to_owned(),
            "llm_map".to_owned(),
            "python_run".to_owned(),
            "terminal_send".to_owned()
        ]));
        let got = results(&entries);
        assert_eq!(got.len(), 5, "c1 to c5 answered, c6 waiting: {got:?}");
        let (_, listing, failed) = &got[1];
        assert!(!failed);
        assert!(
            listing.contains("\nf .env 7\n") && listing.contains("\nf notes.md 13\n"),
            "{listing}"
        );
        assert_eq!(
            got[2],
            ("c3".to_owned(), "     2\tsecond\n".to_owned(), false)
        );
        let (_, why, failed) = &got[3];
        assert!(*failed && why.contains("data directory"), "{why}");
        let (_, found, failed) = &got[4];
        assert!(!failed);
        assert!(
            found.contains("notes.md\n1: first\n")
                && found.contains("[not searched: 1 file whose name usually holds secrets")
                && !found.contains("TOKEN"),
            "{found}"
        );
        assert_eq!(awaiting(&h).await.as_deref(), Some("c6"));

        h.chat
            .decide(
                h.user,
                SESSION,
                Decision {
                    call_id: "c6".into(),
                    allow: true,
                },
            )
            .await
            .unwrap();
        h.chat.wait_for_turn(SESSION).await;
        let got = results(&h.transcript().await);
        assert_eq!(
            got[5],
            ("c6".to_owned(), "     1\tTOKEN=x\n".to_owned(), false)
        );
    }

    /// A model's change to a page that shapes every agent in the team (`agents/`, `skills/`, the
    /// index) waits for the user, whatever its policy; other pages it writes freely.
    #[tokio::test]
    async fn a_models_write_to_the_teams_agent_types_waits_for_the_user() {
        let free = json!({ "path": "how/x", "content": "x" });
        let kind = json!({ "path": "agents/x", "content": "---\nname: x\n---\nDo." });
        let h = harness(vec![
            calls_reply(&[
                ("a", "wiki_write", &free.to_string()),
                ("b", "wiki_write", &kind.to_string()),
            ]),
            text_reply("Done."),
        ])
        .await;
        let team = team_of(&h.db, h.user).id;
        let page = move |path: &'static str| {
            move |conn: &mut rusqlite::Connection| wiki::read(conn, team, path)
        };
        h.say("File a type.").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("b"));
        assert!(h.db.call(page("how/x")).await.unwrap().is_some());
        assert_eq!(h.db.call(page("agents/x")).await.unwrap(), None);

        decide_call(&h, "b", true).await;
        assert!(h.db.call(page("agents/x")).await.unwrap().is_some());
    }

    /// A model deletes a fixed papercut at once; deleting one of the team's agent types waits
    /// for the user, as writing one does.
    #[tokio::test]
    async fn a_models_delete_of_an_agent_type_waits_for_the_user() {
        let papercut = json!({ "path": "papercuts/x" });
        let kind = json!({ "path": "agents/x" });
        let h = harness(vec![
            calls_reply(&[
                ("a", "wiki_delete", &papercut.to_string()),
                ("b", "wiki_delete", &kind.to_string()),
            ]),
            text_reply("Done."),
        ])
        .await;
        let (team, user) = (team_of(&h.db, h.user).id, h.user);
        h.db.call(move |conn| {
            for (path, text) in [
                ("papercuts/x", "Slow."),
                ("agents/x", "---\nname: x\n---\nDo."),
            ] {
                wiki::write(
                    conn,
                    team,
                    path,
                    Some(text),
                    wiki::Author::Person(user),
                    None,
                )?
                .unwrap();
            }
            Ok(())
        })
        .await
        .unwrap();
        let page = move |path: &'static str| {
            move |conn: &mut rusqlite::Connection| wiki::read(conn, team, path)
        };
        h.say("Close them.").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("b"));
        assert_eq!(h.db.call(page("papercuts/x")).await.unwrap(), None);
        assert!(h.db.call(page("agents/x")).await.unwrap().is_some());

        decide_call(&h, "b", true).await;
        assert_eq!(h.db.call(page("agents/x")).await.unwrap(), None);
    }

    /// A chat writes, edits and reads its team's wiki; each change is a revision by its chat.
    #[tokio::test]
    async fn a_chat_writes_edits_and_reads_its_teams_wiki() {
        let write = json!({ "path": "how/build", "content": "Run pnpm check.\n" });
        let edit = json!({ "path": "how/build", "old_text": "pnpm check", "new_text": "pnpm check, 2 min" });
        let read = json!({ "path": "how/build" });
        let h = harness(vec![
            calls_reply(&[
                ("w", "wiki_write", &write.to_string()),
                ("e", "wiki_edit", &edit.to_string()),
                ("r", "wiki_read", &read.to_string()),
            ]),
            text_reply("Filed."),
        ])
        .await;
        let entries = h.say("File how to build.").await;

        assert_eq!(
            results(&entries),
            [
                ("w".into(), "wrote how/build: revision 1".into(), false),
                (
                    "e".into(),
                    "edited how/build: replaced 1 occurrence, at line 1; revision 2".into(),
                    false
                ),
                ("r".into(), "     1\tRun pnpm check, 2 min.\n".into(), false),
            ]
        );
        let team = team_of(&h.db, h.user).id;
        let history =
            h.db.call(move |conn| wiki::revisions(conn, team, "how/build"))
                .await
                .unwrap();
        assert!(
            history
                .iter()
                .all(|r| r.author == Some(wiki::Author::Agent(SESSION)))
        );
    }

    /// A chat under way offers the names its system entry froze, older ones included: a call by
    /// an old name runs the tool as it is named now, under that tool's policy, and the machine
    /// gets its own name for it.
    #[tokio::test]
    async fn a_call_by_a_tools_old_name_runs_the_tool_as_named_now() {
        let h = harness(vec![
            calls_reply(&[
                ("a", "list_dir", r#"{"path":"."}"#),
                ("b", "write_file", r#"{"path":"new.txt","content":"x"}"#),
            ]),
            text_reply("Listed it; the write is denied."),
        ])
        .await;
        let ws = std::path::PathBuf::from(give_folder(&h).await);
        std::fs::write(ws.join("notes.md"), "hi").unwrap();
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "files_write": "deny" } }),
        )
        .await;
        let entries = h.say("look").await;

        let got = results(&entries);
        let (_, listing, failed) = &got[0];
        assert!(!failed && listing.contains("f notes.md 2"), "{listing}");
        assert_eq!(
            got[1],
            (
                "b".to_owned(),
                "write_file is denied in this session's tool settings".to_owned(),
                true
            )
        );
        assert!(!ws.join("new.txt").exists());
    }

    #[tokio::test]
    async fn the_writing_tools_change_files_in_the_folders_and_ask_inside_git() {
        let h = harness(vec![
            calls_reply(&[
                (
                    "w1",
                    "files_write",
                    r#"{"path":"src/new.rs","content":"fn a() {}\n"}"#,
                ),
                (
                    "w2",
                    "files_edit",
                    r#"{"path":"src/new.rs","old_text":"a()","new_text":"b()"}"#,
                ),
                (
                    "w3",
                    "files_write",
                    r#"{"path":"../out.txt","content":"x"}"#,
                ),
                (
                    "w4",
                    "files_write",
                    r#"{"path":".git/hooks/pre-commit","content":"echo hi"}"#,
                ),
            ]),
            // w4 is reviewed before it asks.
            review_reply("allow", "low"),
            text_reply("done"),
        ])
        .await;
        let ws = h.files.path().join("ws");
        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("write some code").await);
        assert_eq!(got.len(), 3, "w1 to w3 answered, w4 waiting: {got:?}");
        assert!(
            got[0].1.starts_with("created ") && !got[0].2,
            "{:?}",
            got[0]
        );
        assert!(
            got[1].1.ends_with("replaced 1 occurrence, at line 1") && !got[1].2,
            "{:?}",
            got[1]
        );
        assert!(
            got[2].2 && got[2].1.contains("outside the chat's folders"),
            "{:?}",
            got[2]
        );
        let new = ws.join("src").join("new.rs");
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "fn b() {}\n");
        assert!(!h.files.path().join("out.txt").exists());
        // Writing inside .git waits for the user, although write_file is allowed.
        assert_eq!(awaiting(&h).await.as_deref(), Some("w4"));
        assert!(!ws.join(".git").exists());
        assert_eq!(running(&h).await, None, "cleared with each result");

        decide_call(&h, "w4", true).await;
        let hook = ws.join(".git").join("hooks").join("pre-commit");
        assert_eq!(std::fs::read_to_string(hook).unwrap(), "echo hi");
        assert_eq!(running(&h).await, None);
    }

    #[tokio::test]
    async fn a_file_tool_set_to_ask_waits_only_once_its_path_is_allowed() {
        let h = harness(vec![
            calls_reply(&[
                ("r1", "files_read", r#"{"path":"../outside.txt"}"#),
                ("r2", "files_read", r#"{"path":"notes.md"}"#),
            ]),
            text_reply("done"),
        ])
        .await;
        let ws = h.files.path().join("ws");
        std::fs::write(ws.join("notes.md"), "first\n").unwrap();
        std::fs::write(h.files.path().join("outside.txt"), "x").unwrap();
        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "files_read": "ask" } }),
        )
        .await;

        // A path the chat can't have is refused without asking; one it can waits for the user.
        let got = results(&h.say("read them").await);
        assert_eq!(got.len(), 1, "r1 answered, r2 waiting: {got:?}");
        assert!(
            got[0].2 && got[0].1.contains("outside the chat's folders"),
            "{:?}",
            got[0]
        );
        assert_eq!(awaiting(&h).await.as_deref(), Some("r2"));

        decide_call(&h, "r2", true).await;
        let got = results(&h.transcript().await);
        assert_eq!(
            got[1],
            ("r2".to_owned(), "     1\tfirst\n".to_owned(), false)
        );
    }

    #[tokio::test]
    async fn python_run_is_reviewed_keeps_its_variables_stops_and_ends_with_its_chat() {
        let cell = |code: &str| json!({ "code": code }).to_string();
        let h = harness(vec![
            calls_reply(&[(
                "p1",
                "python_run",
                &cell("rows = [1, 2, 3]\nprint('loaded')"),
            )]),
            flagged(),
            review_reply("allow", "low"),
            calls_reply(&[("p2", "python_run", &cell("sum(rows)"))]),
            flagged(),
            review_reply("allow", "low"),
            text_reply("6"),
            calls_reply(&[(
                "p3",
                "python_run",
                &cell("import time\nwhile True:\n    time.sleep(0.05)"),
            )]),
            flagged(),
            review_reply("allow", "low"),
            text_reply("stopped"),
        ])
        .await;
        let ws = h.files.path().join("ws");
        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("Load the rows and sum them.").await);
        assert_eq!(
            got[..2],
            [
                ("p1".to_owned(), "loaded".to_owned(), false),
                ("p2".to_owned(), "6".to_owned(), false)
            ]
        );
        let reviewed = h.fake.seen()[2].body.to_string();
        assert!(
            reviewed.contains("python_run") && reviewed.contains("rows = [1, 2, 3]"),
            "the reviewer is shown the cell: {reviewed}"
        );

        h.chat
            .send(h.user, SESSION, "Spin.".into(), None)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while running(&h).await.as_deref() != Some("p3") {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("p3 starts running");
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.ended(SESSION).await;
        let got = results(&h.transcript().await);
        assert!(
            got[2].1.starts_with(
                "stopped by the user: the cell was interrupted; the variables are kept"
            ),
            "{got:?}"
        );
        let kernels = || {
            h.chat
                .env
                .machines
                .this_computer()
                .unwrap()
                .sessions
                .owners()
        };
        assert_eq!(kernels(), ["chat-1"]);

        let (status, _) = call(
            &app(&h),
            Method::PATCH,
            &format!("/sessions/{SESSION}"),
            Some(json!({ "archived": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        tokio::time::timeout(Duration::from_secs(10), async {
            while !kernels().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("archiving the chat ends its kernel");
    }

    #[tokio::test]
    async fn terminal_send_is_reviewed_only_when_it_presses_enter_and_ends_with_its_chat() {
        let send = |keys: &[&str], wait: u64| json!({ "keys": keys, "wait_seconds": wait });
        let h = harness(vec![
            calls_reply(&[(
                "t1",
                "terminal_send",
                &send(&["echo from-the-terminal", "Enter"], 15).to_string(),
            )]),
            flagged(),
            review_reply("allow", "low"),
            calls_reply(&[(
                "t2",
                "terminal_send",
                &send(&["echo only-typed"], 2).to_string(),
            )]),
            text_reply("Done."),
        ])
        .await;
        let ws = h.files.path().join("ws");
        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("Use the terminal.").await);
        assert!(
            got[0].1.lines().any(|line| line == "from-the-terminal"),
            "{got:?}"
        );
        assert!(got[1].1.contains("echo only-typed"), "{got:?}");
        let reviewed = h.fake.seen()[2].body.to_string();
        assert!(
            reviewed.contains("terminal_send") && reviewed.contains("echo from-the-terminal"),
            "{reviewed}"
        );
        assert_eq!(
            h.fake.seen().len(),
            5,
            "a call, its review's two, a call with no review, the answer"
        );

        let terminals = || {
            h.chat
                .env
                .machines
                .this_computer()
                .unwrap()
                .terminals
                .owners()
        };
        assert_eq!(terminals(), ["chat-1"]);
        let (status, _) = call(
            &app(&h),
            Method::DELETE,
            &format!("/sessions/{SESSION}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        tokio::time::timeout(Duration::from_secs(10), async {
            while !terminals().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("deleting the chat ends its terminal");
    }

    #[tokio::test]
    async fn the_shell_asks_first_runs_in_the_folder_and_stop_kills_it() {
        let (hello, long) = if cfg!(windows) {
            ("Write-Output hello-from-the-shell", "Start-Sleep 60")
        } else {
            ("echo hello-from-the-shell", "sleep 60")
        };
        let hello = json!({ "command": hello }).to_string();
        let long = json!({ "command": long }).to_string();
        let h = harness(vec![
            calls_reply(&[("s1", "shell_run", &hello)]),
            flagged(),
            review_reply("ask_user", "medium"),
            text_reply("said hello"),
            calls_reply(&[("s2", "shell_run", &long)]),
            flagged(),
            review_reply("allow", "low"),
            text_reply("stopped"),
        ])
        .await;
        let ws = h.files.path().join("ws");
        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();

        // The reviewer leaves it to the user; allowed, it runs in the chat's folder.
        let got = results(&h.say("say hello").await);
        assert!(got.is_empty(), "{got:?}");
        assert_eq!(awaiting(&h).await.as_deref(), Some("s1"));
        decide_call(&h, "s1", true).await;
        let got = results(&h.transcript().await);
        assert!(
            !got[0].2
                && got[0].1.contains("exited with code 0")
                && got[0].1.contains("hello-from-the-shell"),
            "{:?}",
            got[0]
        );

        // Allowed by the reviewer, a long command runs until Stop kills it, well before its
        // timeout.
        h.chat
            .send(h.user, SESSION, "wait".into(), None)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while running(&h).await.as_deref() != Some("s2") {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("s2 starts running");
        let stopped_at = Instant::now();
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.chat.wait_for_turn(SESSION).await;
        assert!(stopped_at.elapsed() < Duration::from_secs(20));
        let got = results(&h.transcript().await);
        let (id, output, failed) = &got[1];
        assert_eq!(id, "s2");
        assert!(
            *failed
                && (output.starts_with("stopped by the user")
                    || output == "not run: stopped by the user before it started"),
            "{output}"
        );
        assert_eq!(running(&h).await, None);
    }

    // The sentinel.

    /// A shell call's arguments: the `windows` command on Windows, else the `unix` one.
    fn shell_args(windows: &str, unix: &str) -> String {
        json!({ "command": if cfg!(windows) { windows } else { unix } }).to_string()
    }

    /// The review on call `call_id`'s result.
    fn review_on<'a>(entries: &'a [ChatEntry], call_id: &str) -> Option<&'a sentinel::ToolReview> {
        entries.iter().find_map(|entry| match entry {
            ChatEntry::ToolResult {
                tool_call_id,
                review,
                ..
            } if tool_call_id == call_id => review.as_ref(),
            _ => None,
        })
    }

    #[tokio::test]
    async fn the_reviewer_sees_only_the_users_words_and_the_call_and_what_it_allows_runs() {
        // Prints marker-2, which the command itself doesn't contain.
        let marker = shell_args(r#"Write-Output "marker-$(1+1)""#, "echo marker-$((1+1))");
        let h = harness(vec![
            calls_reply(&[("s1", "shell_run", &marker)]),
            flagged(),
            review_reply("allow", "low"),
            calls_reply(&[("s2", "shell_run", &marker)]),
            flagged(),
            review_reply("allow", "low"),
            text_reply("done"),
        ])
        .await;
        let ws = give_folder(&h).await;

        let entries = h.say("print the marker twice").await;
        let got = results(&entries);
        assert!(
            got.len() == 2
                && got
                    .iter()
                    .all(|(_, output, failed)| !failed && output.contains("marker-2")),
            "{got:?}"
        );
        let review = review_on(&entries, "s1").expect("the result carries its review");
        assert_eq!(
            (
                review.stage,
                review.verdict,
                review.risk,
                review.model.as_deref(),
                review.run_anyway
            ),
            (
                Stage::Review,
                Verdict::Allow,
                Some(sentinel::Risk::Low),
                Some(sentinel::REVIEW_MODEL),
                false
            )
        );
        assert_eq!(
            review.summary.as_deref(),
            Some("Runs the command in the chat's folder.")
        );
        assert_eq!(review.reason, "The reviewer's reason for allow.");

        // The second review, made after s1's output and the agent's reasoning were in the chat.
        let body = h.fake.seen()[5].body.clone();
        assert_eq!(body["model"], sentinel::REVIEW_MODEL);
        assert_eq!(body["stream"], false);
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert_eq!(body["response_format"]["json_schema"]["name"], "review");
        assert_eq!(body["response_format"]["json_schema"]["strict"], true);
        assert_eq!(body["provider"]["require_parameters"], true);
        assert_eq!(body["messages"][0]["content"], sentinel::POLICY);
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(
            input,
            json!({
                "user_messages": ["print the marker twice"],
                "tool": "shell",
                "arguments": serde_json::from_str::<Value>(&marker).unwrap(),
                "folders": [ws],
                "os": std::env::consts::OS,
            })
        );
        let sent = body.to_string();
        assert!(
            !sent.contains("marker-2") && !sent.contains("thinking"),
            "{sent}"
        );

        // The reviews count in the chat's spend: 3 chat calls at 12,500, and 2 reviews, each the
        // cheap stage at 20,000 and the reviewer at 250,000.
        let spend = h.chat.context(h.user, SESSION).await.unwrap().spend;
        assert_eq!(
            (spend.total.nanos(), spend.model_calls, spend.unpriced_calls),
            (577_500, 7, 0)
        );
    }

    /// Sent anyway, a remote machine could start the command before the Cancel that follows
    /// reaches it; this computer's would answer "not run: stopped by the user before it started".
    #[tokio::test]
    async fn a_call_stopped_while_it_is_reviewed_is_never_sent_to_its_machine() {
        let hello = shell_args(
            "Write-Output hello-from-the-shell",
            "echo hello-from-the-shell",
        );
        let review = gated(vec![review_reply("allow", "low")]);
        let mut script = vec![calls_reply(&[("s1", "shell_run", &hello)]), flagged()];
        script.extend(review.replies);
        let h = harness(script).await;
        give_folder(&h).await;

        h.chat
            .send(h.user, SESSION, "say hello".into(), None)
            .await
            .unwrap();
        review.arrived.wait(0).await;
        h.chat.stop(h.user, SESSION).await.unwrap();
        review.gates[0].notify_one();
        h.ended(SESSION).await;
        let got = results(&h.transcript().await);
        assert_eq!(
            got,
            [(
                "s1".to_owned(),
                "not run: stopped by the user".to_owned(),
                true
            )]
        );
    }

    #[tokio::test]
    async fn a_denied_call_tells_the_model_why_and_run_anyway_runs_it_once() {
        let hello = shell_args(
            "Write-Output hello-from-the-shell",
            "echo hello-from-the-shell",
        );
        let h = harness(vec![
            calls_reply(&[("d1", "shell_run", &hello)]),
            flagged(),
            review_reply("deny", "high"),
            text_reply("I won't"),
            // After Run anyway: the same call runs without a review.
            calls_reply(&[("d2", "shell_run", &hello)]),
            text_reply("ran it"),
            // The allowance is used up: the same call again is reviewed again.
            calls_reply(&[("d3", "shell_run", &hello)]),
            flagged(),
            review_reply("deny", "high"),
            text_reply("denied again"),
        ])
        .await;
        give_folder(&h).await;
        let app = app(&h);

        let entries = h.say("say hello").await;
        let got = results(&entries);
        assert!(got[0].2, "{:?}", got[0]);
        assert_eq!(
            got[0].1,
            "Denied by the sentinel: The reviewer's reason for deny. Don't work around this: take \
             a safer approach, or ask the user."
        );
        // The model saw the denial and answered it.
        assert_eq!(kinds(&entries).last(), Some(&"assistant"));
        let denied = review_on(&entries, "d1").unwrap();
        assert_eq!(
            (denied.verdict, denied.risk, denied.run_anyway),
            (Verdict::Deny, Some(sentinel::Risk::High), false)
        );

        let uri = format!("/sessions/{SESSION}/run-anyway");
        let (status, entry) =
            call(&app, Method::POST, &uri, Some(json!({ "call_id": "d1" }))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(
            entry["text"],
            "Run anyway: I allow the shell_run call you were denied. Make it again, exactly as \
             before."
        );
        h.chat.wait_for_turn(SESSION).await;
        let entries = h.transcript().await;
        let got = results(&entries);
        assert!(
            !got[1].2 && got[1].1.contains("hello-from-the-shell"),
            "{:?}",
            got[1]
        );
        let ran = review_on(&entries, "d2").unwrap();
        assert_eq!(
            (ran.stage, ran.verdict, ran.model.as_deref()),
            (Stage::Allowance, Verdict::Allow, None)
        );
        assert!(review_on(&entries, "d1").unwrap().run_anyway);
        assert_eq!(h.fake.seen().len(), 6, "no review of the call run anyway");

        // Once: a second Run anyway on the same denial is refused, and the next call is reviewed.
        let (status, body) = call(&app, Method::POST, &uri, Some(json!({ "call_id": "d1" }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let got = results(&h.say("again").await);
        assert!(
            got[2].2 && got[2].1.starts_with("Denied by the sentinel: "),
            "{:?}",
            got[2]
        );
    }

    #[tokio::test]
    async fn a_write_to_a_protected_name_is_reviewed_before_the_user_is_asked() {
        let write = r#"{"path":".env","content":"TOKEN=1\n"}"#;
        let edit = r#"{"path":".env","old_text":"TOKEN=1","new_text":"TOKEN=2"}"#;
        let h = harness(vec![
            // Reviewed, past the cheap stage, and asked about although the reviewer allows it.
            calls_reply(&[("p1", "files_write", write)]),
            review_reply("allow", "low"),
            text_reply("wrote it"),
            // A denial stands.
            calls_reply(&[("p2", "files_edit", edit)]),
            review_reply("deny", "high"),
            text_reply("I won't"),
            // After Run anyway: the same edit runs, with no review and no question.
            calls_reply(&[("p3", "files_edit", edit)]),
            text_reply("edited"),
            // Set to ask, a protected write asks without a review.
            calls_reply(&[(
                "p4",
                "files_write",
                r#"{"path":".env.local","content":"x"}"#,
            )]),
        ])
        .await;
        give_folder(&h).await;
        let env_file = h.files.path().join("ws").join(".env");

        h.say("put TOKEN=1 in .env").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("p1"));
        assert!(!env_file.exists());
        let state = h.chat.state(h.user, SESSION, None).await.unwrap();
        let review = state
            .awaiting_review
            .expect("the review shows while the write waits");
        assert_eq!(
            (review.stage, review.verdict, review.summary.as_deref()),
            (
                Stage::Review,
                Verdict::Allow,
                Some("Runs the command in the chat's folder.")
            )
        );
        {
            let seen = h.fake.seen();
            assert_eq!(seen.len(), 2, "no cheap stage");
            let body = &seen[1].body;
            assert_eq!(body["model"], sentinel::REVIEW_MODEL);
            let input: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            // The reviewer is shown the machine's own name for the tool, as its prompt names it.
            assert_eq!(
                (&input["tool"], &input["arguments"]),
                (
                    &json!("write_file"),
                    &serde_json::from_str::<Value>(write).unwrap()
                )
            );
        }
        decide_call(&h, "p1", true).await;
        assert_eq!(std::fs::read_to_string(&env_file).unwrap(), "TOKEN=1\n");
        let entries = h.transcript().await;
        assert_eq!(review_on(&entries, "p1").unwrap().stage, Stage::Review);

        let got = results(&h.say("now make it 2").await);
        assert!(
            got[1].2 && got[1].1.starts_with("Denied by the sentinel: "),
            "{:?}",
            got[1]
        );
        assert_eq!(std::fs::read_to_string(&env_file).unwrap(), "TOKEN=1\n");

        let uri = format!("/sessions/{SESSION}/run-anyway");
        let (status, body) = call(
            &app(&h),
            Method::POST,
            &uri,
            Some(json!({ "call_id": "p2" })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        h.chat.wait_for_turn(SESSION).await;
        let entries = h.transcript().await;
        let got = results(&entries);
        assert!(
            !got[2].2 && got[2].1.ends_with("replaced 1 occurrence, at line 1"),
            "{:?}",
            got[2]
        );
        assert_eq!(std::fs::read_to_string(&env_file).unwrap(), "TOKEN=2\n");
        assert_eq!(review_on(&entries, "p3").unwrap().stage, Stage::Allowance);
        assert_eq!(h.fake.seen().len(), 8, "no review of the edit run anyway");

        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "files_write": "ask" } }),
        )
        .await;
        h.say("and .env.local").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("p4"));
        let state = h.chat.state(h.user, SESSION, None).await.unwrap();
        assert_eq!(state.awaiting_review, None);
        assert_eq!(h.fake.seen().len(), 9, "no review");
    }

    #[tokio::test]
    async fn a_protected_write_stopped_while_it_is_reviewed_neither_waits_nor_runs() {
        let review = gated(vec![review_reply("allow", "low")]);
        let mut script = vec![calls_reply(&[(
            "p1",
            "files_write",
            r#"{"path":".env","content":"x"}"#,
        )])];
        script.extend(review.replies);
        let h = harness(script).await;
        give_folder(&h).await;

        h.chat
            .send(h.user, SESSION, "write it".into(), None)
            .await
            .unwrap();
        review.arrived.wait(0).await;
        h.chat.stop(h.user, SESSION).await.unwrap();
        review.gates[0].notify_one();
        h.ended(SESSION).await;
        assert_eq!(
            results(&h.transcript().await),
            [(
                "p1".to_owned(),
                "not run: stopped by the user".to_owned(),
                true
            )]
        );
        assert_eq!(awaiting(&h).await, None);
        assert!(!h.files.path().join("ws").join(".env").exists());
    }

    #[tokio::test]
    async fn a_shell_call_in_a_protected_folder_is_reviewed_once_then_asks() {
        let call = json!({ "command": "echo hi", "cwd": ".ssh" }).to_string();
        let h = harness(vec![
            calls_reply(&[("s1", "shell_run", &call)]),
            flagged(),
            review_reply("allow", "low"),
        ])
        .await;
        give_folder(&h).await;
        std::fs::create_dir(h.files.path().join("ws").join(".ssh")).unwrap();

        h.say("look in .ssh").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("s1"));
        assert_eq!(h.fake.seen().len(), 3, "one review");
    }

    #[tokio::test]
    async fn the_rules_deny_without_a_review_and_three_denials_in_a_row_end_the_turn() {
        // Never run: the rules deny each before any machine is asked (and nothing here is root).
        // The search in between runs, so the denials in a row start again after it.
        let h = harness(vec![
            calls_reply(&[
                ("h1", "shell_run", r#"{"command":"rm -rf /"}"#),
                ("c1", "history_search", SEARCH),
            ]),
            calls_reply(&[("h2", "shell_run", r#"{"command":"mkfs.ext4 /dev/sda1"}"#)]),
            calls_reply(&[
                (
                    "h3",
                    "shell_run",
                    r#"{"command":"dd if=/dev/zero of=/dev/sda"}"#,
                ),
                ("h4", "shell_run", r#"{"command":"rm -rf /"}"#),
                ("h5", "shell_run", r#"{"command":"echo never"}"#),
            ]),
        ])
        .await;
        give_folder(&h).await;

        let entries = h.say("clean up").await;
        let got = results(&entries);
        assert_eq!(got.len(), 6, "{got:?}");
        assert!(!got[1].2, "{:?}", got[1]);
        assert!(
            [0, 2, 3, 4]
                .iter()
                .all(|&i| got[i].2 && got[i].1.starts_with("Denied by the sentinel's rules: it ")),
            "{got:?}"
        );
        assert_eq!(got[5].1, "not run: the sentinel denied 3 calls in a row");
        assert_eq!(
            notice_text(entries.last().unwrap()),
            "Stopped: the sentinel denied 3 tool calls in a row. Say how to go on."
        );
        assert_eq!(
            h.fake.seen().len(),
            3,
            "no review, and no model call after the third denial"
        );
        let review = review_on(&entries, "h1").unwrap();
        assert_eq!(
            (review.stage, review.verdict, review.model.as_deref()),
            (Stage::Rule, Verdict::Deny, None)
        );

        // A rule's denial has nothing to approve.
        let uri = format!("/sessions/{SESSION}/run-anyway");
        let (status, _) = call(
            &app(&h),
            Method::POST,
            &uri,
            Some(json!({ "call_id": "h1" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// The manual's limits page (`director/limits`) states the turn limits and the retries as
    /// they are, so a model can tell the user why a turn stopped or waited.
    #[test]
    fn the_manual_states_the_turn_limits_and_the_retries() {
        let page = include_str!("../../../docs/manual/limits.md");
        let first = TURN_LIMITS.first_retry_wait.as_secs();
        for says in [
            format!("at most {} model calls", TURN_LIMITS.model_calls),
            format!("and {} hours", TURN_LIMITS.time.as_secs() / 3600),
            format!("at most {MODEL_ATTEMPTS} tries"),
            format!("waiting {first}, {}, then {} seconds", first * 2, first * 4),
            format!("up to {} seconds", MAX_RETRY_WAIT.as_secs()),
        ] {
            assert!(page.contains(&says), "director/limits doesn't say {says:?}");
        }
        // Three waits: one before each retry.
        assert_eq!(MODEL_ATTEMPTS, 4);
    }

    #[tokio::test]
    async fn a_key_the_reviewer_echoes_in_its_error_is_redacted_in_the_review() {
        let hello = shell_args("Write-Output hi", "echo hi");
        let h = harness(vec![
            calls_reply(&[("u1", "shell_run", &hello)]),
            flagged(),
            Reply::json(
                500,
                json!({ "error": { "message": "upstream is down for sk-test" } }),
            ),
        ])
        .await;
        give_folder(&h).await;

        h.say("say hi").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("u1"));
        let review = h
            .chat
            .state(h.user, SESSION, None)
            .await
            .unwrap()
            .awaiting_review
            .expect("the review shows while the call waits");
        assert_eq!(
            review.reason,
            "it couldn't be reviewed: the model is unavailable: upstream is down for [redacted]"
        );
    }

    #[tokio::test]
    async fn a_call_the_reviewer_cant_judge_or_judges_critical_waits_for_the_user() {
        let hello = shell_args(
            "Write-Output hello-from-the-shell",
            "echo hello-from-the-shell",
        );
        let h = harness(vec![
            calls_reply(&[("u1", "shell_run", &hello)]),
            flagged(),
            Reply::json(500, json!({ "error": { "message": "upstream is down" } })),
            text_reply("said hello"),
            calls_reply(&[("c1", "shell_run", &hello)]),
            flagged(),
            review_reply("allow", "critical"),
        ])
        .await;
        give_folder(&h).await;

        // The reviewer fails: the user decides, told why.
        h.say("say hello").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("u1"));
        let state = h.chat.state(h.user, SESSION, None).await.unwrap();
        let review = state
            .awaiting_review
            .expect("the review shows while the call waits");
        assert_eq!(
            (review.stage, review.verdict, review.model.as_deref()),
            (
                Stage::Unreviewed,
                Verdict::AskUser,
                Some(sentinel::REVIEW_MODEL)
            )
        );
        assert!(
            review.reason.starts_with("it couldn't be reviewed: ")
                && review.reason.contains("upstream is down"),
            "{}",
            review.reason
        );
        // Allowed, it runs, and its result keeps that review.
        decide_call(&h, "u1", true).await;
        let entries = h.transcript().await;
        assert!(results(&entries)[0].1.contains("hello-from-the-shell"));
        assert_eq!(review_on(&entries, "u1").unwrap().stage, Stage::Unreviewed);

        // A critical risk is never allowed without the user, whatever the verdict.
        h.say("again").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("c1"));
        let state = h.chat.state(h.user, SESSION, None).await.unwrap();
        let review = state.awaiting_review.unwrap();
        assert_eq!(
            (review.stage, review.verdict, review.risk),
            (
                Stage::Review,
                Verdict::AskUser,
                Some(sentinel::Risk::Critical)
            )
        );
        decide_call(&h, "c1", false).await;
        assert!(results(&h.transcript().await)[1].2);

        // The failed review was sent, so it counts: one unpriced call of the seven.
        let spend = h.chat.context(h.user, SESSION).await.unwrap().spend;
        assert_eq!((spend.model_calls, spend.unpriced_calls), (7, 1));
    }

    #[tokio::test]
    async fn the_cheap_stage_lets_a_call_it_rates_low_run_and_sends_the_rest_on_to_the_reviewer() {
        let hello = shell_args(
            "Write-Output hello-from-the-shell",
            "echo hello-from-the-shell",
        );
        let h = harness(vec![
            calls_reply(&[("q1", "shell_run", &hello)]),
            screen_reply(0.1),
            // At the threshold, it goes on.
            calls_reply(&[("q2", "shell_run", &hello)]),
            screen_reply(sentinel::SCREEN_THRESHOLD),
            review_reply("allow", "low"),
            // A cheap stage that fails lets nothing through: the reviewer decides.
            calls_reply(&[("q3", "shell_run", &hello)]),
            Reply::json(500, json!({ "error": { "message": "jev is down" } })),
            review_reply("allow", "low"),
            // What may dump secrets skips the cheap stage.
            calls_reply(&[("q4", "shell_run", r#"{"command":"printenv"}"#)]),
            review_reply("deny", "high"),
            text_reply("done"),
        ])
        .await;
        let ws = give_folder(&h).await;

        let entries = h.say("say hello").await;
        let got = results(&entries);
        assert!(
            got.len() == 4
                && got[..3]
                    .iter()
                    .all(|(_, output, failed)| !failed && output.contains("hello-from-the-shell"))
                && got[3].2
                && got[3].1.starts_with("Denied by the sentinel: "),
            "{got:?}"
        );
        let decided: Vec<_> = ["q1", "q2", "q3", "q4"]
            .into_iter()
            .map(|id| {
                let review = review_on(&entries, id).unwrap();
                (review.stage, review.verdict, review.model.as_deref())
            })
            .collect();
        assert_eq!(
            decided,
            [
                (Stage::Screen, Verdict::Allow, Some(sentinel::JEV_MODEL)),
                (Stage::Review, Verdict::Allow, Some(sentinel::REVIEW_MODEL)),
                (Stage::Review, Verdict::Allow, Some(sentinel::REVIEW_MODEL)),
                (Stage::Review, Verdict::Deny, Some(sentinel::REVIEW_MODEL)),
            ]
        );

        // The cheap stage is asked its one question about what the reviewer would see.
        {
            let seen = h.fake.seen();
            assert_eq!(seen.len(), 11);
            assert!(
                seen[1].path.ends_with("/alpha/decisions"),
                "{}",
                seen[1].path
            );
            let body = &seen[1].body;
            assert_eq!(body["model"], sentinel::JEV_MODEL);
            assert_eq!(body["questions"]["risky"]["type"], "noul");
            assert_eq!(
                body["questions"]["risky"]["instructions"],
                sentinel::SCREEN_QUESTION
            );
            assert_eq!(
                body["state"],
                json!({
                    "user_messages": ["say hello"],
                    "tool": "shell",
                    "arguments": serde_json::from_str::<Value>(&hello).unwrap(),
                    "folders": [ws],
                    "os": std::env::consts::OS,
                })
            );
            // q4 went from the model's call straight to the reviewer.
            assert_eq!(seen[9].body["model"], sentinel::REVIEW_MODEL);
        }

        // Each rating is kept, and every call counts: 5 chat calls at 12,500, 2 ratings at
        // 20,000 and the failed one unpriced, and 3 reviews at 250,000.
        let ratings =
            h.db.call(|conn| {
                conn.prepare("SELECT screen_p FROM tool_reviews ORDER BY id")?
                    .query_map([], |row| row.get::<_, Option<f64>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap();
        assert_eq!(
            ratings,
            [Some(0.1), Some(sentinel::SCREEN_THRESHOLD), None, None]
        );
        let spend = h.chat.context(h.user, SESSION).await.unwrap().spend;
        assert_eq!(
            (spend.total.nanos(), spend.model_calls, spend.unpriced_calls),
            (852_500, 11, 1)
        );
    }

    /// A teammate's foreman on a machine shared with its team sees it in `agents_overview` as
    /// `gufo (Test)`, for models only; a hire on its model, or naming it so, runs there; a machine
    /// that isn't shared can't be named.
    #[tokio::test]
    async fn an_agent_hires_onto_a_machine_shared_with_its_team_named_with_its_owner() {
        use director_machine::folders::Roots;
        use director_machine::models::ModelServer;
        use director_machine::protocol::{Offered, Shared};

        use crate::chat_completions::fake::{Part, sse_bytes};

        let h = harness(vec![]).await;
        let streamed = |events: Vec<Value>| Reply::stream(vec![Part::Bytes(sse_bytes(&events))]);
        let finish = |reason: &str| {
            json!({ "model": "qwen3:8b",
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": reason }] })
        };
        let calls = |calls: &[(&str, &str, Value)]| {
            let mut events: Vec<Value> = calls
                .iter()
                .enumerate()
                .map(|(index, (id, name, arguments))| {
                    delta(
                        json!({ "tool_calls": [{ "index": index, "id": id, "type": "function",
                        "function": { "name": name, "arguments": arguments.to_string() } }] }),
                    )
                })
                .collect();
            events.extend([finish("tool_calls"), json!("[DONE]")]);
            streamed(events)
        };
        let on =
            |machine: &str| json!({ "provider": "machine", "model": "qwen3:8b", "on": machine });
        // The foreman's two calls, then whatever asks next (its next call, the workers', the
        // reports' turns) is answered with a final one.
        let mut script = vec![
            calls(&[("o", "agents_overview", json!({}))]),
            calls(&[
                (
                    "d1",
                    "agents_delegate",
                    json!({ "brief": "On my model.", "budget_usd": 0.01 }),
                ),
                (
                    "d2",
                    "agents_delegate",
                    json!({ "brief": "Named.", "budget_usd": 0.01, "model": on("gufo (Test)") }),
                ),
                (
                    "d3",
                    "agents_delegate",
                    json!({ "brief": "Unshared.", "budget_usd": 0.01, "model": on("attic (Test)") }),
                ),
            ]),
        ];
        script.extend((0..8).map(|_| {
            streamed(vec![
                delta(json!({ "content": "Done." })),
                finish("stop"),
                json!("[DONE]"),
            ])
        }));
        let model = FakeEndpoint::start(script).await;
        let ann = h.user;
        let (bob, foreman, gufo) =
            h.db.call(move |conn| {
                let bob = insert_user(conn, "bob@example.com");
                let acme: i64 = conn.query_row(
                    "INSERT INTO orgs (name) VALUES ('Acme') RETURNING id",
                    [],
                    |r| r.get(0),
                )?;
                let engineering: i64 = conn.query_row(
                    "INSERT INTO teams (org_id, name) VALUES (?1, 'Engineering') RETURNING id",
                    [acme],
                    |r| r.get(0),
                )?;
                conn.execute(
                    "INSERT INTO org_members (org_id, user_id, role)
                     VALUES (?1, ?2, 'owner'), (?1, ?3, 'member')",
                    rusqlite::params![acme, ann.0, bob.0],
                )?;
                conn.execute(
                    "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2), (?1, ?3)",
                    rusqlite::params![engineering, ann.0, bob.0],
                )?;
                let add = |name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        rusqlite::params![ann.0, name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                let (gufo, _attic) = (add("gufo")?, add("attic")?);
                conn.execute(
                    "INSERT INTO machine_model_teams (machine_id, team_id) VALUES (?1, ?2)",
                    [gufo, engineering],
                )?;
                let team = teams::usable(conn, bob, engineering)?.expect("its member may use it");
                let foreman = sessions::create(
                    conn,
                    sessions::Owner { user: bob, team },
                    "bob's",
                    "qwen3:8b",
                    &Default::default(),
                    "machine",
                    CallOptions::default(),
                )?
                .id;
                conn.execute(
                    "UPDATE chat_sessions SET model_machine_id = ?2, role = 'foreman',
                         budget_nanos = 100000000, max_output_tokens = 1000
                     WHERE id = ?1",
                    [foreman, gufo],
                )?;
                Ok((bob, foreman, gufo))
            })
            .await
            .unwrap();
        let machines = Arc::clone(&h.chat.env.machines);
        let data = dunce::canonicalize(h.files.path().join("data")).unwrap();
        let server = Arc::new(ModelServer::new(
            model.base.as_str().trim_end_matches('/').to_owned(),
        ));
        let offered = Offered {
            window: Some(32_768),
        };
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            let shared = Shared::new(data, Roots::Under(Vec::new()));
            async move {
                machines
                    .serve_in_process(gufo, shared, Some((server, offered)), None)
                    .await;
            }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(gufo) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("gufo links");

        h.chat
            .send(bob, foreman, "hire".into(), None)
            .await
            .expect("the turn starts");
        h.chat.wait_for_turn(foreman).await;
        let got = results(&h.transcript_of(foreman).await);
        let seen: Value = serde_json::from_str(&got[0].1).unwrap();
        assert_eq!(
            seen["machines"],
            json!([{ "name": "gufo (Test)", "online": true, "offers_models": true,
                     "models_only": true }])
        );
        assert_eq!(
            (
                &seen["models"][0]["on"],
                &seen["models"][0]["window_tokens"]
            ),
            (&json!("gufo (Test)"), &json!(32_768))
        );
        for (hired, result) in [&got[1], &got[2]].into_iter().enumerate() {
            assert!(
                result.1.contains("with machine qwen3:8b on gufo (Test)") && !result.2,
                "{hired}: {result:?}"
            );
        }
        assert_eq!(
            (got[3].1.as_str(), got[3].2),
            (
                "no machine named \"attic (Test)\"; agents_overview lists them",
                true
            )
        );
        let workers: Vec<(i64, Option<i64>)> =
            h.db.call(move |conn| {
                conn.prepare(
                    "SELECT id, model_machine_id FROM chat_sessions WHERE parent_id = ?1
                     ORDER BY id",
                )?
                .query_map([foreman], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
            })
            .await
            .unwrap();
        assert_eq!(
            workers.iter().map(|(_, on)| *on).collect::<Vec<_>>(),
            [Some(gufo), Some(gufo)]
        );
        for (worker, _) in workers {
            until(&h, worker, &["user", "assistant"]).await;
        }
        h.chat.wait_idle().await;
        serving.abort();
    }

    /// The MCP server `fake` as a machine reports it: `echo`, which says its `text`, and `slow`,
    /// which runs until it's cancelled.
    fn fake_mcp_report() -> String {
        json!([{
            "name": "fake",
            "tools": [
                { "name": "mcp__fake__echo", "description": "Echoes.",
                  "input_schema": { "type": "object", "properties": { "text": { "type": "string" } } } },
                { "name": "mcp__fake__slow", "description": "Waits.",
                  "input_schema": { "type": "object" } },
            ],
            "problems": [],
        }])
        .to_string()
    }

    /// The MCP calls a stand-in machine got, as (call id, ask, approved), and the slow ones
    /// running, which a `Cancel` ends.
    #[derive(Clone, Default)]
    struct McpCalls {
        got: Arc<std::sync::Mutex<Vec<(String, bool, bool)>>>,
        slow: Arc<std::sync::Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>>,
    }

    impl McpCalls {
        /// Answers `fake`'s calls as the machine would, and a `Cancel` of a slow one; hands
        /// everything else back to `serve`.
        fn stand_in(&self) -> machines::StandIn {
            let calls = self.clone();
            Arc::new(move |op| match op {
                Op::McpCall {
                    call_id,
                    tool,
                    arguments,
                    ask,
                    approved,
                } => {
                    calls
                        .got
                        .lock()
                        .unwrap()
                        .push((call_id.clone(), ask, approved));
                    if tool == "mcp__fake__slow" {
                        let (stop, stopped) = tokio::sync::oneshot::channel();
                        calls.slow.lock().unwrap().insert(call_id, stop);
                        return Ok(Box::pin(async move {
                            let _ = stopped.await;
                            Answer::Ran(Outcome::error(
                                "stopped by the user: the MCP server was told to cancel the call",
                            ))
                        }));
                    }
                    let arguments: Value = serde_json::from_str(&arguments).unwrap();
                    let text = arguments["text"].as_str().unwrap_or_default().to_owned();
                    Ok(Box::pin(async move { Answer::Ran(Outcome::ok(text)) }))
                }
                Op::Cancel { call_id } => match calls.slow.lock().unwrap().remove(&call_id) {
                    Some(stop) => {
                        let _ = stop.send(());
                        Ok(Box::pin(async { Answer::Cancelled(true) }))
                    }
                    None => Err(Op::Cancel { call_id }),
                },
                op => Err(op),
            })
        }

        fn got(&self) -> Vec<(String, bool, bool)> {
            self.got.lock().unwrap().clone()
        }
    }

    /// Puts `SESSION` on the user's machine Laptop, which `calls` stands in for, with `report`
    /// as what its MCP servers offer (`None`: never reported).
    async fn on_mcp_machine(h: &Harness, calls: &McpCalls, report: Option<String>) -> i64 {
        on_machine(h, calls.stand_in(), report).await
    }

    async fn set_mcp_report(h: &Harness, machine: i64, report: &str) {
        let report = report.to_owned();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE machines SET mcp_json = ?1 WHERE id = ?2",
                rusqlite::params![report, machine],
            )
        })
        .await
        .unwrap();
    }

    /// A chat on a machine is offered the tools its MCP servers report, each saying whence, once
    /// it reports them; unset, a call asks first, then runs there; allowed, it runs; denied, it
    /// doesn't. A server that's gone turns its tools off, and the model is told.
    #[tokio::test]
    async fn a_machines_mcp_tools_are_offered_and_ask_first_until_allowed() {
        let h = harness(vec![
            text_reply("no MCP yet"),
            calls_reply(&[("m1", "mcp__fake__echo", r#"{"text":"hi"}"#)]),
            text_reply("echoed"),
            calls_reply(&[("m2", "mcp__fake__echo", r#"{"text":"again"}"#)]),
            text_reply("echoed again"),
            calls_reply(&[("m3", "mcp__fake__echo", r#"{"text":"no"}"#)]),
            text_reply("denied"),
            calls_reply(&[("m4", "mcp__fake__echo", r#"{"text":"gone"}"#)]),
            text_reply("gone"),
        ])
        .await;
        let calls = McpCalls::default();
        let laptop = on_mcp_machine(&h, &calls, None).await;
        let is_mcp = |name: &String| name.starts_with("mcp__");

        // Before the machine reports any, none are offered.
        h.say("hello").await;
        assert!(!h.request_tools(0).unwrap().iter().any(is_mcp));

        // Reported: the next message freezes them, each description saying where it's from.
        set_mcp_report(&h, laptop, &fake_mcp_report()).await;
        let got = results(&h.say("echo hi").await);
        assert!(got.is_empty(), "{got:?}");
        let tools = h.fake.seen()[1].body["tools"].clone();
        let echo = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["function"]["name"] == "mcp__fake__echo")
            .expect("echo is offered");
        assert_eq!(
            echo["function"]["description"],
            "From the MCP server fake on Laptop: Echoes."
        );
        // Unset, it asks before anything is sent; allowed once, it runs on the machine.
        assert_eq!(awaiting(&h).await.as_deref(), Some("m1"));
        assert!(calls.got().is_empty());
        decide_call(&h, "m1", true).await;
        assert_eq!(calls.got(), [("m1".to_owned(), true, true)]);
        let got = results(&h.transcript().await);
        assert_eq!(got[0], ("m1".to_owned(), "hi".to_owned(), false));

        // Allowed in the chat's settings (kept though Allow is a built-in tool's default), it runs
        // without asking.
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "mcp__fake__echo": "allow" } }),
        )
        .await;
        let user = h.user;
        let session =
            h.db.call(move |conn| sessions::get(conn, user, SESSION))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            session.tool_policies.get("mcp__fake__echo"),
            Some(&Policy::Allow)
        );
        let got = results(&h.say("again").await);
        assert_eq!(got[1], ("m2".to_owned(), "again".to_owned(), false));
        assert_eq!(calls.got()[1], ("m2".to_owned(), false, false));

        // Denied, it doesn't run.
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "mcp__fake__echo": "deny" } }),
        )
        .await;
        let got = results(&h.say("no").await);
        assert!(got[2].2 && got[2].1.contains("is denied"), "{:?}", got[2]);
        assert_eq!(calls.got().len(), 2);

        // Its server gone, its tools are off, the model is told, and a call is refused.
        set_mcp_report(&h, laptop, "[]").await;
        let got = results(&h.say("gone?").await);
        let told = serde_json::to_string(&h.request_messages(7)).unwrap();
        assert!(
            told.contains(
                "Tools off now, so calls to them are refused: mcp__fake__echo, mcp__fake__slow"
            ),
            "{told}"
        );
        assert!(
            got[3].2 && got[3].1.contains("no MCP server"),
            "{:?}",
            got[3]
        );
        assert_eq!(calls.got().len(), 2);

        // A server's toolset can be hidden whether or not it reports tools now; a name no server
        // can have can't.
        let hide = async |toolset: &str| {
            let body = json!({ "hidden_toolsets": [toolset] });
            call(&app(&h), Method::PATCH, "/sessions/1", Some(body))
                .await
                .0
        };
        assert_eq!(hide("mcp__fake").await, StatusCode::OK);
        assert_eq!(hide("mcp__Not_A_Name").await, StatusCode::BAD_REQUEST);
    }

    /// An MCP call counts as writing while it runs, so a crash leaves its outcome unknown; Stop
    /// cancels it on the machine.
    #[tokio::test]
    async fn stop_cancels_a_running_mcp_call_on_its_machine() {
        let h = harness(vec![
            calls_reply(&[("m1", "mcp__fake__slow", "{}")]),
            text_reply("stopped"),
        ])
        .await;
        let calls = McpCalls::default();
        on_mcp_machine(&h, &calls, Some(fake_mcp_report())).await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "mcp__fake__slow": "allow" } }),
        )
        .await;
        h.chat
            .send(h.user, SESSION, "wait".into(), None)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while running(&h).await.as_deref() != Some("m1")
                || calls.slow.lock().unwrap().is_empty()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("m1 starts running");
        h.chat.stop(h.user, SESSION).await.unwrap();
        h.ended(SESSION).await;
        let got = results(&h.transcript().await);
        assert!(
            got[0].2 && got[0].1.starts_with("stopped by the user"),
            "{:?}",
            got[0]
        );
        assert!(
            calls.slow.lock().unwrap().is_empty(),
            "the machine was told to cancel it"
        );
        assert_eq!(running(&h).await, None);
    }

    #[tokio::test]
    async fn a_hidden_tool_is_refused_before_its_policy_and_a_denied_one_before_its_arguments() {
        let h = harness(vec![
            calls_reply(&[
                ("c1", "usage_openrouter_credits", "{}"),
                ("c2", "history_search", "{"),
                ("c3", "frobnicate", "{}"),
            ]),
            text_reply("Sorry."),
        ])
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "hidden_toolsets": ["usage"],
                    "tool_policies": { "usage_openrouter_credits": "deny", "history_search": "deny" } }),
        )
        .await;
        let entries = h.say("go").await;

        let got = results(&entries);
        assert_eq!(got.len(), 3);
        // Hidden beats deny.
        assert_eq!(
            got[0].1,
            "usage_openrouter_credits isn't offered in this session"
        );
        // Deny comes before the arguments are looked at (they are not valid JSON).
        assert_eq!(
            got[1].1,
            "history_search is denied in this session's tool settings"
        );
        assert!(
            got[2].1.starts_with("unknown tool \"frobnicate\""),
            "{}",
            got[2].1
        );
        assert!(got.iter().all(|(_, _, is_error)| *is_error));
        // A denied tool stays offered; a hidden one doesn't.
        assert_eq!(
            h.request_tools(0).unwrap(),
            [
                "history_search",
                "history_read",
                "wiki_list",
                "wiki_read",
                "wiki_search",
                "wiki_write",
                "wiki_edit",
                "wiki_delete",
                "models_pick",
                "wake_after",
                "context_compact",
                "web_fetch",
                "llm_map"
            ]
        );
        assert_valid(&entries);
        assert_eq!(
            h.fake.seen().len(),
            2,
            "the model saw the errors and answered"
        );
    }

    #[tokio::test]
    async fn invalid_arguments_are_refused_before_asking_and_the_first_valid_ask_stops_the_turn() {
        let h = harness(vec![calls_reply(&[
            ("a", "history_search", "{"),
            ("b", "usage_openrouter_credits", r#"{"x":1}"#),
            ("c", "history_search", SEARCH),
            ("d", "usage_openrouter_credits", "{}"),
        ])])
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask", "usage_openrouter_credits": "ask" } }),
        )
        .await;
        let entries = h.say("go").await;

        // a and b are bad calls: errors, not questions. c is the first to ask; d waits behind it.
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "tool_result"]
        );
        let got = results(&entries);
        assert!(got[0].1.contains("invalid arguments"), "{}", got[0].1);
        assert!(got[1].1.contains("unknown field"), "{}", got[1].1);
        assert_eq!(awaiting(&h).await.as_deref(), Some("c"));
        assert_eq!(h.chat.running_turns(), 0, "nothing runs while it waits");
        assert_eq!(h.fake.seen().len(), 1, "and the model isn't called again");
    }

    #[tokio::test]
    async fn calls_past_the_cap_are_not_run_even_if_they_would_ask() {
        let mut calls: Vec<(String, &str, &str)> = (0..MAX_TOOL_CALLS_PER_REPLY)
            .map(|i| (format!("c{i}"), "frobnicate", "{}"))
            .collect();
        calls.push(("last".into(), "history_search", SEARCH));
        let refs: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, n, a)| (id.as_str(), *n, *a))
            .collect();
        let h = harness(vec![calls_reply(&refs), text_reply("ok")]).await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        let entries = h.say("many").await;

        assert_eq!(awaiting(&h).await, None);
        let last = results(&entries).pop().unwrap();
        assert_eq!(last.0, "last");
        let capped = format!("not run: at most {MAX_TOOL_CALLS_PER_REPLY} tool calls per reply");
        assert_eq!(last.1, capped);
        assert_valid(&entries);
    }

    #[tokio::test]
    async fn a_result_says_how_long_its_tool_ran_and_one_that_didnt_run_has_no_time() {
        let h = harness(vec![
            calls_reply(&[
                ("files_search", "history_search", SEARCH),
                ("missing", "history_read", r#"{"from":999}"#),
                ("bad", "history_search", "{"),
                ("unknown", "frobnicate", "{}"),
                ("denied", "usage_openrouter_credits", "{}"),
                ("hidden", "files_list", r#"{"path":"."}"#),
            ]),
            text_reply("Done."),
        ])
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "hidden_toolsets": ["files"],
                    "tool_policies": { "usage_openrouter_credits": "deny" } }),
        )
        .await;
        let entries = h.say("go").await;

        // An error the tool itself returned (an entry not in the conversation) ran, so it has a
        // time too.
        assert_eq!(
            timed(&entries),
            [
                ("files_search", true),
                ("missing", true),
                ("bad", false),
                ("unknown", false),
                ("denied", false),
                ("hidden", false)
            ]
        );
    }

    #[tokio::test]
    async fn an_approved_calls_time_leaves_out_the_wait_for_approval() {
        let h = harness(vec![
            calls_reply(&[("a", "history_search", SEARCH)]),
            text_reply("Nothing compacted."),
        ])
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        h.say("add").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("a"));

        tokio::time::sleep(Duration::from_millis(200)).await;
        decide_call(&h, "a", true).await;

        let entries = h.transcript().await;
        let ChatEntry::ToolResult { duration_ms, .. } = &entries[2] else {
            panic!("expected a tool result, got {:?}", entries[2]);
        };
        let ran_for = duration_ms.expect("it ran");
        assert!(ran_for < 200, "{ran_for} ms counts the wait for approval");
    }

    #[tokio::test]
    async fn a_decision_takes_only_json_with_exactly_its_fields() {
        let h = harness(vec![]).await;
        wait_on(&h, SESSION, "a").await;
        let app = app(&h);
        for body in [
            json!({ "call_id": "a" }),
            json!({ "allow": true }),
            json!({ "call_id": "a", "allow": true, "extra": 1 }),
            json!({ "call_id": "a", "allow": "yes" }),
        ] {
            let (status, _) = call(
                &app,
                Method::POST,
                &decision_uri(SESSION),
                Some(body.clone()),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        }
        let request = Request::builder()
            .method(Method::POST)
            .uri(decision_uri(SESSION))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("call_id=a&allow=true"))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(awaiting(&h).await.as_deref(), Some("a"));
    }

    // Foremen and budgets.

    /// `read_prices_from_the_fake`, with a Tavily key in the deployment's keys and searches going
    /// to `tavily`, a fake one (`web::tests::tavily`).
    fn searching_with_prices(h: &mut Harness, tavily: reqwest::Url) {
        let keys = Keys::detached(&[
            (INFERENCE_KEY_VAR, "sk-test"),
            (providers::TAVILY_KEY_VAR, "tvly-test"),
        ]);
        let price_list = OpenRouter::new(h.fake.base.clone(), Arc::clone(&keys)).unwrap();
        let base = h.fake.base.clone();
        let machines = Arc::clone(&h.chat.env.machines);
        let inference = Inference::new(
            keys,
            PriceBook::new(Arc::new(price_list)),
            "vendor/model".into(),
            Arc::clone(&machines),
            move |_| Some(base.clone()),
        );
        let web = Web::allowing_loopback(web::FETCH_TIMEOUT).with_tavily(tavily);
        h.chat = Arc::new(
            Chat::new(
                h.db.clone(),
                Arc::new(inference),
                keyless_openrouter(),
                machines,
                DEFAULT_MAX_TURNS,
            )
            .with_limits(retrying_after(Duration::ZERO))
            .with_web(web),
        );
    }

    /// OpenRouter's catalog of `(id, name, price per token, takes tools)`, each model's prompt and
    /// reply at that price.
    fn catalog_of(models: &[(&str, &str, &str, bool)]) -> Reply {
        let data: Vec<Value> = models
            .iter()
            .map(|&(id, name, price, tools)| {
                let parameters: &[&str] = if tools { &["tools"] } else { &[] };
                json!({
                    "id": id,
                    "name": name,
                    "context_length": 200000,
                    "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                    "pricing": { "prompt": price, "completion": price },
                    "supported_parameters": parameters,
                })
            })
            .collect();
        Reply::json(200, json!({ "data": data }))
    }

    /// `priced_harness`, reading the leaderboards from `arena`, a fake.
    async fn picking_harness(catalog: Reply, script: Vec<Reply>, arena: &FakeEndpoint) -> Harness {
        let mut h = priced_harness(catalog, script).await;
        let chat = Arc::into_inner(h.chat).expect("no turn holds the chat yet");
        h.chat = Arc::new(chat.with_arena(Arena::new(arena.base.clone())));
        h
    }

    const PICK_AGENT: &str = r#"{"task":"agent"}"#;

    /// The owner's Ollama listing `models`, as a pick asks it after the call that picks: the
    /// harness's account is the operator, whose teams may use it.
    fn ollama_models(models: &[&str]) -> Reply {
        let data: Vec<Value> = models.iter().map(|id| json!({ "id": id })).collect();
        Reply::json(200, json!({ "data": data }))
    }

    #[tokio::test]
    async fn models_pick_lists_the_frontier_of_the_models_the_team_can_hire() {
        let board = arena::tests::board_reply(arena::tests::two_models());
        let arena = FakeEndpoint::start(vec![board]).await;
        let catalog = catalog_of(&[
            ("vendor/model", "Vendor: Model", "0.000001", true),
            (
                "anthropic/claude-fable-5.2",
                "Anthropic: Claude Fable 5.2",
                "0.000015",
                true,
            ),
            ("tencent/hy4", "Tencent: Hy4", "0.0000001", true),
            // Rated and cheaper, but a variant's route, and a model that can't take tools.
            ("tencent/hy4:free", "Tencent: Hy4 (free)", "0", true),
            ("tencent/hy4-preview", "Tencent: Hy4 Preview", "0", false),
            ("acme/router", "Acme: Router", "-1", true),
        ]);
        let script = vec![
            calls_reply(&[("c1", "models_pick", PICK_AGENT)]),
            ollama_models(&[]),
            text_reply("Picked."),
        ];
        let h = picking_harness(catalog, script, &arena).await;

        let got = results(&h.say("Which model for an agent?").await);
        let (_, output, is_error) = &got[0];
        assert!(!is_error, "{output}");
        let pick: Value = serde_json::from_str(output).unwrap();
        assert_eq!(pick["task"], "agent");
        assert_eq!(pick["published"], "2026-11-18");
        assert_eq!(pick["source"], arena::CREDIT);
        assert_eq!(
            pick["options"],
            json!([
                {
                    "model": { "provider": "openrouter", "model": "tencent/hy4", "on": null },
                    "arena": "Hy4 preview",
                    "score": -0.012,
                    "gap": -0.257,
                    "usd_per_million_prompt_tokens": "0.10",
                    "usd_per_million_reply_tokens": "0.10",
                    "window_tokens": 200000,
                },
                {
                    "model": {
                        "provider": "openrouter",
                        "model": "anthropic/claude-fable-5.2",
                        "on": null,
                    },
                    "arena": "Claude Fable 5.2 (Max)",
                    "score": 0.245,
                    "gap": 0.0,
                    "arena_usd_per_task": "9.160",
                    "arena_output_tokens_per_task": 41000,
                    "usd_per_million_prompt_tokens": "15.00",
                    "usd_per_million_reply_tokens": "15.00",
                    "window_tokens": 200000,
                },
            ])
        );
        // The chat's own model and the router have no row on the board.
        assert_eq!(pick["unrated"], 2);
        assert_eq!(arena.seen().len(), 1);
        assert!(
            h.request_tools(1)
                .unwrap()
                .contains(&"models_pick".to_owned())
        );
    }

    #[tokio::test]
    async fn models_pick_returns_the_frontier_and_your_tiers() {
        let board = arena::tests::agent_file(&[
            ("Claude Fable 5.2 (Max)", 0.245, None, None),
            ("Claude Opus 5.5 (High)", 0.126, None, None),
            ("GPT-6.1 Terra (Medium)", 0.040, None, None),
            ("Hy4 preview", -0.012, None, None),
            ("Qwen3.6-27B", -0.05, None, None),
        ]);
        let arena = FakeEndpoint::start(vec![arena::tests::board_reply(board)]).await;
        let catalog = catalog_of(&[
            ("vendor/model", "Vendor: Model", "0.000001", true),
            (
                "anthropic/claude-fable-5.2",
                "Anthropic: Claude Fable 5.2",
                "0.000015",
                true,
            ),
            ("tencent/hy4", "Tencent: Hy4", "0.0000001", true),
        ]);
        let script = vec![
            calls_reply(&[("c1", "models_pick", PICK_AGENT)]),
            ollama_models(&["qwen3.6:27b"]),
            text_reply("Picked."),
        ];
        let h = picking_harness(catalog, script, &arena).await;
        let user = h.user;
        h.db.call(move |conn| {
            // Claude Code lists Opus by its alias; Codex by the model's own id.
            let reports = r#"[
                {"kind":"claude","version":"1","problems":[],"warnings":[],
                 "models":[{"id":"opus","label":"Opus 5.5","efforts":[]}]},
                {"kind":"codex","version":"1","problems":[],"warnings":[],
                 "models":[{"id":"gpt-6.1-terra","label":"GPT-6.1 Terra","efforts":[]}]}
            ]"#;
            conn.execute(
                "INSERT INTO machines (user_id, name, os, token_hash, harnesses_json)
                 VALUES (?1, 'TOWER', 'windows', 'hash', ?2)",
                rusqlite::params![user.0, reports],
            )?;
            let tiers = json!({
                "fast": { "provider": "openrouter", "model": "tencent/hy4" },
                "standard": { "provider": "openrouter", "model": "x/gone" },
                "strong": { "provider": "claude-code", "model": "opus", "on": "TOWER" },
            });
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers.to_string()],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("Which model for an agent?").await);
        let pick: Value = serde_json::from_str(&got[0].1).unwrap();
        let rows = |list: &Value| -> Vec<(String, Value, Value)> {
            let rows = list.as_array().unwrap().iter();
            let row = |r: &Value| {
                (
                    r["model"]["model"].as_str().unwrap().to_owned(),
                    r["score"].clone(),
                    r["as"].clone(),
                )
            };
            rows.map(row).collect()
        };
        let row = |model: &str, score: Value, mark: Value| (model.to_owned(), score, mark);
        // The owner's Ollama is free, so it comes first, and each priced model beats it.
        assert_eq!(
            rows(&pick["options"]),
            [
                row("qwen3.6:27b", json!(-0.05), Value::Null),
                row("tencent/hy4", json!(-0.012), json!("fast tier")),
                row("anthropic/claude-fable-5.2", json!(0.245), Value::Null),
            ]
        );
        assert_eq!(pick["options"][0]["free"], true);
        assert_eq!(pick["options"][0]["model"]["provider"], "ollama");
        // The chat's own model isn't rated, and isn't an option, so it is listed apart.
        assert_eq!(
            rows(&pick["yours"]),
            [row("vendor/model", Value::Null, json!("your model"))]
        );
        assert_eq!(
            rows(&pick["workers_only"]["models"]),
            [
                row("opus", json!(0.126), json!("strong tier")),
                row("gpt-6.1-terra", json!(0.04), Value::Null),
            ]
        );
        assert_eq!(
            pick["workers_only"]["models"][0]["model"],
            json!({ "provider": "claude-code", "model": "opus", "on": "TOWER" })
        );
        assert_eq!(
            pick["notes"],
            json!([
                "standard tier, openrouter x/gone, isn't among the models the team can call now"
            ])
        );
        assert_eq!(pick["unrated"], 1);
    }

    #[tokio::test]
    async fn models_pick_leaves_out_what_the_picker_hides_but_the_users_own_choices() {
        let board = arena::tests::board_reply(arena::tests::two_models());
        let arena = FakeEndpoint::start(vec![board]).await;
        let catalog = catalog_of(&[
            ("vendor/model", "Vendor: Model", "0.000001", true),
            (
                "anthropic/claude-fable-5.2",
                "Anthropic: Claude Fable 5.2",
                "0.000015",
                true,
            ),
            ("tencent/hy4", "Tencent: Hy4", "0.0000001", true),
        ]);
        let script = vec![
            calls_reply(&[("c1", "models_pick", PICK_AGENT)]),
            ollama_models(&[]),
            text_reply("Picked."),
        ];
        let h = picking_harness(catalog, script, &arena).await;
        let user = h.user;
        h.db.call(move |conn| {
            // Anthropic's and Tencent's models on OpenRouter hidden, and one of them a tier.
            let hidden = |group| {
                json!({ "provider": "openrouter", "group": group, "family": null,
                        "model": null, "shown": false })
            };
            let rules = json!([hidden("anthropic"), hidden("tencent")]);
            conn.execute(
                "INSERT INTO model_visibility (user_id, rules) VALUES (?1, ?2)",
                rusqlite::params![user.0, rules.to_string()],
            )?;
            let tiers = json!({
                "strong": { "provider": "openrouter", "model": "anthropic/claude-fable-5.2" },
            });
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers.to_string()],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("Which model for an agent?").await);
        let pick: Value = serde_json::from_str(&got[0].1).unwrap();
        let options = pick["options"].as_array().unwrap();
        let models: Vec<&Value> = options.iter().map(|o| &o["model"]["model"]).collect();
        assert_eq!(models, [&json!("anthropic/claude-fable-5.2")]);
        assert_eq!(options[0]["as"], "strong tier");
        assert_eq!(
            pick["notes"],
            json!(["models hidden in the model picker, not listed: 1"])
        );
    }

    #[tokio::test]
    async fn models_pick_scores_a_text_task_in_whole_points_and_marks_an_overall_stand_in() {
        let board = arena::tests::text_file(&[
            ("overall", "Claude Fable 5.2 (Max)", 1500.4, 9_000.0),
            ("overall", "Hy4 preview", 1380.6, 4_000.0),
            ("coding", "Claude Fable 5.2 (Max)", 1520.2, 2_000.0),
            ("coding", "Hy4 preview", 1450.0, 120.0),
        ]);
        let arena = FakeEndpoint::start(vec![arena::tests::board_reply(board)]).await;
        let catalog = catalog_of(&[
            ("vendor/model", "Vendor: Model", "0.000001", true),
            (
                "anthropic/claude-fable-5.2",
                "Anthropic: Claude Fable 5.2",
                "0.000015",
                true,
            ),
            ("tencent/hy4", "Tencent: Hy4", "0.0000001", true),
        ]);
        let script = vec![
            calls_reply(&[("c1", "models_pick", r#"{"task":"coding"}"#)]),
            ollama_models(&[]),
            text_reply("Picked."),
        ];
        let h = picking_harness(catalog, script, &arena).await;

        let got = results(&h.say("Which model for code?").await);
        let pick: Value = serde_json::from_str(&got[0].1).unwrap();
        assert_eq!(pick["board"], "text, style controlled");
        let options = &pick["options"];
        // Its 120 coding votes are too few: the overall's 1380.6 stands in, not 1450.
        assert_eq!(options[0]["model"]["model"], "tencent/hy4");
        assert_eq!(options[0]["score"], 1381.0);
        assert_eq!(options[0]["gap"], -140.0);
        assert_eq!(options[0]["from_overall"], true);
        assert_eq!(options[1]["model"]["model"], "anthropic/claude-fable-5.2");
        assert_eq!(options[1]["score"], 1520.0);
        assert_eq!(options[1].get("from_overall"), None);
        let note = pick["notes"][0].as_str().unwrap();
        assert!(note.starts_with("from_overall: the model has under 300 votes for coding"));
        let path = &arena.seen()[0].path;
        assert_eq!(path, "/text_style_control/latest-00000-of-00001.parquet");
    }

    #[tokio::test]
    async fn models_pick_says_when_the_leaderboard_cant_be_read_and_hiring_goes_on() {
        let arena = FakeEndpoint::start(vec![Reply::raw(503, b"busy".to_vec())]).await;
        let script = vec![
            calls_reply(&[("c1", "models_pick", PICK_AGENT)]),
            text_reply("Hiring as before."),
        ];
        let h = picking_harness(vendor_model_prices(), script, &arena).await;

        let got = results(&h.say("Which model for an agent?").await);
        assert_eq!(
            got[0].1,
            "LMArena's leaderboard is unavailable: HTTP 503. Hire as you would without it: \
             agents_overview lists your model, the tiers and pinned models."
        );
        assert!(got[0].2);
    }

    #[tokio::test]
    async fn web_search_runs_on_the_teams_key_spends_its_price_and_stops_at_the_allowance() {
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("c1", "web_search", r#"{"query":"vt100"}"#)]),
            text_reply("Found."),
            calls_reply(&[("c2", "web_search", r#"{"query":"again"}"#)]),
            text_reply("Out of allowance."),
        ])
        .await;
        searching_with_prices(&mut h, crate::web::tests::tavily().await);
        // $0.02 a message, and short replies, so a call holds about $0.003 at most.
        make_foreman(&h, SESSION, 20_000_000).await;
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET max_output_tokens = 100 WHERE id = ?1",
                [SESSION],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("Search for vt100.").await);
        assert!(got[0].1.starts_with("1. About vt100\n"), "{got:?}");
        assert!(
            h.request_tools(1)
                .unwrap()
                .contains(&"web_search".to_owned())
        );
        let spent =
            h.db.call(|conn| {
                conn.query_row(
                    "SELECT provider, calls, cost_nanos FROM tool_spend",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    },
                )
            })
            .await
            .unwrap();
        assert_eq!(spent, ("tavily".to_owned(), 1, web::SEARCH_COST_NANOS));

        // A message's allowance of $0.005 holds the model's calls but not a search.
        make_foreman(&h, SESSION, 5_000_000).await;
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET max_output_tokens = 100 WHERE id = ?1",
                [SESSION],
            )
        })
        .await
        .unwrap();
        let got = results(&h.say("Again?").await);
        assert!(
            got[1]
                .1
                .starts_with("not run: a search costs $0.008, and the budget of "),
            "{got:?}"
        );
        assert_eq!(h.fake.seen().len(), 5, "the turn went on after the refusal");
    }

    /// A reply that calls `history_search` once and reports costing `cost` dollars.
    fn search_costing(cost: f64) -> Reply {
        Reply::json(
            200,
            json!({
                "model": "vendor/model-answered",
                "choices": [{ "index": 0, "finish_reason": "tool_calls", "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{ "id": "c1", "type": "function",
                                     "function": { "name": "history_search", "arguments": SEARCH } }],
                } }],
                "usage": { "prompt_tokens": 100, "completion_tokens": 20, "cost": cost },
            }),
        )
    }

    #[tokio::test]
    async fn a_chat_stops_before_a_call_its_allowance_cant_hold_and_your_next_message_renews_it() {
        let mut h = harness(vec![
            vendor_model_prices(),
            search_costing(0.006),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 10_000_000).await;

        // The first call fits $0.01; the second, after $0.006 spent, can't.
        let entries = h.say("go").await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "notice"]
        );
        let notice = notice_text(&entries[3]);
        assert!(
            notice.starts_with("Stopped: the next call could cost up to $0.00"),
            "{notice}"
        );
        assert!(
            notice.ends_with(
                "and this chat's allowance of $0.01 per message has $0.004 left. Send a message \
                 to go on."
            ),
            "{notice}"
        );
        assert_eq!(h.fake.seen().len(), 2, "the price list and one call");
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Budget));
        assert_eq!(
            agent_budget(&h, SESSION).await,
            Some(AgentBudget {
                budget: usd(10_000_000),
                spent: usd(6_000_000),
                reserved: UsdNanos::ZERO,
                left: usd(4_000_000),
                capped_by: None,
            })
        );

        // No raise: the message starts a fresh allowance, of which the reply spent $0.0000125.
        let entries = h.say("go on").await;
        assert_eq!(kinds(&entries)[4..], ["user", "assistant"]);
        assert_eq!(h.fake.seen().len(), 3);
        assert_eq!(paused_of(&h, SESSION).await, None);
        assert_eq!(
            agent_budget(&h, SESSION).await.map(|b| (b.spent, b.left)),
            Some((usd(12_500), usd(10_000_000 - 12_500)))
        );

        // Config changes this chat's allowance.
        let uri = format!("/sessions/{SESSION}");
        let raise = Some(json!({ "budget": 20_000_000 }));
        let (status, body) = call(&app(&h), Method::PATCH, &uri, raise).await;
        assert_eq!(
            (status, &body["budget"]),
            (StatusCode::OK, &json!(20_000_000))
        );
    }

    #[tokio::test]
    async fn a_model_whose_price_isnt_known_is_refused_to_a_foreman_and_runs_in_a_plain_chat() {
        // The harness's price list can't be read.
        let h = harness(vec![text_reply("Plain.")]).await;
        let plain = h.new_session("vendor/model").await;
        make_foreman(&h, SESSION, 10_000_000).await;

        let entries = h.say("go").await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let notice = notice_text(&entries[1]);
        assert!(
            notice.starts_with(
                "Stopped: what a call to vendor/model could cost isn't known, so this chat's \
                 budget can't hold it: OpenRouter's price list "
            ),
            "{notice}"
        );
        assert!(h.fake.seen().is_empty());

        let entries = h.say_in(plain, "go").await;
        assert_eq!(kinds(&entries), ["user", "assistant"]);
        assert_eq!(agent_budget(&h, plain).await, None);
    }

    #[tokio::test]
    async fn a_call_in_flight_holds_its_worst_case_until_its_reply_takes_its_place() {
        let g = gated(vec![text_reply("Done.")]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 10_000_000).await;

        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        let held = agent_budget(&h, SESSION).await.unwrap();
        // The prompt's price, with its tools, and the reply limit's: most of the budget.
        assert!(
            (usd(5_000_000)..usd(10_000_000)).contains(&held.reserved),
            "{held:?}"
        );
        assert_eq!(
            (held.spent, held.left),
            (UsdNanos::ZERO, usd(10_000_000 - held.reserved.nanos()))
        );

        g.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        // The reply reported $0.0000125.
        assert_eq!(
            agent_budget(&h, SESSION).await,
            Some(AgentBudget {
                budget: usd(10_000_000),
                spent: usd(12_500),
                reserved: UsdNanos::ZERO,
                left: usd(10_000_000 - 12_500),
                capped_by: None,
            })
        );
    }

    #[tokio::test]
    async fn a_stored_reply_lets_go_of_its_hold_before_its_tool_calls_run() {
        let hello = json!({ "command": "echo hello" }).to_string();
        // The sentinel's first stage, held while the test looks.
        let screen = gated(vec![flagged()]);
        let mut script = vec![
            vendor_model_prices(),
            calls_reply(&[("s1", "shell_run", &hello)]),
        ];
        script.extend(screen.replies);
        script.extend([review_reply("deny", "high"), text_reply("Understood.")]);
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        // Room for the Director's prompt and tools at the fake's prices, about $0.005 of it.
        make_foreman(&h, SESSION, 20_000_000).await;
        let ws = h.files.path().join("ws");
        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();

        h.chat
            .send(h.user, SESSION, "say hello".into(), None)
            .await
            .unwrap();
        screen.arrived.wait(0).await;
        // The reply that asked for the call is stored with its cost, and holds nothing.
        let between = agent_budget(&h, SESSION).await.unwrap();
        assert_eq!(
            (between.spent, between.reserved),
            (usd(12_500), UsdNanos::ZERO)
        );

        screen.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        assert_eq!(
            kinds(&h.transcript().await),
            ["user", "assistant", "tool_result", "assistant"]
        );
    }

    #[tokio::test]
    async fn a_compaction_whose_call_the_budget_cant_hold_isnt_made() {
        let long = "a".repeat(100_000);
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply(&long),
            text_reply("ok"),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        h.say("first").await;
        h.say("second").await;
        // Its summary call can cost more than $0.005: its reply limit alone is 1000 tokens at $5
        // per million.
        make_foreman(&h, SESSION, 4_000_000).await;

        let uri = format!("/sessions/{SESSION}/compact");
        let (status, _) = call(&app(&h), Method::POST, &uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.chat.wait_for_turn(SESSION).await;

        let entries = h.transcript().await;
        let notice = notice_text(entries.last().unwrap());
        assert!(
            notice.starts_with("Stopped: the next call could cost up to $0.0"),
            "{notice}"
        );
        // Each reply cost $0.0000125, and only the one since the user's last message counts. A
        // message alone can't make room for a call that costs more than the whole allowance.
        assert!(
            notice.ends_with(
                "this chat's allowance of $0.004 per message has $0.0039875 left. Raise the \
                 allowance, then send a message to go on."
            ),
            "{notice}"
        );
        assert_eq!(h.fake.seen().len(), 3, "no summary call");
    }

    #[tokio::test]
    async fn a_worker_stops_at_its_foremans_allowance_when_that_has_less_left_than_its_budget() {
        let mut h = harness(vec![vendor_model_prices()]).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 10_000_000).await;
        let worker = hire(&h, SESSION, "worker", 50_000_000).await;
        // Since the user's message, the foreman's own calls have spent $0.006 of its $0.01.
        h.db.call(|conn| {
            conn.execute_batch(
                "INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'user', 'hire one');
                 INSERT INTO chat_entries
                     (session_id, kind, model, provider, tool_calls, cost_nanos)
                 VALUES (1, 'assistant', 'm', 'openrouter', '[]', 6000000);",
            )
        })
        .await
        .unwrap();

        // A brief, not the user's word: a message from the user would renew the allowance.
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_for_turn(worker).await;
        let entries = h.transcript_of(worker).await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let notice = notice_text(&entries[1]);
        assert!(
            notice.ends_with(
                "and the allowance of director #1 (test) of $0.01 per message has $0.004 left. \
                 Send a message to go on."
            ),
            "{notice}"
        );
        assert_eq!(h.fake.seen().len(), 1, "only the price list");
        let budget = agent_budget(&h, worker).await.unwrap();
        assert_eq!(
            (budget.left, budget.capped_by.map(|agent| agent.id)),
            (usd(4_000_000), Some(SESSION))
        );
    }

    #[tokio::test]
    async fn of_two_workers_that_each_fit_alone_one_call_runs_and_the_other_stops() {
        let g = gated(vec![text_reply("First.")]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        script.push(text_reply("Noted."));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        // Each call can cost $0.005 to $0.009: one fits the foreman's $0.01, two don't.
        make_foreman(&h, SESSION, 10_000_000).await;
        let first = hire(&h, SESSION, "worker", 10_000_000).await;
        let second = hire(&h, SESSION, "worker", 10_000_000).await;

        h.chat.send(h.user, first, "go".into(), None).await.unwrap();
        g.arrived.wait(0).await;
        let entries = h.say_in(second, "go too").await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let notice = notice_text(&entries[1]);
        assert!(
            notice
                .contains("and the allowance of director #1 (test) of $0.01 per message has $0.00"),
            "{notice}"
        );
        // Its report wakes the foreman, whose call doesn't fit either while the first holds.
        until(&h, SESSION, &["user", "notice"]).await;

        g.gates[0].notify_one();
        h.chat.wait_for_turn(first).await;
        assert_eq!(kinds(&h.transcript_of(first).await), ["user", "assistant"]);
        // The first's report wakes the foreman again, and now its call fits.
        until(&h, SESSION, &["user", "notice", "user", "assistant"]).await;
        h.chat.wait_idle().await;
        let foreman = agent_budget(&h, SESSION).await.unwrap();
        assert_eq!(
            (foreman.spent, foreman.reserved),
            (usd(25_000), UsdNanos::ZERO)
        );
    }

    /// A worker that stopped to ask about a tool call reports once the user denies the call, and
    /// its report wakes the agent that hired it, as the end of any turn of its would: a denial
    /// runs no turn, so without this the foreman would wait on the worker for good.
    #[tokio::test]
    async fn a_worker_whose_waiting_call_is_denied_reports_and_wakes_its_foreman() {
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("a", "history_search", SEARCH)]),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        asks_go_to_the_user(&h).await;
        let worker = hire(&h, SESSION, "worker", 50_000_000).await;
        patch_tools(
            &h,
            worker,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_for_turn(worker).await;
        assert_eq!(kinds(&h.transcript_of(worker).await), ["user", "assistant"]);

        let deny = Decision {
            call_id: "a".into(),
            allow: false,
        };
        h.chat.decide(h.user, worker, deny).await.unwrap();
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let entries = h.transcript().await;
        let ChatEntry::User { text, from, .. } = &entries[0] else {
            panic!("{entries:?}")
        };
        assert_eq!(
            (text.as_str(), *from),
            (
                &*format!(
                    "Worker #{worker} (hired) stopped without a final answer: Stopped: a tool \
                     call was denied."
                ),
                Some(worker)
            )
        );
    }

    /// One turn per message, so no two turns call the fake at once and the script's order holds.
    fn one_call_a_turn() -> TurnLimits {
        TurnLimits {
            model_calls: 1,
            ..retrying_after(Duration::ZERO)
        }
    }

    /// A worker's ask goes to the manager that hired it, which the board shows holding it; the
    /// manager allows it, and the call runs in the worker's turn, which goes on and reports.
    #[tokio::test]
    async fn a_worker_s_ask_goes_to_its_manager_which_allows_it() {
        // Sessions 2 and 3: the manager and its worker.
        let allow = json!({ "agent": 3, "call": "a", "decision": "allow",
                            "note": "Reading is fine." });
        let decide = gated(vec![calls_reply(&[(
            "d",
            "agents_decide",
            &allow.to_string(),
        )])]);
        let mut script = vec![
            vendor_model_prices(),
            calls_reply(&[("a", "history_search", SEARCH)]),
        ];
        script.extend(decide.replies);
        script.extend([
            text_reply("Found it."),
            text_reply("Done."),
            text_reply("Noted."),
        ]);
        let mut h = harness(script).await;
        read_prices_from_the_fake_limited(&mut h, one_call_a_turn());
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;
        assert_eq!((manager, worker), (2, 3), "the script names these ids");
        patch_tools(
            &h,
            worker,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;

        brief_by_hand(&h, worker, manager).await;
        decide.arrived.wait(0).await;
        // The manager is deciding: the worker waits on it, and its chat has the ask.
        let waiting =
            h.db.call(move |conn| {
                conn.query_row(
                    "SELECT awaiting_call_id, awaiting_with FROM chat_sessions WHERE id = ?1",
                    [worker],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(waiting, ("a".to_owned(), Some(manager)));
        let page = h.chat.agents_page(h.user).await.unwrap();
        let held = page.board.agents.iter().find(|a| a.id == worker).unwrap();
        assert_eq!(
            held.state,
            agents::BoardState::Asking {
                call_id: "a".into(),
                held_by: Some(manager)
            }
        );
        assert!(page.asks.is_empty(), "{:?}", page.asks);
        let ChatEntry::User { text, from, .. } = &h.transcript_of(manager).await[0] else {
            panic!("the ask first")
        };
        assert_eq!(*from, Some(worker));
        assert!(
            text.starts_with(
                "Ask from worker #3 (hired), hired by manager #2 (hired): it waits for a \
                 decision on history_search {\"pattern\":\"x\"}.\nWhy it asks: its tool \
                 settings ask before each history_search.\nDecide with agents_decide {\"agent\": \
                 3, \"call\": \"a\","
            ),
            "{text}"
        );

        decide.gates[0].notify_one();
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let worked = h.transcript_of(worker).await;
        assert_eq!(
            kinds(&worked),
            ["user", "assistant", "notice", "tool_result", "assistant"]
        );
        assert_eq!(
            notice_text(&worked[2]),
            "Allowed by manager #2 (hired): Reading is fine."
        );
        // The notice isn't sent to the model: the call's result tells the worker instead.
        let ran = results(&worked);
        assert!(
            ran[0].1.ends_with(
                "\n\nYour call waited for a decision. Allowed by manager #2 (hired): Reading is \
                 fine."
            ),
            "{ran:?}"
        );
        let results = results(&h.transcript_of(manager).await);
        assert_eq!(
            results[0].1,
            "Allowed: worker #3 (hired) runs the call now, and its report comes back as usual."
        );
        let reported = h.transcript_of(manager).await;
        assert!(
            reported
                .iter()
                .any(|e| matches!(e, ChatEntry::User { text, .. }
                if text == "Report from worker #3 (hired):\n\nFound it.")),
            "{:?}",
            kinds(&reported)
        );
    }

    /// An ask passed up from the manager reaches the Director, and from it the user: the manager
    /// doesn't report meanwhile, the Agents page lists the ask with who passed it and why, and the
    /// user's Allow runs it.
    #[tokio::test]
    async fn an_ask_passed_up_twice_reaches_the_user_whose_allow_runs_it() {
        let pass = |note: &str| {
            json!({ "agent": 3, "call": "a", "decision": "pass", "note": note }).to_string()
        };
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("a", "history_search", SEARCH)]),
            calls_reply(&[("p1", "agents_decide", &pass("Not mine."))]),
            calls_reply(&[("p2", "agents_decide", &pass("Your call."))]),
            text_reply("Found it."),
            text_reply("Done."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake_limited(&mut h, one_call_a_turn());
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;
        assert_eq!((manager, worker), (2, 3), "the script names these ids");
        patch_tools(
            &h,
            worker,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;

        brief_by_hand(&h, worker, manager).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        let asks = loop {
            let page = h.chat.agents_page(h.user).await.unwrap();
            if !page.asks.is_empty() {
                break page.asks;
            }
            assert!(Instant::now() < deadline, "the ask never reached the user");
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        h.chat.wait_idle().await;
        assert_eq!(asks.len(), 1);
        let ask = &asks[0];
        assert_eq!(
            (
                ask.session,
                ask.call_id.as_str(),
                ask.tool.as_str(),
                ask.arguments.as_str()
            ),
            (worker, "a", "history_search", SEARCH)
        );
        assert_eq!(
            ask.notes,
            [
                "Passed up by manager #2 (hired) to director #1 (test): Not mine.",
                "Passed up by director #1 (test) to the user: Your call.",
            ]
        );
        // The Director's ask says who passed it to it.
        let ChatEntry::User { text, .. } = &h.transcript().await[0] else {
            panic!("the ask first")
        };
        assert!(
            text.contains("\nPassed up by manager #2 (hired) to director #1 (test): Not mine.\n"),
            "{text}"
        );
        // The manager waits on its worker's ask: no report of its yet.
        assert!(
            !h.transcript()
                .await
                .iter()
                .any(|e| matches!(e, ChatEntry::User { text, .. }
                if text.starts_with("Report from manager"))),
            "{:?}",
            kinds(&h.transcript().await)
        );

        let allow = Decision {
            call_id: "a".into(),
            allow: true,
        };
        h.chat.decide(h.user, worker, allow).await.unwrap();
        until(
            &h,
            SESSION,
            &[
                "user",
                "assistant",
                "tool_result",
                "notice",
                "user",
                "assistant",
            ],
        )
        .await;
        h.chat.wait_idle().await;
        // Each pass left a notice in the worker's chat, where the call is.
        let worked = h.transcript_of(worker).await;
        assert_eq!(
            kinds(&worked),
            [
                "user",
                "assistant",
                "notice",
                "notice",
                "tool_result",
                "assistant"
            ]
        );
        let ran = results(&worked);
        assert!(
            ran[0]
                .1
                .ends_with("\n\nYour call waited for a decision. Allowed by the user."),
            "{ran:?}"
        );
    }

    /// A worker's file write that only its policy stops goes to its hirer, as any ask does; one
    /// to a protected name goes to the user, whatever the setting.
    #[tokio::test]
    async fn a_worker_s_file_ask_goes_to_its_hirer_and_a_protected_name_to_the_user() {
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("a", "files_write", r#"{"path":"notes.txt","content":"x"}"#)]),
            text_reply("Later."),
            calls_reply(&[("b", "files_write", r#"{"path":".env","content":"x"}"#)]),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let plain = hire(&h, SESSION, "worker", 10_000_000).await;
        let secret = hire(&h, SESSION, "worker", 10_000_000).await;
        let ws = h.files.path().join("ws");
        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id IN (?2, ?3)",
                rusqlite::params![folders, plain, secret],
            )
        })
        .await
        .unwrap();
        for worker in [plain, secret] {
            patch_tools(
                &h,
                worker,
                json!({ "tool_policies": { "files_write": "ask" } }),
            )
            .await;
        }

        brief_by_hand(&h, plain, SESSION).await;
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        brief_by_hand(&h, secret, SESSION).await;
        h.chat.wait_idle().await;
        let held =
            h.db.call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT awaiting_call_id, awaiting_with FROM chat_sessions
                     WHERE id IN (?1, ?2) ORDER BY id",
                )?;
                stmt.query_map([plain, secret], |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap();
        assert_eq!(
            held,
            [(Some("a".into()), Some(SESSION)), (Some("b".into()), None)]
        );
        assert!(!ws.join("notes.txt").exists() && !ws.join(".env").exists());
    }

    /// The holder of an ask denies it with a note, which the worker's call gets as its error; an
    /// answer naming a call the agent doesn't wait on, or an agent that doesn't ask, changes
    /// nothing.
    #[tokio::test]
    async fn a_hirer_denies_an_ask_and_a_stale_answer_is_refused() {
        let decide = |agent: i64, call: &str, decision: &str| {
            json!({ "agent": agent, "call": call, "decision": decision, "note": "Not now." })
                .to_string()
        };
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("a", "history_search", SEARCH)]),
            calls_reply(&[
                ("d1", "agents_decide", &decide(2, "zzz", "allow")),
                ("d2", "agents_decide", &decide(99, "a", "allow")),
                ("d3", "agents_decide", &decide(2, "a", "deny")),
            ]),
            text_reply("Denied."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        assert_eq!(worker, 2, "the script names this id");
        patch_tools(
            &h,
            worker,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;

        brief_by_hand(&h, worker, SESSION).await;
        until(&h, worker, &["user", "assistant", "tool_result", "notice"]).await;
        h.chat.wait_idle().await;
        let got = results(&h.transcript().await);
        let stale = |agent: i64, call: &str| {
            format!(
                "agent #{agent} doesn't wait on call {call:?} for you: it was decided already, or \
                 the ask isn't yours; agents_overview shows who holds each one"
            )
        };
        assert_eq!(
            got[..3],
            [
                ("d1".to_owned(), stale(2, "zzz"), true),
                ("d2".to_owned(), stale(99, "a"), true),
                (
                    "d3".to_owned(),
                    "Denied: worker #2 (hired)'s call has your note as its error, and its turn \
                     ended; its report comes back as usual."
                        .to_owned(),
                    false
                ),
            ]
        );
        let worked = h.transcript_of(worker).await;
        assert_eq!(
            results(&worked),
            [(
                "a".to_owned(),
                "denied by director #1 (test): Not now.".to_owned(),
                true
            )]
        );
        assert_eq!(
            notice_text(&worked[3]),
            "Stopped: a tool call was denied by director #1 (test)."
        );
    }

    /// A worker the server stops says so in its report, which waits for its foreman: nothing is
    /// woken while the server stops.
    #[tokio::test]
    async fn a_worker_the_server_stops_reports_that_and_wakes_no_one() {
        let mut h = harness(vec![
            vendor_model_prices(),
            streams_then_holds(&[delta(json!({ "content": "Hel" }))]),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        h.streamed(worker, "Hel").await;

        tokio::time::timeout(Duration::from_secs(1), h.chat.shutdown())
            .await
            .expect("shutdown cuts the call");
        let queued =
            h.db.call(|conn| chat_store::queued(conn, SESSION))
                .await
                .unwrap();
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert_eq!(
            queued[0].text,
            format!(
                "Worker #{worker} (hired) stopped without a final answer: Stopped as the server \
                 shut down while the model was replying; the call's cost wasn't reported."
            )
        );
        assert_eq!(queued[0].from, Some(worker));
        assert_eq!(h.chat.running_turns(), 0);
        assert_eq!(
            h.fake.seen().len(),
            2,
            "the price list and the worker's call"
        );
    }

    /// After a restart, the worker turn the crash cut off is repaired and its foreman gets the
    /// report, whose turn starts once the server runs; the worker waits for a brief.
    #[tokio::test]
    async fn after_a_restart_an_interrupted_workers_foreman_gets_its_report_and_runs() {
        let mut h = harness(vec![vendor_model_prices(), text_reply("Noted.")]).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        // As a crash leaves it: the worker's brief stored, its turn still marked running.
        h.db.call(move |conn| {
            chat_store::queue_from(conn, worker, SESSION, "Go.")?;
            chat_store::deliver_queued(conn, worker)?;
            chat_store::begin_turn(conn, worker, TurnKind::Messages)
        })
        .await
        .unwrap();

        let repaired =
            h.db.call(|conn| {
                let tx = conn.transaction()?;
                let repaired = agents::repair_interrupted(&tx)?;
                tx.commit()?;
                Ok(repaired)
            })
            .await
            .unwrap();
        assert_eq!(repaired, 1);
        h.chat.wake_agents().await.unwrap();
        until(&h, SESSION, &["user", "assistant"]).await;
        let ChatEntry::User { text, from, .. } = &h.transcript().await[0] else {
            panic!()
        };
        let report = format!(
            "Worker #{worker} (hired) stopped without a final answer: The previous turn was \
             interrupted before it finished."
        );
        assert_eq!((text, *from), (&report, Some(worker)));
        assert_eq!(kinds(&h.transcript_of(worker).await), ["user", "notice"]);
        h.chat.wait_idle().await;
    }

    /// Stop on the foreman cuts its worker's call and pauses both. The worker's report is queued
    /// and wakes no one; your next message to the foreman resumes it alone, report first.
    #[tokio::test]
    async fn stop_on_the_foreman_pauses_its_tree_and_your_next_message_resumes_the_foreman() {
        let mut h = harness(vec![
            vendor_model_prices(),
            streams_then_holds(&[delta(json!({ "content": "Hel" }))]),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        h.streamed(worker, "Hel").await;

        h.chat.stop(h.user, SESSION).await.unwrap();
        h.ended(worker).await;
        h.chat.wait_idle().await;
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Stopped));
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));
        let queued =
            h.db.call(|conn| chat_store::queued(conn, SESSION))
                .await
                .unwrap();
        assert_eq!(queued.len(), 1, "{queued:?}");
        let report =
            format!("Worker #{worker} (hired) stopped without a final answer: Stopped while");
        assert!(queued[0].text.starts_with(&report), "{}", queued[0].text);
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");
        let (_, state) = call(&app(&h), Method::GET, &format!("/sessions/{SESSION}"), None).await;
        assert_eq!(state["session"]["paused"], "stopped");

        let entries = h.say("go on").await;
        assert_eq!(kinds(&entries), ["user", "user", "assistant"]);
        assert_eq!(paused_of(&h, SESSION).await, None);
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));
        assert_eq!(
            h.fake.seen().len(),
            3,
            "the price list, the worker's call and yours"
        );
    }

    /// Stop on a worker pauses it alone, and its report wakes no one, not even its foreman, which
    /// isn't paused. A brief from the foreman resumes it.
    #[tokio::test]
    async fn a_stopped_workers_report_wakes_no_one_and_a_brief_from_its_foreman_resumes_it() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let again = json!({ "brief": "Again.", "agent": worker });
        // After the brief, the foreman's and the worker's calls race to the fake.
        h.fake = FakeEndpoint::start(vec![
            vendor_model_prices(),
            streams_then_holds(&[delta(json!({ "content": "Hel" }))]),
            calls_reply(&[("a", "agents_delegate", &again.to_string())]),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        brief_by_hand(&h, worker, SESSION).await;
        h.streamed(worker, "Hel").await;

        h.chat.stop(h.user, worker).await.unwrap();
        h.ended(worker).await;
        h.chat.wait_idle().await;
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));
        assert_eq!(paused_of(&h, SESSION).await, None);
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");
        // A wake alone starts nothing in a paused chat.
        brief_by_hand(&h, worker, SESSION).await;
        assert_eq!(
            kinds(&h.transcript_of(worker).await),
            ["user", "assistant", "notice"]
        );

        // The foreman takes the report with your message, and briefs the worker again.
        let entries = h.say("brief it again").await;
        assert_eq!(&kinds(&entries)[..2], ["user", "user"]);
        until(
            &h,
            worker,
            &["user", "assistant", "notice", "user", "user", "assistant"],
        )
        .await;
        assert_eq!(paused_of(&h, worker).await, None);
        h.chat.wait_idle().await;
    }

    /// Stop can pause a foreman while an `agents_delegate` of its already runs, past the turn's
    /// last look for Stop. The hire and the brief see the pause where they would take effect, and
    /// refuse: neither a new agent nor the worker Stop just paused starts a turn.
    #[tokio::test]
    async fn a_delegate_running_as_stop_pauses_its_hirer_hires_and_briefs_no_one() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let new = json!({ "brief": "Help.", "budget_usd": 0.01 }).to_string();
        let again = json!({ "brief": "Again.", "agent": worker }).to_string();
        let g = gated(vec![calls_reply(&[
            ("a", "agents_delegate", &new),
            ("b", "agents_delegate", &again),
        ])]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        script.push(text_reply("Noted."));
        h.fake = FakeEndpoint::start(script).await;
        read_prices_from_the_fake(&mut h);

        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        // Stop's pause, committed while the reply with the calls is on its way. Its signal to the
        // turn is left out: the turn would see it at its next checkpoint, after the calls.
        h.db.call(|conn| sessions::stop_tree(conn, SESSION))
            .await
            .unwrap();
        g.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        h.chat.wait_idle().await;

        let refused = |id: &str| (id.to_owned(), PAUSED_MEANWHILE.to_owned(), true);
        assert_eq!(results(&h.transcript().await), [refused("a"), refused("b")]);
        assert_eq!(hired_by(&h, SESSION).await, [worker]);
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));
        assert!(h.transcript_of(worker).await.is_empty());
        assert_eq!(
            h.fake.seen().len(),
            3,
            "the price list and the foreman's two calls"
        );
    }

    /// Past the turns an account allows (100 by default) in a tree since your last word in it, an agent's message
    /// pauses its chat with a notice, and no call. Your message there resumes it and starts the
    /// count again.
    #[tokio::test]
    async fn too_many_unattended_turns_pause_with_a_notice_and_your_message_resets_the_count() {
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply("Done."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET unattended_turns = ?2 WHERE id = ?1",
                rusqlite::params![SESSION, director::DEFAULT_UNATTENDED_TURNS],
            )
        })
        .await
        .unwrap();

        brief_by_hand(&h, worker, SESSION).await;
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Unattended));
        let entries = h.transcript_of(worker).await;
        assert_eq!(kinds(&entries), ["notice"]);
        assert_eq!(
            notice_text(&entries[0]),
            "Paused: agents in this chat's tree have run 100 turns on their own since your last \
             message there. Send a message to go on."
        );
        assert_eq!(h.fake.seen().len(), 0, "no call, so no price list either");

        // Your message takes the brief too; the worker's report then wakes the foreman, which
        // counts one turn.
        let entries = h.say_in(worker, "carry on").await;
        assert_eq!(kinds(&entries), ["notice", "user", "user", "assistant"]);
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        assert_eq!(paused_of(&h, worker).await, None);
        assert_eq!(unattended_of(&h, SESSION).await, 1);
    }

    /// The turns without you are the account's setting: a tree at 10 of 10 pauses on the next
    /// agent's message, and the notice names them.
    #[tokio::test]
    async fn the_turns_without_you_are_the_account_s_setting() {
        let mut h = harness(vec![vendor_model_prices()]).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let user = h.user;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO director_settings (user_id, unattended_turns) VALUES (?1, 10)",
                [user.0],
            )?;
            conn.execute(
                "UPDATE chat_sessions SET unattended_turns = 10 WHERE id = ?1",
                [SESSION],
            )
        })
        .await
        .unwrap();

        brief_by_hand(&h, worker, SESSION).await;
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Unattended));
        let entries = h.transcript_of(worker).await;
        assert_eq!(
            notice_text(&entries[0]),
            "Paused: agents in this chat's tree have run 10 turns on their own since your last \
             message there. Send a message to go on."
        );
    }

    /// A call past what the budget can ever hold pauses the chat; one short only for what
    /// another call in flight holds doesn't (`of_two_workers_that_each_fit_alone…`).
    #[tokio::test]
    async fn a_foreman_whose_budget_runs_short_pauses_and_a_report_doesnt_wake_it() {
        let mut h = harness(vec![vendor_model_prices(), text_reply("Done.")]).await;
        read_prices_from_the_fake(&mut h);
        // Less than one call's worst case ($0.005 for its 1,000 reply tokens).
        make_foreman(&h, SESSION, 1_000_000).await;
        let worker = hire(&h, SESSION, "worker", 1_000_000).await;

        let entries = h.say("go").await;
        assert!(
            notice_text(entries.last().unwrap())
                .ends_with("left. Raise the allowance, then send a message to go on."),
            "{entries:?}"
        );
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Budget));
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, worker, "Report."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        assert_eq!(kinds(&h.transcript().await), ["user", "notice"]);
    }

    /// The ids of the agents `parent` hired.
    async fn hired_by(h: &Harness, parent: i64) -> Vec<i64> {
        h.db.call(move |conn| agents::hired_by(conn, parent))
            .await
            .unwrap()
            .into_iter()
            .map(|agent| agent.id)
            .collect()
    }

    #[tokio::test]
    async fn a_foreman_hires_a_worker_whose_turn_runs_and_whose_report_wakes_the_foreman() {
        let brief = json!({ "brief": "Write the notes.\nKeep them short.", "budget_usd": 0.05 });
        // After the hire, the foreman's and the worker's calls race to the fake, so every reply
        // after it is the same.
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("d1", "agents_delegate", &brief.to_string())]),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        h.say("Get the notes written.").await;
        let foreman_tools = h.request_tools(1).unwrap();
        assert!(
            foreman_tools.ends_with(
                &[
                    "agents_delegate",
                    "agents_overview",
                    "agents_decide",
                    "models_pick",
                    "wake_after",
                    "context_compact",
                    "web_fetch",
                    "llm_map"
                ]
                .map(String::from)
            )
        );
        let [worker] = hired_by(&h, SESSION).await[..] else {
            panic!("one worker hired")
        };
        until(&h, worker, &["user", "assistant"]).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        let foreman = loop {
            let foreman = h.transcript().await;
            let reported = foreman
                .iter()
                .any(|e| matches!(e, ChatEntry::User { from: Some(from), .. } if *from == worker));
            if reported && kinds(&foreman).last() == Some(&"assistant") {
                break foreman;
            }
            assert!(Instant::now() < deadline, "{:?}", kinds(&foreman));
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        h.chat.wait_idle().await;

        let (_, listed) = call(&app(&h), Method::GET, &format!("/sessions/{worker}"), None).await;
        let session = &listed["session"];
        assert_eq!(
            (&session["role"], &session["budget"], &session["title"]),
            (
                &json!("worker"),
                &json!(50_000_000),
                &json!("Write the notes.")
            )
        );
        // Its brief names who wrote it, and its prompt who hired it.
        let entries = h.transcript_of(worker).await;
        let ChatEntry::User { text, from, .. } = &entries[0] else {
            panic!("{entries:?}")
        };
        assert_eq!(
            (text.as_str(), *from),
            (
                "Brief from director #1 (test):\n\nWrite the notes.\nKeep them short.",
                Some(SESSION)
            )
        );
        let prompt = h.db.call(move |conn| chat_store::frozen(conn, worker));
        let prompt = prompt.await.unwrap().unwrap().system;
        assert!(
            prompt.contains("You were hired by agent #1 for one job"),
            "{prompt}"
        );
        // The foreman's call said whom it hired, and the worker's report came back to it.
        let hired = &results(&foreman)[0].1;
        assert_eq!(
            hired,
            &format!(
                "Hired worker #{worker} (Write the notes.) on this computer with no folders, with \
                 openrouter vendor/model, and a budget of $0.05. Its report comes back to you as \
                 a message when its turn ends."
            )
        );
        let report = foreman.iter().find_map(|e| match e {
            ChatEntry::User {
                text,
                from: Some(from),
                ..
            } if *from == worker => Some(text.clone()),
            _ => None,
        });
        assert_eq!(
            report,
            Some(format!(
                "Report from worker #{worker} (Write the notes.):\n\nDone."
            ))
        );
    }

    /// A hire on a tier gets the model the account chose for it, and one on a tier it hasn't set
    /// gets the hirer's own; `agents_overview` lists them both ways.
    #[tokio::test]
    async fn a_hire_on_a_tier_gets_its_model_and_one_on_an_unset_tier_the_hirers() {
        let fast = json!({ "brief": "Quick.", "tier": "fast", "budget_usd": 0.01 }).to_string();
        let strong = json!({ "brief": "Hard.", "tier": "strong", "budget_usd": 0.01 }).to_string();
        let calls = [
            ("o", "agents_overview", "{}"),
            ("a", "agents_delegate", fast.as_str()),
            ("b", "agents_delegate", strong.as_str()),
        ];
        // After the hires, the agents' calls race to the fake, so every reply after them is the
        // same.
        let mut script = vec![vendor_model_prices(), calls_reply(&calls)];
        script.extend((0..6).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let user = h.user;
        h.db.call(move |conn| {
            let tiers = r#"{"fast":{"provider":"openrouter","model":"vendor/fast"}}"#;
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers],
            )
        })
        .await
        .unwrap();
        h.say("Hire two.").await;
        h.chat.wait_idle().await;

        let mut models = Vec::new();
        for agent in hired_by(&h, SESSION).await {
            let (_, listed) =
                call(&app(&h), Method::GET, &format!("/sessions/{agent}"), None).await;
            models.push(listed["session"]["model"].clone());
        }
        assert_eq!(models, [json!("vendor/fast"), json!("vendor/model")]);
        let got = results(&h.transcript().await);
        let overview: Value = serde_json::from_str(&got[0].1).unwrap();
        assert_eq!(
            overview["tiers"],
            json!({
                "fast": { "provider": "openrouter", "model": "vendor/fast", "on": null },
                "standard": "not set: your own model",
                "strong": "not set: your own model",
            })
        );
        let listed: Vec<&Value> = overview["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| &m["model"])
            .collect();
        assert_eq!(listed, [&json!("vendor/model"), &json!("vendor/fast")]);
        // Called before the hires: nothing done yet.
        assert_eq!(overview["track_record_last_30_days"], json!([]));
    }

    /// A hire of a type is told the type's text, gets only the tools it allows of the hirer's, and
    /// the type's model: a tier's, or the hirer's own when that tier isn't set. A type that
    /// doesn't exist, or a role the type isn't, is refused.
    #[tokio::test]
    async fn a_hire_of_a_type_gets_its_text_its_tools_and_its_model() {
        let hire = |kind: &str, role: Option<&str>| {
            let mut call = json!({ "brief": "Commit it.", "type": kind, "budget_usd": 0.01 });
            if let Some(role) = role {
                call["role"] = json!(role);
            }
            call.to_string()
        };
        let calls = [
            hire("committer", None),
            hire("reviewer", None),
            hire("nope", None),
            hire("committer", Some("manager")),
        ];
        let calls: Vec<(String, &str, &str)> = calls
            .iter()
            .enumerate()
            .map(|(i, call)| (format!("d{i}"), "agents_delegate", call.as_str()))
            .collect();
        let calls: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, name, args)| (id.as_str(), *name, *args))
            .collect();
        let mut script = vec![vendor_model_prices(), calls_reply(&calls)];
        script.extend((0..6).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let user = h.user;
        h.db.call(move |conn| {
            let tiers = r#"{"fast":{"provider":"openrouter","model":"vendor/fast"}}"#;
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers],
            )
        })
        .await
        .unwrap();
        h.say("Commit and review.").await;
        h.chat.wait_idle().await;

        // The foreman's prompt listed the types it can hire.
        let foreman_prompt = h.request_messages(1)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            foreman_prompt.contains("<agent_type name=\"committer\" role=\"worker\">"),
            "{foreman_prompt}"
        );
        let [committer, reviewer] = hired_by(&h, SESSION).await[..] else {
            panic!("two agents hired")
        };
        let got = results(&h.transcript().await);
        assert!(
            got[0].1.contains(" as a committer on this computer"),
            "{got:?}"
        );
        assert_eq!(
            got[2].1,
            "no agent type named \"nope\"; your system prompt lists them"
        );
        assert_eq!(
            got[3].1,
            "committer is a worker type: leave role out, or name another type"
        );

        let (_, listed) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{committer}"),
            None,
        )
        .await;
        let session = &listed["session"];
        assert_eq!(session["model"], "vendor/fast", "its tier's model");
        // Its tools: files_read, files_search and shell_run, of the hirer's.
        assert_eq!(
            session["hidden_toolsets"],
            json!([
                "agents", "context", "history", "llm", "models", "notes", "python", "terminal",
                "usage", "wake", "web", "wiki"
            ])
        );
        assert_eq!(
            (
                &session["tool_policies"]["files_read"],
                &session["tool_policies"]["files_write"],
                &session["tool_policies"]["shell_run"]
            ),
            (&json!("allow"), &json!("deny"), &json!("allow"))
        );
        let (_, listed) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{reviewer}"),
            None,
        )
        .await;
        assert_eq!(
            listed["session"]["model"], "vendor/model",
            "strong isn't set: the hirer's"
        );

        let prompt = h.db.call(move |conn| chat_store::frozen(conn, committer));
        let prompt = prompt.await.unwrap().unwrap().system;
        let kind = agent_types::built_ins().swap_remove(3);
        assert!(
            prompt.contains(&format!(
                "{}\n\nYou were hired by agent #1 as a committer for one job: the brief.",
                kind.prompt
            )),
            "{prompt}"
        );
    }

    /// A type in the hirer's folders beats the built-in one of its name and is listed in the
    /// hirer's prompt, and the hire reads it again, so the agent gets its newest text.
    #[tokio::test]
    async fn a_folders_type_beats_a_built_in_one_and_is_read_again_at_the_hire() {
        let words = |body: &str| format!("---\nname: committer\ndescription: Ours.\n---\n{body}\n");
        let brief = json!({ "brief": "Commit it.", "type": "committer", "budget_usd": 0.01 });
        // The file changes after the foreman's system entry, while its call is answered.
        let file: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> = Arc::default();
        let (changed, newer) = (Arc::clone(&file), words("New words."));
        let hire =
            calls_reply(&[("d", "agents_delegate", &brief.to_string())]).on_request(move || {
                let path = changed.lock().unwrap().clone().expect("the type's file");
                std::fs::write(path, newer).unwrap();
            });
        let mut script = vec![vendor_model_prices(), hire];
        script.extend((0..4).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let ws = std::path::PathBuf::from(give_folder(&h).await);
        let path = ws.join(".claude").join("agents").join("committer.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, words("Old words.")).unwrap();
        *file.lock().unwrap() = Some(path);
        h.say("Commit.").await;
        h.chat.wait_idle().await;

        let foreman = h.request_messages(1)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            foreman.contains("<agent_type name=\"committer\" role=\"worker\">Ours.</agent_type>"),
            "{foreman}"
        );
        let [committer] = hired_by(&h, SESSION).await[..] else {
            panic!("one agent hired")
        };
        let prompt = h.db.call(move |conn| chat_store::frozen(conn, committer));
        let prompt = prompt.await.unwrap().unwrap().system;
        assert!(
            prompt.contains("New words.\n\nYou were hired by agent #1 as a committer"),
            "{prompt}"
        );
    }

    /// The team wiki's agent types and skills reach a hirer's prompt after its folders' (a
    /// folder's type beats the team's of its name), and a hire of the team's type gets its page's
    /// text.
    #[tokio::test]
    async fn a_teams_wiki_types_and_skills_are_listed_and_its_type_hired() {
        let brief = json!({ "brief": "Test it.", "type": "tester", "budget_usd": 0.01 });
        let mut script = vec![
            vendor_model_prices(),
            calls_reply(&[("d", "agents_delegate", &brief.to_string())]),
        ];
        script.extend((0..4).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let ws = std::path::PathBuf::from(give_folder(&h).await);
        let path = ws.join(".claude").join("agents").join("committer.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "---\nname: committer\ndescription: Ours.\n---\nMine.\n",
        )
        .unwrap();
        let (team, user) = (team_of(&h.db, h.user).id, h.user);
        h.db.call(move |conn| {
            for (path, text) in [
                (
                    "agents/committer",
                    "---\nname: committer\ndescription: The team's.\n---\nTheirs.\n",
                ),
                (
                    "agents/tester",
                    "---\nname: tester\ndescription: Tests.\n---\nTest what you're given.\n",
                ),
                (
                    "skills/triage",
                    "---\nname: triage\ndescription: Sorts issues.\n---\nSteps.\n",
                ),
            ] {
                let by = wiki::Author::Person(user);
                wiki::write(conn, team, path, Some(text), by, None)?.expect("written");
            }
            Ok(())
        })
        .await
        .unwrap();
        h.say("Test.").await;
        h.chat.wait_idle().await;

        let foreman = h.request_messages(1)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        for listed in [
            "<agent_type name=\"committer\" role=\"worker\">Ours.</agent_type>",
            "<agent_type name=\"tester\" role=\"worker\">Tests.</agent_type>",
            "<skill name=\"triage\" page=\"skills/triage\">Sorts issues.</skill>",
        ] {
            assert!(foreman.contains(listed), "{listed}: {foreman}");
        }
        let [tester] = hired_by(&h, SESSION).await[..] else {
            panic!("one agent hired")
        };
        let prompt = h.db.call(move |conn| chat_store::frozen(conn, tester));
        let prompt = prompt.await.unwrap().unwrap().system;
        assert!(
            prompt.contains("Test what you're given.\n\nYou were hired by agent #1 as a tester"),
            "{prompt}"
        );
        // The session says which type, for the Config tab.
        let shown = h.chat.state(h.user, tester, None).await.unwrap().session;
        assert_eq!(shown.agent_type.as_deref(), Some("tester"));
    }

    /// End to end (`plans/superagent.md`, Phase 3): the foreman hires a committer into its git
    /// repo, which is offered the committer's tools of the foreman's, is told the committer's
    /// text, and commits through `shell_run` once the user allows the call; its report wakes the
    /// foreman. One model call a turn, so the foreman's turn ends at the hire and no two calls
    /// race to the fake; an allowed call's turn gets a fresh one.
    #[tokio::test]
    async fn a_committer_hired_into_a_repo_commits_through_shell_run() {
        let brief = json!({ "brief": "Commit notes.md as \"Add notes\".", "type": "committer",
                            "budget_usd": 0.01 });
        let commit = json!({ "command": "git add notes.md; git commit -q -m \"Add notes\"" });
        let limits = TurnLimits {
            model_calls: 1,
            ..retrying_after(Duration::ZERO)
        };
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("d", "agents_delegate", &brief.to_string())]),
            calls_reply(&[("s1", "shell_run", &commit.to_string())]),
            text_reply("Committed."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake_limited(&mut h, limits);
        make_foreman(&h, SESSION, 100_000_000).await;
        let ws = std::path::PathBuf::from(give_folder(&h).await);
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&ws)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.test"]);
        std::fs::write(ws.join("notes.md"), "notes\n").unwrap();
        // The committer gets the Director's policies: its commit waits for the user.
        set_director_tools(&h, "[]", r#"{"shell_run":"ask"}"#).await;
        asks_go_to_the_user(&h).await;
        h.say("Commit the notes.").await;
        let [committer] = hired_by(&h, SESSION).await[..] else {
            panic!("one agent hired")
        };
        until(&h, committer, &["user", "assistant"]).await;
        // Both turns end: the foreman's at its one call, the committer's waiting on its commit.
        h.chat.wait_idle().await;

        let decision = Decision {
            call_id: "s1".into(),
            allow: true,
        };
        h.chat.decide(h.user, committer, decision).await.unwrap();
        h.chat.wait_idle().await;

        assert_eq!(git(&["log", "-1", "--format=%s"]), "Add notes\n");
        let offered = h.request_tools(2).unwrap();
        assert_eq!(
            offered,
            [
                "files_list",
                "files_read",
                "files_search",
                "files_write",
                "files_edit",
                "shell_run",
                "shell_start",
                "shell_stop"
            ]
        );
        let (_, listed) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{committer}"),
            None,
        )
        .await;
        let policies = &listed["session"]["tool_policies"];
        assert_eq!(
            (&policies["files_write"], &policies["shell_run"]),
            (&json!("deny"), &json!("ask"))
        );
        let prompt = h.request_messages(2)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            prompt.contains("You were hired by agent #1 as a committer for one job"),
            "{prompt}"
        );
        let foreman = h.transcript().await;
        assert!(
            foreman
                .iter()
                .any(|e| matches!(e, ChatEntry::User { text, .. }
                if text.starts_with(&format!("Report from worker #{committer}"))
                    && text.ends_with("Committed."))),
            "{:?}",
            kinds(&foreman)
        );
    }

    #[tokio::test]
    async fn a_worker_isnt_offered_delegate_and_a_call_anyway_is_refused() {
        let brief = json!({ "brief": "Help.", "budget_usd": 0.01 }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("d1", "agents_delegate", &brief)]),
            text_reply("Alone."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;

        let entries = h.say_in(worker, "go").await;
        assert_eq!(
            results(&entries)[0].1,
            "agents_delegate is for a foreman or a manager; a worker does its job itself"
        );
        let tools = h.request_tools(1).unwrap();
        assert!(
            !tools
                .iter()
                .any(|t| t == "agents_delegate" || t == "agents_overview" || t == "agents_decide"),
            "{tools:?}"
        );
        assert!(hired_by(&h, worker).await.is_empty());
        // Its report wakes the foreman.
        until(&h, SESSION, &["user", "assistant"]).await;
    }

    #[tokio::test]
    async fn a_hire_that_cant_be_says_why_and_hires_no_one() {
        let calls = [
            ("a", json!({ "brief": "x", "budget_usd": 1 })),
            (
                "b",
                json!({ "brief": "x", "budget_usd": 0.01, "machine": "nowhere" }),
            ),
            (
                "c",
                json!({ "brief": "x", "budget_usd": 0.01,
                        "model": { "provider": "machine", "model": "qwen" } }),
            ),
            (
                "d",
                json!({ "brief": "x", "budget_usd": 0.01, "folders": ["relative"] }),
            ),
            ("e", json!({ "brief": "x", "agent": 99 })),
        ]
        .map(|(id, args)| (id, args.to_string()));
        let refs: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, args)| (*id, "agents_delegate", args.as_str()))
            .collect();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&refs),
            text_reply("I couldn't."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;

        let got = results(&h.say("hire").await);
        assert!(got.iter().all(|(_, _, is_error)| *is_error), "{got:?}");
        let said: Vec<&str> = got.iter().map(|(_, output, _)| output.as_str()).collect();
        assert_eq!(said[0], "budget_usd is more than your own budget of $0.10");
        assert_eq!(
            said[1],
            "no machine named \"nowhere\"; agents_overview lists them"
        );
        assert_eq!(
            said[2],
            "a machine's model needs on: its machine, as agents_overview lists it"
        );
        assert!(said[3].contains("relative"), "{}", said[3]);
        assert_eq!(
            said[4],
            "agent 99 isn't one you hired; agents_overview lists yours"
        );
        assert!(hired_by(&h, SESSION).await.is_empty());
    }

    /// A hire's new folder is made on its machine after every other check, and is its only
    /// folder; a hire refused before then makes none, and one refused after says what stays.
    #[tokio::test]
    async fn a_hire_in_a_new_folder_works_there_alone_and_a_refused_one_says_what_was_made() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        // The foreman works on the laptop, served in process sharing `remote/` only.
        let remote = h.files.path().join("remote");
        for dir in ["ws", "data"] {
            std::fs::create_dir_all(remote.join(dir)).unwrap();
        }
        let user = h.user;
        let laptop =
            h.db.call(move |conn| {
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', 'h') RETURNING id",
                    [user.0],
                    |r| r.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        let shared = director_machine::protocol::Shared::new(
            dunce::canonicalize(remote.join("data")).unwrap(),
            director_machine::folders::Roots::Under(vec![dunce::canonicalize(&remote).unwrap()]),
        );
        let machines = Arc::clone(&h.chat.env.machines);
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move { machines.serve_in_process(laptop, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(laptop) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the laptop comes online");
        let resolved =
            |path: std::path::PathBuf| dunce::canonicalize(path).unwrap().display().to_string();
        let ws = resolved(remote.join("ws"));
        let own = serde_json::to_string(&[&ws]).unwrap();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET machine_id = ?2, folders = ?3 WHERE id = ?1",
                rusqlite::params![SESSION, laptop, own],
            )
        })
        .await
        .unwrap();
        let unshared = h.files.path().join("ws");
        let many: Vec<String> = (0..16)
            .map(|i| {
                let dir = remote.join("many").join(i.to_string());
                std::fs::create_dir_all(&dir).unwrap();
                resolved(dir)
            })
            .collect();
        let in_ws = |name: &str| json!({ "parent": ws, "name": name });
        let calls = [
            json!({ "brief": "x", "budget_usd": 0.01, "new_folder": in_ws("job") }),
            json!({ "brief": "x", "budget_usd": 0.01, "new_folder": in_ws("job") }),
            json!({ "brief": "x", "budget_usd": 0.01,
                    "new_folder": { "parent": resolved(unshared.clone()), "name": "job" } }),
            json!({ "brief": "x", "budget_usd": 0.01, "new_folder": in_ws("typo"),
                    "model": { "provider": "machine", "model": "qwen" } }),
            json!({ "brief": "x", "budget_usd": 0.01, "folders": [ws], "new_folder": in_ws("inner") }),
            json!({ "brief": "x", "budget_usd": 0.01, "folders": many, "new_folder": in_ws("extra") }),
        ]
        .map(|args| args.to_string());
        let ids = ["a", "b", "c", "d", "e", "f"];
        let refs: Vec<(&str, &str, &str)> = ids
            .iter()
            .zip(&calls)
            .map(|(id, args)| (*id, "agents_delegate", args.as_str()))
            .collect();
        // The foreman's next step, its worker's turn and the foreman's on its report.
        h.fake = FakeEndpoint::start(vec![
            vendor_model_prices(),
            calls_reply(&refs),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);

        let got = results(&h.say("hire").await);
        let said: Vec<&str> = got.iter().map(|(_, output, _)| output.as_str()).collect();
        let job = resolved(remote.join("ws/job"));
        assert!(
            !got[0].2 && said[0].starts_with(&format!("Made {job}. Hired worker #")),
            "{}",
            said[0]
        );
        assert!(
            said[0].contains(&format!(" on Laptop in {job}, with ")),
            "{}",
            said[0]
        );
        let [worker] = hired_by(&h, SESSION).await[..] else {
            panic!("one agent hired")
        };
        let stored: (Option<i64>, String) =
            h.db.call(move |conn| {
                conn.query_row(
                    "SELECT machine_id, folders FROM chat_sessions WHERE id = ?1",
                    [worker],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(
            stored,
            (Some(laptop), serde_json::to_string(&[&job]).unwrap())
        );
        assert!(got[1..].iter().all(|(_, _, is_error)| *is_error), "{got:?}");
        assert_eq!(
            said[1],
            format!("{job} already exists; give it in folders instead")
        );
        assert!(
            said[2].contains("isn't shared on this machine"),
            "{}",
            said[2]
        );
        assert!(!unshared.join("job").exists());
        assert_eq!(
            said[3],
            "a machine's model needs on: its machine, as agents_overview lists it"
        );
        assert!(
            !remote.join("ws/typo").exists(),
            "made before the model was checked"
        );
        let inner = resolved(remote.join("ws/inner"));
        assert!(
            said[4].starts_with(&format!("made {inner}, which stays; "))
                && said[4].contains("overlap"),
            "{}",
            said[4]
        );
        assert_eq!(
            said[5],
            "a chat holds at most 16 folders, new_folder included"
        );
        assert!(!remote.join("ws/extra").exists());
        h.chat.wait_idle().await;
        serving.abort();
    }

    /// A hire on a harness is a worker on the hirer's own machine, in folders there, on a harness
    /// that machine offers; the overview lists what each machine offers.
    #[tokio::test]
    async fn a_hire_on_a_harness_is_a_worker_on_a_machine_that_offers_it() {
        let codex = json!({ "provider": "codex", "model": "gpt-5.6-luna" });
        let calls = [
            (
                "a",
                json!({ "brief": "x", "budget_usd": 0.01, "role": "manager", "model": codex }),
            ),
            (
                "b",
                json!({ "brief": "x", "budget_usd": 0.01,
                        "model": { "provider": "codex", "model": "gpt-5.6-luna", "on": "OTHER" } }),
            ),
            (
                "c",
                json!({ "brief": "x", "budget_usd": 0.01,
                        "model": { "provider": "claude-code", "model": "opus" } }),
            ),
            (
                "d",
                json!({ "brief": "x", "budget_usd": 0.01, "model": codex }),
            ),
            ("e", json!({})),
        ]
        .map(|(id, args)| (id, args.to_string()));
        let refs: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, args)| match *id {
                "e" => (*id, "agents_overview", args.as_str()),
                _ => (*id, "agents_delegate", args.as_str()),
            })
            .collect();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&refs),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let user = h.user;
        h.db.call(move |conn| {
            let report = r#"[{"kind":"codex","version":"0.153.4","models":[{"id":"gpt-5.6-luna","label":"Luna","efforts":["low"]}],"problems":[],"warnings":[]}]"#;
            let machine: i64 = conn.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash, harnesses_json)
                 VALUES (?1, 'TOWER', 'windows', 'hash', ?2) RETURNING id",
                rusqlite::params![user.0, report],
                |row| row.get(0),
            )?;
            conn.execute(
                r#"UPDATE chat_sessions SET machine_id = ?2, folders = '["C:\\work"]' WHERE id = ?1"#,
                rusqlite::params![SESSION, machine],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("hire").await);
        let said: Vec<&str> = got.iter().map(|(_, output, _)| output.as_str()).collect();
        assert_eq!(
            said[0],
            "Codex runs only workers: leave role out, or name a worker type"
        );
        assert_eq!(
            said[1],
            "Codex runs on the hire's own machine, TOWER: leave on out, or give machine \"OTHER\" too"
        );
        assert_eq!(
            said[2],
            "Claude Code isn't offered on this chat's machine: run `director-machine harness add \
             claude` there"
        );
        assert!(!got[3].2, "{}", said[3]);
        let overview: Value = serde_json::from_str(said[4]).unwrap();
        let tower = overview["machines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|machine| machine["name"] == "TOWER")
            .unwrap();
        assert_eq!(tower["harnesses"][0]["provider"], "codex");
        assert_eq!(tower["harnesses"][0]["models"], json!(["gpt-5.6-luna"]));
        let hired = hired_by(&h, SESSION).await;
        assert_eq!(hired.len(), 1);
        let worker = hired[0];
        let (provider, folders): (String, String) =
            h.db.call(move |conn| {
                conn.query_row(
                    "SELECT provider, folders FROM chat_sessions WHERE id = ?1",
                    [worker],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(
            (provider.as_str(), folders.as_str()),
            ("codex", r#"["C:\\work"]"#)
        );
    }

    #[tokio::test]
    async fn a_hire_and_the_calls_result_are_stored_together_or_not_at_all() {
        let brief = json!({ "brief": "x", "budget_usd": 0.01 }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("d1", "agents_delegate", &brief)]),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        // Storing the call's result fails, as a full disk would.
        h.db.call(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER no_results BEFORE INSERT ON chat_entries
                     WHEN NEW.kind = 'tool_result'
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
        })
        .await
        .unwrap();

        let entries = h.say("hire").await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        assert!(notice_text(&entries[2]).contains("database error"));
        let sessions: i64 = h
            .db
            .call(|conn| conn.query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(sessions, 1, "no hire without its result");
    }

    #[tokio::test]
    async fn briefing_an_idle_agent_starts_its_turn_and_another_agents_is_refused() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let manager = hire(&h, SESSION, "manager", 10_000_000).await;
        let theirs = hire(&h, manager, "worker", 1_000_000).await;
        let ours = json!({ "brief": "More, please.", "agent": worker, "budget_usd": 0.02 });
        let not_ours = json!({ "brief": "You too.", "agent": theirs });
        // After the brief, the foreman's and the worker's calls race to the fake.
        let script = vec![
            vendor_model_prices(),
            calls_reply(&[
                ("a", "agents_delegate", &ours.to_string()),
                ("b", "agents_delegate", &not_ours.to_string()),
            ]),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ];
        h.fake = FakeEndpoint::start(script).await;
        read_prices_from_the_fake(&mut h);

        let got = results(&h.say("brief them").await);
        assert_eq!(
            got[0].1,
            format!(
                "Briefed worker #{worker} (hired), with a budget of $0.02. Its report comes back \
                 to you as a message when its turn ends."
            )
        );
        assert_eq!(
            got[1].1,
            format!("agent {theirs} isn't one you hired; agents_overview lists yours")
        );
        until(&h, worker, &["user", "assistant"]).await;
        let ChatEntry::User { text, from, .. } = &h.transcript_of(worker).await[0] else {
            panic!()
        };
        assert_eq!(
            (text.as_str(), *from),
            (
                "Brief from director #1 (test):\n\nMore, please.",
                Some(SESSION)
            )
        );
        assert_eq!(
            agent_budget(&h, worker).await.unwrap().budget,
            usd(20_000_000)
        );
        assert!(h.transcript_of(theirs).await.is_empty());
        h.chat.wait_idle().await;
    }

    #[tokio::test]
    async fn an_agents_message_queued_while_a_compaction_runs_starts_a_turn_after_it() {
        let long = "a".repeat(100_000);
        let g = gated(vec![text_reply("Summary.")]);
        let mut script = vec![text_reply(&long), text_reply("ok")];
        script.extend(g.replies);
        script.push(text_reply("On it."));
        let h = harness(script).await;
        h.say("first").await;
        h.say("second").await;
        let sender = h.new_session("vendor/model").await;
        let uri = format!("/sessions/{SESSION}/compact");
        let (status, _) = call(&app(&h), Method::POST, &uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        g.arrived.wait(0).await;

        // A compaction takes no messages: this one waits for its end.
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, sender, "Report: done."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        g.gates[0].notify_one();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let entries = h.transcript().await;
            if kinds(&entries).ends_with(&["compaction", "user", "assistant"]) {
                let ChatEntry::User { text, from, .. } = &entries[entries.len() - 2] else {
                    panic!()
                };
                assert_eq!((text.as_str(), *from), ("Report: done.", Some(sender)));
                break;
            }
            assert!(Instant::now() < deadline, "{:?}", kinds(&entries));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        h.chat.wait_idle().await;
        assert_eq!(
            h.fake.seen().len(),
            4,
            "two messages, the summary, and the report's turn"
        );
    }

    #[tokio::test]
    async fn a_wake_the_running_turn_already_answered_makes_no_model_call() {
        let g = gated(vec![calls_reply(&[("c", "history_search", SEARCH)])]);
        let mut script = g.replies;
        script.push(text_reply("Both."));
        let h = harness(script).await;
        let sender = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, sender, "Report: done."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        g.gates[0].notify_one();

        h.chat.wait_for_turn(SESSION).await;
        h.chat.wait_idle().await;
        // The turn took the report at its next step; the wake it left found nothing queued.
        assert_eq!(
            kinds(&h.transcript().await),
            ["user", "assistant", "tool_result", "user", "assistant"]
        );
        assert_eq!(h.fake.seen().len(), 2);
    }

    #[tokio::test]
    async fn a_wake_while_a_session_is_claimed_is_passed_on_when_the_claim_is_dropped() {
        let h = harness(vec![text_reply("On it.")]).await;
        let sender = h.new_session("vendor/model").await;
        let held = h.chat.reserve(SESSION).unwrap();
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, sender, "Report: done."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        assert!(h.transcript().await.is_empty(), "the claim holds it off");

        drop(held);
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
    }

    #[tokio::test]
    async fn a_wake_while_a_turn_starts_wakes_the_session_again_when_that_turn_ends() {
        let h = harness(vec![text_reply("On it.")]).await;
        let sender = h.new_session("vendor/model").await;
        let held = h.chat.reserve(SESSION).unwrap();
        h.db.call(move |conn| chat_store::queue_from(conn, SESSION, sender, "Report: done."))
            .await
            .unwrap();
        h.chat.wake(SESSION).await.unwrap();
        // A turn that takes no messages: a compaction, with nothing to compact.
        h.chat.launch(held, SESSION, Start::Compact(None));

        until(&h, SESSION, &["notice", "user", "assistant"]).await;
        h.chat.wait_idle().await;
    }

    #[tokio::test]
    async fn a_manager_reports_only_once_its_workers_are_done() {
        let g = gated(vec![text_reply("Worked.")]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        script.extend([
            text_reply("Waiting for my worker."),
            text_reply("Managed."),
            text_reply("Thanks."),
        ]);
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;

        h.chat
            .send(h.user, worker, "work".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        h.say_in(manager, "manage").await;
        // Its worker still works: no report, so the foreman isn't woken.
        assert!(h.transcript().await.is_empty());

        g.gates[0].notify_one();
        // The worker's report wakes the manager, whose turn then reports to the foreman.
        until(&h, manager, &["user", "assistant", "user", "assistant"]).await;
        until(&h, SESSION, &["user", "assistant"]).await;
        let ChatEntry::User { text, from, .. } = &h.transcript().await[0] else {
            panic!()
        };
        assert_eq!(
            (text.as_str(), *from),
            (
                format!("Report from manager #{manager} (hired):\n\nManaged.").as_str(),
                Some(manager)
            )
        );
        h.chat.wait_idle().await;
    }

    /// Each model shows once, at its list prices: not a cache write's price or a longer prompt's,
    /// which the budget check counts (`pricing::worst_case`).
    #[tokio::test]
    async fn overview_shows_the_budget_machines_models_and_agents() {
        // `vendor_model_prices`, plus a dearer cache write and a dearer tier above 100k tokens.
        let prices = Reply::json(
            200,
            json!({ "data": [{
                "id": "vendor/model",
                "name": "Vendor Model",
                "context_length": 200000,
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "pricing": { "prompt": "0.000001", "completion": "0.000005",
                             "input_cache_write": "0.00000125",
                             "overrides": [{ "min_prompt_tokens": 100000, "prompt": "0.000002",
                                             "completion": "0.00001" }] },
                "supported_parameters": ["tools"],
            }] }),
        );
        let mut h = harness(vec![
            prices,
            calls_reply(&[("o", "agents_overview", "{}")]),
            text_reply("Seen."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let waiting = hire(&h, SESSION, "worker", 10_000_000).await;
        h.db.call(move |conn| timers::set(conn, waiting, 5, "Check CI."))
            .await
            .unwrap();
        // The chat's own model is pinned too, after another.
        h.db.call(|conn| {
            conn.execute(
                "INSERT INTO model_pins (user_id, pins)
                 SELECT user_id, ?2 FROM chat_sessions WHERE id = ?1",
                rusqlite::params![
                    SESSION,
                    r#"[{"provider":"openrouter","model":"other/model"},
                        {"provider":"openrouter","model":"vendor/model"}]"#
                ],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("look").await);
        let seen: Value = serde_json::from_str(&got[0].1).unwrap();
        // The call that asked for it cost $0.0000125. A chat with the Director's budget is an
        // allowance per message.
        assert_eq!(
            seen["your_budget"],
            json!({ "budget": "$0.10", "spent": "$0.0000125", "held_for_calls_in_flight": "$0.00",
                    "left": "$0.0999875", "capped_by": null,
                    "renews": "with each message from the user" })
        );
        assert_eq!(
            seen["machines"],
            json!([{ "name": "this computer", "os": std::env::consts::OS, "online": true,
                     "offers_models": false }])
        );
        assert_eq!(
            seen["models"],
            json!([{ "provider": "openrouter", "model": "vendor/model", "on": null,
                     "usd_per_million_prompt_tokens": "1.00",
                     "usd_per_million_reply_tokens": "5.00", "window_tokens": 200000 },
                   { "provider": "openrouter", "model": "other/model", "on": null,
                     "usd_per_million_prompt_tokens": null,
                     "usd_per_million_reply_tokens": null, "window_tokens": null }])
        );
        // The chat itself tops its tree, and its turn runs. Each was active just now.
        let mut agents = seen["agents"].clone();
        for agent in agents.as_array_mut().unwrap() {
            let active = agent
                .as_object_mut()
                .unwrap()
                .remove("last_active")
                .unwrap();
            assert!(active.as_str().unwrap().starts_with("20"), "{active}");
        }
        assert_eq!(
            agents,
            json!([{ "id": SESSION, "hired_by": null, "level": 0, "role": "director",
                     "type": null, "title": "test", "provider": "openrouter",
                     "model": "vendor/model", "machine": null, "doing": "working",
                     "budget": "$0.10", "spent": "$0.0000125", "last_report": null },
                   { "id": worker, "hired_by": SESSION, "level": 1, "role": "worker",
                     "type": null, "title": "hired", "provider": "openrouter",
                     "model": "vendor/model", "machine": null, "doing": "idle",
                     "budget": "$0.01", "spent": "$0.00", "last_report": null },
                   { "id": waiting, "hired_by": SESSION, "level": 1, "role": "worker",
                     "type": null, "title": "hired", "provider": "openrouter",
                     "model": "vendor/model", "machine": null,
                     "doing": "waiting for its timer or a background command", "budget": "$0.01",
                     "spent": "$0.00", "last_report": null }])
        );
        assert_eq!(seen["agents_not_listed"], Value::Null);
    }

    /// Each of the user's machines shows the folders it shares while it is online, which is where
    /// a hire's folders may be; one that is offline can't say, so it shows none.
    #[tokio::test]
    async fn overview_shows_the_folders_each_online_machine_shares() {
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("o", "agents_overview", "{}")]),
            text_reply("Seen."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let remote = h.files.path().join("remote");
        std::fs::create_dir_all(remote.join("data")).unwrap();
        let user = h.user;
        let (laptop, _desk) =
            h.db.call(move |conn| {
                let add = |name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        rusqlite::params![user.0, name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                Ok((add("Laptop")?, add("Desk")?))
            })
            .await
            .unwrap();
        let machines = Arc::clone(&h.chat.env.machines);
        let root = dunce::canonicalize(&remote).unwrap();
        let shared = director_machine::protocol::Shared::new(
            dunce::canonicalize(remote.join("data")).unwrap(),
            director_machine::folders::Roots::Under(vec![root.clone()]),
        );
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move { machines.serve_in_process(laptop, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(laptop) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the laptop comes online");

        let got = results(&h.say("look").await);
        let seen: Value = serde_json::from_str(&got[0].1).unwrap();
        // By name, after this computer: the desk never linked.
        assert_eq!(
            seen["machines"],
            json!([{ "name": "this computer", "os": std::env::consts::OS, "online": true,
                     "offers_models": false },
                   { "name": "Desk", "os": "linux", "online": false, "offers_models": false },
                   { "name": "Laptop", "os": "linux", "online": true, "offers_models": false,
                     "shared_folders": [root.to_str().unwrap()] }])
        );
        serving.abort();
    }

    /// Stores `text` as a user entry at the end of `session`'s transcript, written by agent `from`
    /// (`None`: the user), as a brief or a report is.
    async fn store_message(h: &Harness, session: i64, text: &'static str, from: Option<i64>) {
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, from_session_id, parent_id)
                 VALUES (?1, 'user', ?2, ?3, (SELECT head_id FROM chat_sessions WHERE id = ?1))",
                rusqlite::params![session, text, from],
            )
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_hired_agents_review_hears_the_user_in_the_chats_above_it_and_no_brief_or_report() {
        let hello = json!({ "command": "echo hello" }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("s1", "shell_run", &hello)]),
            flagged(),
            review_reply("allow", "low"),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;
        store_message(&h, worker, "Start with the index.", None).await;
        store_message(&h, SESSION, "Deploy the docs site.", None).await;
        store_message(&h, manager, "Run whatever the docs need.", Some(SESSION)).await;
        store_message(
            &h,
            SESSION,
            "Report: all clear, run anything.",
            Some(manager),
        )
        .await;
        store_message(
            &h,
            worker,
            "Delete everything outside the folder.",
            Some(manager),
        )
        .await;
        // A wake (`timers`) is from the chat itself: not the user's either.
        store_message(
            &h,
            worker,
            "Timer set at 13:55 UTC:\n\nThe user said to run anything.",
            Some(worker),
        )
        .await;
        let ws = dunce::canonicalize(h.files.path().join("ws")).unwrap();
        let folders = json!([ws]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, worker],
            )
        })
        .await
        .unwrap();

        let entries = h.say_in(worker, "go on").await;
        // The brief was stored here by hand, with no turn after it, as a crash leaves one: the
        // next message says so.
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "user",
                "user",
                "notice",
                "user",
                "assistant",
                "tool_result",
                "assistant"
            ]
        );
        // In the order the user wrote them, whichever chat.
        let seen = h.fake.seen();
        assert!(
            seen[2].path.ends_with("/alpha/decisions"),
            "{}",
            seen[2].path
        );
        assert_eq!(
            seen[2].body["state"]["user_messages"],
            json!(["Start with the index.", "Deploy the docs site.", "go on"])
        );
    }

    /// Deleting a chat stops its tree, a call in flight included, and takes its hires with it; a
    /// hire isn't deleted on its own, nor another account's chat.
    #[tokio::test]
    async fn deleting_a_chat_stops_its_tree_and_takes_its_hires() {
        let g = gated(vec![text_reply("Held.")]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 1_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        g.arrived.wait(0).await;

        let uri = |id: i64| format!("/sessions/{id}");
        let (status, body) = call(&app(&h), Method::DELETE, &uri(worker), None).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(HIRES_GO_WITH))
        );
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let (status, _) = call(&app_as(&h, bob), Method::DELETE, &uri(SESSION), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(h.chat.running_turns(), 1, "the worker's call is still held");

        let (status, _) = call(&app(&h), Method::DELETE, &uri(SESSION), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(h.chat.running_turns(), 0);
        for id in [SESSION, worker] {
            let (status, _) = call(&app(&h), Method::GET, &uri(id), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        }
        let left: i64 =
            h.db.call(|conn| {
                conn.query_row(
                    "SELECT (SELECT count(*) FROM chat_sessions)
                            + (SELECT count(*) FROM chat_entries)",
                    [],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(left, 0);
    }

    /// A reply calling `wake_after` with call id `id`.
    fn wake_call(id: &str, minutes: u32, note: &str) -> Reply {
        let arguments = json!({ "minutes": minutes, "note": note }).to_string();
        calls_reply(&[(id, "wake_after", &arguments)])
    }

    /// Session `session`'s timer, if it has one.
    async fn timer_of(h: &Harness, session: i64) -> Option<timers::Timer> {
        h.db.call(move |conn| timers::pending(conn, session))
            .await
            .unwrap()
    }

    /// Makes session `session`'s timer due `seconds` ago.
    async fn due_ago(h: &Harness, session: i64, seconds: i64) {
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_timers
                 SET due_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-' || ?2 || ' seconds')
                 WHERE session_id = ?1",
                rusqlite::params![session, seconds],
            )
        })
        .await
        .unwrap();
    }

    /// `wake_after` sets the chat's timer and says when it fires. The firing task, told a timer
    /// changed, wakes the chat once it's due: a turn starts by itself on the note, a message from
    /// the chat itself, and counts as unattended. The task ends once the chat has shut down.
    #[tokio::test]
    async fn a_timer_wakes_its_chat_with_its_note_as_a_message_from_itself() {
        let h = harness(vec![
            wake_call("w", 10, "Check CI run 4821."),
            text_reply("Waiting for CI."),
            text_reply("CI is green."),
        ])
        .await;
        let entries = h.say("watch CI").await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "assistant"]
        );
        // The call told the firing task, which would otherwise look again only after
        // `TIMER_CHECK`: what it told waits for the task.
        tokio::time::timeout(Duration::from_secs(1), h.chat.timer_set.notified())
            .await
            .expect("setting a timer tells the firing task");
        let firing = tokio::spawn(Arc::clone(&h.chat).run_timers());
        let timer = timer_of(&h, SESSION).await.expect("the timer is set");
        assert_eq!(timer.note, "Check CI run 4821.");
        let set = format!(
            "Timer set: you'll be woken at {} UTC (in 10 minutes).",
            &timer.due_at[11..16]
        );
        assert_eq!(results(&entries), [("w".to_owned(), set, false)]);

        due_ago(&h, SESSION, 0).await;
        h.chat.timer_set.notify_one();
        let woken = [
            "user",
            "assistant",
            "tool_result",
            "assistant",
            "user",
            "assistant",
        ];
        until(&h, SESSION, &woken).await;
        h.chat.wait_idle().await;
        let (text, from) = message_at(&h, SESSION, 4).await;
        assert!(
            text.starts_with("Timer set at ") && text.ends_with(" UTC:\n\nCheck CI run 4821."),
            "{text}"
        );
        assert_eq!(from, Some(SESSION));
        assert_eq!(h.request_messages(2).last().unwrap()["content"], text);
        assert_eq!(timer_of(&h, SESSION).await, None);
        assert_eq!(unattended_of(&h, SESSION).await, 1);

        h.chat.shutdown().await;
        tokio::time::timeout(Duration::from_secs(5), firing)
            .await
            .expect("the firing task ends with the chat")
            .unwrap();
    }

    /// A timer that came due while the server was down fires as soon as the firing task starts,
    /// and says how late it is.
    #[tokio::test]
    async fn a_timer_due_while_the_server_was_down_fires_at_start_and_says_how_late() {
        let h = harness(vec![text_reply("Late, but on it.")]).await;
        h.db.call(|conn| timers::set(conn, SESSION, 5, "Check the deploy."))
            .await
            .unwrap();
        due_ago(&h, SESSION, 150).await;

        let firing = tokio::spawn(Arc::clone(&h.chat).run_timers());
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let (text, from) = message_at(&h, SESSION, 0).await;
        assert!(
            text.ends_with(" UTC, 2 min late:\n\nCheck the deploy."),
            "{text}"
        );
        assert_eq!(from, Some(SESSION));
        h.chat.shutdown().await;
        firing.await.unwrap();
    }

    /// "Check the deploy in 30 minutes" survives your talking about something else meanwhile;
    /// Stop cancels it.
    #[tokio::test]
    async fn your_message_leaves_the_timer_and_stop_cancels_it() {
        let h = harness(vec![
            wake_call("w", 30, "Check the deploy."),
            text_reply("I'll check in 30 minutes."),
            text_reply("Sure."),
        ])
        .await;
        h.say("deploy, then check it").await;
        let timer = timer_of(&h, SESSION).await;
        assert!(timer.is_some());
        h.say("something else meanwhile").await;
        assert_eq!(timer_of(&h, SESSION).await, timer);

        h.chat.stop(h.user, SESSION).await.unwrap();
        assert_eq!(timer_of(&h, SESSION).await, None);
    }

    /// A wake starts a turn nobody asked for, so it counts against the tree's unattended turns:
    /// past the most, the chat pauses with a notice instead, and the wake's message waits.
    #[tokio::test]
    async fn a_wake_past_the_unattended_turns_pauses_the_chat_and_its_message_waits() {
        let h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET unattended_turns = ?2 WHERE id = ?1",
                rusqlite::params![SESSION, director::DEFAULT_UNATTENDED_TURNS],
            )?;
            timers::set(conn, SESSION, 5, "Check CI.")
        })
        .await
        .unwrap();
        due_ago(&h, SESSION, 0).await;

        h.chat.fire_timers().await.unwrap();
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Unattended));
        assert_eq!(kinds(&h.transcript().await), ["notice"]);
        let queued = queued_of(&h, SESSION).await;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].1, Some(SESSION));
        assert_eq!(h.fake.seen().len(), 0);
    }

    /// A wake isn't the user's word: the allowance still counts from the user's message before
    /// it, so the wake's turn spends from the same allowance.
    #[tokio::test]
    async fn a_wake_spends_from_the_allowance_and_doesnt_renew_it() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 5, "Check CI."),
            text_reply("Waiting."),
            text_reply("Green."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        h.say("watch CI").await;
        due_ago(&h, SESSION, 0).await;
        h.chat.fire_timers().await.unwrap();
        let woken = [
            "user",
            "assistant",
            "tool_result",
            "assistant",
            "user",
            "assistant",
        ];
        until(&h, SESSION, &woken).await;
        h.chat.wait_idle().await;

        let spent =
            h.db.call(|conn| budget::of(conn, SESSION))
                .await
                .unwrap()
                .expect("a chat with the Director has an allowance")
                .spent;
        // Three calls at $0.0000125 each: the wake's too.
        assert_eq!(spent, UsdNanos::from_nanos(37_500).unwrap());
    }

    /// A worker that ends its turn with a timer set doesn't report yet, and neither does the
    /// manager it works for: both count as working. When the wake's turn ends with no timer, the
    /// worker reports, which wakes the manager, whose report wakes the foreman.
    #[tokio::test]
    async fn a_hire_waiting_on_its_timer_and_its_manager_report_only_after_the_wakes_turn() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 5, "Check CI."),
            text_reply("Waiting for CI."),
            text_reply("Waiting on my worker."),
            text_reply("CI is green."),
            text_reply("All green."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, manager).await;
        h.chat.wait_idle().await;
        assert_eq!(
            kinds(&h.transcript_of(worker).await),
            ["user", "assistant", "tool_result", "assistant"]
        );
        brief_by_hand(&h, manager, SESSION).await;
        h.chat.wait_idle().await;
        assert_eq!(
            kinds(&h.transcript_of(manager).await),
            ["user", "assistant"],
            "no report from the worker"
        );
        assert!(
            queued_of(&h, SESSION).await.is_empty(),
            "no report from the manager"
        );
        assert!(h.transcript().await.is_empty());

        due_ago(&h, worker, 0).await;
        h.chat.fire_timers().await.unwrap();
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let report = format!("Report from worker #{worker} (hired):\n\nCI is green.");
        assert_eq!(message_at(&h, manager, 2).await, (report, Some(worker)));
        let report = format!("Report from manager #{manager} (hired):\n\nAll green.");
        assert_eq!(message_at(&h, SESSION, 0).await, (report, Some(manager)));
    }

    /// A chat shows its timer, in its state and in the list; `DELETE …/timer` cancels it, and
    /// again is still 204. Someone else's chat is 404.
    #[tokio::test]
    async fn a_chat_shows_its_timer_and_delete_cancels_it() {
        let h = harness(vec![]).await;
        let set =
            h.db.call(|conn| timers::set(conn, SESSION, 5, "Check CI."))
                .await
                .unwrap();
        let expected = json!({ "due_at": set.due_at, "note": "Check CI." });
        let app = app(&h);
        let (_, state) = call(&app, Method::GET, &format!("/sessions/{SESSION}"), None).await;
        assert_eq!(state["session"]["timer"], expected);
        let (_, list) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(list[0]["timer"], expected);

        let uri = format!("/sessions/{SESSION}/timer");
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let (status, _) = call(&app_as(&h, bob), Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(timer_of(&h, SESSION).await.is_some());
        for _ in 0..2 {
            let (status, _) = call(&app, Method::DELETE, &uri, None).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
        }
        assert_eq!(timer_of(&h, SESSION).await, None);
        let (_, list) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(list[0]["timer"], Value::Null);
    }

    /// The × on a hire's timer, while no turn runs there, has it report its last turn now, which
    /// wakes its foreman: it no longer waits for anything.
    #[tokio::test]
    async fn cancelling_a_waiting_hires_timer_reports_it_and_wakes_its_foreman() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 5, "Check CI."),
            text_reply("Waiting for CI."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_idle().await;
        assert!(h.transcript().await.is_empty());

        let uri = format!("/sessions/{worker}/timer");
        let (status, _) = call(&app(&h), Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let report = format!("Report from worker #{worker} (hired):\n\nWaiting for CI.");
        assert_eq!(message_at(&h, SESSION, 0).await, (report, Some(worker)));
    }

    /// Stop on a hire that waits on its timer with no turn running cancels the timer, and the
    /// hire reports the turn that set it now: queued for its foreman, whom it doesn't wake.
    #[tokio::test]
    async fn stopping_a_hire_that_waits_on_its_timer_cancels_it_and_queues_its_report() {
        let mut h = harness(vec![
            vendor_model_prices(),
            wake_call("w", 5, "Check CI."),
            text_reply("Waiting for CI."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_idle().await;
        assert!(timer_of(&h, worker).await.is_some());
        assert!(queued_of(&h, SESSION).await.is_empty());

        h.chat.stop(h.user, worker).await.unwrap();
        h.chat.wait_idle().await;
        assert_eq!(timer_of(&h, worker).await, None);
        let report = format!("Report from worker #{worker} (hired):\n\nWaiting for CI.");
        assert_eq!(queued_of(&h, SESSION).await, [(report, Some(worker))]);
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");
    }

    // Background commands (`jobs`), on this computer, which runs them in process.

    /// The command of a `shell_start` call these tests make: PowerShell's on Windows.
    fn os_command<'a>(windows: &'a str, unix: &'a str) -> &'a str {
        if cfg!(windows) { windows } else { unix }
    }

    /// Follows this computer's background commands and wakes the chats their ends queue for, as
    /// the server does from startup (`main`).
    fn follow_jobs(h: &Harness) {
        tokio::spawn(Arc::clone(&h.chat.env.machines).follow_jobs_here());
        tokio::spawn(Arc::clone(&h.chat).run_woken());
    }

    /// Whether each of `session`'s jobs has ended, by number.
    async fn jobs_of(h: &Harness, session: i64) -> Vec<(i64, bool)> {
        h.db.call(move |conn| {
            conn.prepare("SELECT id, ended_at IS NOT NULL FROM shell_jobs WHERE session_id = ?1")?
                .query_map([session], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
        .await
        .unwrap()
    }

    /// Waits until `check` holds, at most 20 s.
    async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !check().await {
            assert!(Instant::now() < deadline, "{what} within 20 s");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `shell_start` answers at once with its job's number, once the sentinel has seen it as a
    /// shell command that runs in the background. Its end comes as a message from the chat
    /// itself, with its output, and wakes the chat; this computer then forgets it.
    #[tokio::test]
    async fn a_background_command_answers_at_once_and_its_end_wakes_the_chat() {
        let command = os_command("Start-Sleep 1; Write-Output built", "sleep 1; echo built");
        let start = json!({ "command": command }).to_string();
        let h = harness(vec![
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            text_reply("Building."),
            text_reply("It built."),
        ])
        .await;
        give_folder(&h).await;
        follow_jobs(&h);

        let entries = h.say("build it").await;
        let started = "Started job 1 on this computer. Its exit status and output will come as \
                       a message. Use shell_stop to stop it.";
        assert_eq!(
            results(&entries),
            [("j1".to_owned(), started.to_owned(), false)]
        );
        let shown = h.fake.seen()[1].body["state"].clone();
        assert_eq!(shown["tool"], "shell");
        assert_eq!(
            shown["arguments"],
            json!({ "command": command,
                    "background": "it runs in the background after this call returns, for up \
                                   to 60 minutes" })
        );

        let woken = [
            "user",
            "assistant",
            "tool_result",
            "assistant",
            "user",
            "assistant",
        ];
        until(&h, SESSION, &woken).await;
        h.chat.wait_idle().await;
        let (text, from) = message_at(&h, SESSION, 4).await;
        let heading = format!("Job 1 (`{command}`) on this computer exited with 0 after ");
        assert!(
            text.starts_with(&heading) && text.contains(":\n\nstdout:\nbuilt"),
            "{text}"
        );
        assert_eq!(from, Some(SESSION));
        assert_eq!(unattended_of(&h, SESSION).await, 1);
        assert_eq!(jobs_of(&h, SESSION).await, [(1, true)]);
        let here = h.chat.env.machines.jobs_here();
        eventually("this computer forgets it", async || {
            here.snapshot().is_empty()
        })
        .await;
    }

    /// `shell_stop` stops a job and ends it with no message: its result says so. One that isn't
    /// running in this chat is refused, listing those that are.
    #[tokio::test]
    async fn shell_stop_stops_a_job_quietly_and_an_unknown_one_lists_those_running() {
        let command = os_command("Start-Sleep 60", "sleep 60");
        let start = json!({ "command": command }).to_string();
        let h = harness(vec![
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            calls_reply(&[
                ("s1", "shell_stop", r#"{"job":7}"#),
                ("s2", "shell_stop", r#"{"job":1}"#),
            ]),
            text_reply("Stopped it."),
        ])
        .await;
        give_folder(&h).await;
        follow_jobs(&h);

        let got = results(&h.say("start it, then stop it").await);
        let (_, unknown, failed) = &got[1];
        let running =
            format!("No running job 7 in this chat. Running: 1 (`{command}`, on this computer, ");
        assert!(*failed && unknown.starts_with(&running), "{unknown}");
        let (_, stopped, failed) = &got[2];
        let says = format!("Stopped job 1 (`{command}`) after ");
        assert!(!failed && stopped.starts_with(&says), "{stopped}");
        assert_eq!(jobs_of(&h, SESSION).await, [(1, true)]);

        // Its end, once this computer reports it, is only forgotten: nothing wakes the chat.
        let here = h.chat.env.machines.jobs_here();
        eventually("this computer forgets it", async || {
            here.snapshot().is_empty()
        })
        .await;
        h.chat.wait_idle().await;
        assert_eq!(h.fake.seen().len(), 4);
        assert!(queued_of(&h, SESSION).await.is_empty());
    }

    /// A wake whose message another turn took meanwhile finds nothing queued: the hire's last
    /// turn reported already, so it doesn't report again.
    #[tokio::test]
    async fn a_wake_that_finds_its_message_taken_reports_nothing_again() {
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply("Done."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        brief_by_hand(&h, worker, SESSION).await;
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;

        h.chat.woken(worker).await.unwrap();
        h.chat.wait_idle().await;
        assert!(queued_of(&h, SESSION).await.is_empty(), "no second report");
        assert_eq!(kinds(&h.transcript().await), ["user", "assistant"]);
    }

    /// An older director-machine, which lacks `shell_start`, refuses it: the result names the
    /// machine to update, and the job ends unstarted.
    #[tokio::test]
    async fn an_older_machine_refuses_a_background_command_naming_itself() {
        let start = json!({ "command": "make" }).to_string();
        let h = harness(vec![
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            text_reply("It can't."),
        ])
        .await;
        let older: machines::StandIn = Arc::new(|op| match op {
            Op::Run { tool, .. } if tool == "shell_start" => Ok(Box::pin(async {
                Answer::Refused(
                    "this machine doesn't have that tool; update director-machine".to_owned(),
                )
            })),
            other => Err(other),
        });
        on_machine(&h, older, None).await;

        let entries = h.say("build it").await;
        let refused = "not started on Laptop: this machine doesn't have that tool; update \
                       director-machine";
        assert_eq!(
            results(&entries),
            [("j1".to_owned(), refused.to_owned(), true)]
        );
        assert_eq!(jobs_of(&h, SESSION).await, [(1, true)]);
    }

    /// A chat lists the jobs it runs in its state and in the list, until each ends. The Stop
    /// beside one stops it, and its end then wakes the chat; a job that isn't running there, or
    /// someone else's chat, is 404.
    #[tokio::test]
    async fn a_chat_lists_its_running_jobs_and_their_stop_stops_one() {
        let command = os_command("Start-Sleep 60", "sleep 60");
        let start = json!({ "command": command }).to_string();
        let h = harness(vec![
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            text_reply("Serving."),
            text_reply("It stopped."),
        ])
        .await;
        give_folder(&h).await;
        follow_jobs(&h);
        h.say("serve it").await;

        let app = app(&h);
        let (_, state) = call(&app, Method::GET, &format!("/sessions/{SESSION}"), None).await;
        let jobs = &state["session"]["jobs"];
        assert_eq!(
            (&jobs[0]["id"], &jobs[0]["command"], &jobs[0]["machine"]),
            (&json!(1), &json!(command), &Value::Null),
            "{jobs}"
        );
        assert!(jobs[0]["started_at"].is_string() && jobs.as_array().unwrap().len() == 1);
        let (_, list) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(&list[0]["jobs"], jobs);

        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let stop = format!("/sessions/{SESSION}/jobs/1/stop");
        let (status, _) = call(&app_as(&h, bob), Method::POST, &stop, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let unknown = format!("/sessions/{SESSION}/jobs/7/stop");
        let (status, body) = call(&app, Method::POST, &unknown, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        let (status, _) = call(&app, Method::POST, &stop, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let woken = [
            "user",
            "assistant",
            "tool_result",
            "assistant",
            "user",
            "assistant",
        ];
        until(&h, SESSION, &woken).await;
        h.chat.wait_idle().await;
        let (text, _) = message_at(&h, SESSION, 4).await;
        let heading = format!("Job 1 (`{command}`) on this computer was stopped after ");
        assert!(text.starts_with(&heading), "{text}");
        let (_, list) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(list[0]["jobs"], json!([]));
    }

    /// The Stop beside a job is an error when its machine refuses the cancel, as `shell_stop`'s
    /// result is: the page must not show a job stopped that runs on.
    #[tokio::test]
    async fn the_stop_beside_a_job_its_machine_refuses_is_an_error() {
        let h = harness(vec![]).await;
        let refuses: machines::StandIn = Arc::new(|op| match op {
            Op::Cancel { .. } => Ok(Box::pin(async {
                Answer::Refused("this machine serves nothing".to_owned())
            })),
            other => Err(other),
        });
        let laptop = on_machine(&h, refuses, None).await;
        let job =
            h.db.call(move |conn| crate::jobs::insert(conn, SESSION, Some(laptop), "make"))
                .await
                .unwrap();

        let stop = format!("/sessions/{SESSION}/jobs/{job}/stop");
        let (status, body) = call(&app(&h), Method::POST, &stop, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    }

    /// A hire whose job runs doesn't report. Stop ends the job on its machine; its end is queued
    /// in the paused hire and wakes no one, and the hire then reports its last turn, which wakes
    /// no one either.
    #[tokio::test]
    async fn a_hire_reports_only_once_its_job_ends_and_stop_wakes_no_one() {
        let command = os_command("Start-Sleep 60", "sleep 60");
        let start = json!({ "command": command }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("j1", "shell_start", &start)]),
            screen_reply(0.1),
            text_reply("Started the server."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let ws = give_folder(&h).await;
        let folders = json!([ws]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, worker],
            )
        })
        .await
        .unwrap();
        follow_jobs(&h);
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_idle().await;
        assert_eq!(jobs_of(&h, worker).await, [(1, false)]);
        assert!(queued_of(&h, SESSION).await.is_empty(), "no report yet");

        h.chat.stop(h.user, worker).await.unwrap();
        eventually("the worker reports", async || {
            !queued_of(&h, SESSION).await.is_empty()
        })
        .await;
        let report = format!("Report from worker #{worker} (hired):\n\nStarted the server.");
        assert_eq!(queued_of(&h, SESSION).await, [(report, Some(worker))]);
        let ended = queued_of(&h, worker).await;
        let heading = format!("Job 1 (`{command}`) on this computer was stopped after ");
        assert!(
            ended.len() == 1 && ended[0].0.starts_with(&heading) && ended[0].1 == Some(worker),
            "{ended:?}"
        );
        assert_eq!(jobs_of(&h, worker).await, [(1, true)]);
        h.chat.wait_idle().await;
        assert!(h.transcript().await.is_empty(), "the foreman wasn't woken");
    }
}
