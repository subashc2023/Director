//! The Director's chat: a user's conversations (sessions) with the Director agent.
//!
//! `POST /api/sessions/:id/messages` stores the user's message and starts a turn on a background
//! task, then answers at once. The turn is a loop: send the session's conversation to its model,
//! store the reply, run the tool calls it asked for, repeat until it answers in plain text or
//! repeats itself (`chat_store::repeats`). A model call that fails in a way that passes is tried again after
//! a wait, with a notice each time (`retry_wait`). Every step is appended to SQLite as it happens
//! (`chat_store`), so clients just poll and a restart loses nothing but the call in flight. A turn
//! is never resumed after a crash: that would spend money with nobody watching.
//!
//! A tool whose policy is `ask` ends the turn instead: the session stores the call's id
//! (`awaiting_call_id`) and nothing waits in memory. `POST /api/sessions/:id/decision` then
//! resumes the turn at that call (allow) or answers it with an error and ends it (deny; a hire's
//! turn goes on from the error instead); a new message instead answers the waiting calls with "not
//! run" (`chat_store::repair`).
//!
//! A call that runs a command, a cell or a terminal line, with its policy allow, is reviewed first
//! (`sentinel`), and under Autopilot so is any call whose policy asks: it runs, waits for the user
//! as an ask does, or is denied with the reason, which the model sees. Three denials in a row end
//! the turn. `POST /api/sessions/:id/run-anyway` lets a denied call run once: the model
//! is asked to make it again, and the same call then runs without review.
//!
//! Sessions are independent: each has its own transcript, model and tool settings, and at most
//! one running turn. At most `TurnSlots::team` turns of one team run at once, of which at most
//! `TurnSlots::agents` are agents', and `TurnSlots::server` across all teams; a turn beyond them
//! waits for a slot (`Slots`). That bounds what many open tabs can spend, one team can't take
//! every slot, and agents can't take the user's last. Ownership is checked once per
//! request, by the `Mine` a route takes (`owned.rs`): a session that is someone else's is
//! `NotFound`, the same as a missing one.
//!
//! The code is in three areas, each a folder (plans/chat-split.md): `engine` is how a turn runs,
//! `calls` is what a tool call does, and `api` is what a request does. `Chat`, the limits below,
//! `SessionError` (`error.rs`) and the tests' helpers (`test_support.rs`) are shared. A file
//! imports what it uses by name, and an area offers the others only what it marks
//! `pub(in crate::chat)`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Notify, broadcast, watch};

use crate::db::Db;
use crate::files::FileStore;
use crate::inference::Inference;
use crate::machines::Machines;
use crate::poison::exit_on_poison;
use crate::sentinel::Sentinel;

use crate::storage;
use crate::web::Web;

mod api;
mod calls;
mod engine;
mod error;
mod owned;
#[cfg(test)]
mod test_support;
pub use self::api::routes::routes;
use self::engine::finished;
pub use self::engine::finished::Finished;
use self::engine::slots::Slots;
pub use self::engine::summaries::Summarizer;
use self::engine::turns::{TurnState, Turns};
use self::error::SessionError;

/// How long a turn waits to retry a failed model call. A turn has no most of calls or time: it
/// stops when it repeats itself (`chat_store::repeats`), and money guards the rest (`pool`).
#[derive(Clone, Copy, Debug)]
struct TurnLimits {
    /// Model calls in one turn that got a reply: only a test sets a most, to keep a fake's script
    /// in order.
    model_calls: Option<usize>,
    /// The longest a harness worker's turn runs (`harness_turn`): its steps are the CLI's own,
    /// which Director doesn't see to tell a loop by.
    harness_time: Duration,
    /// The wait before the first retry of a failed model call; each later one doubles
    /// (`retry_wait`).
    first_retry_wait: Duration,
}

/// A harness turn's 2 hours bound what a CLI nobody watches can do. Retries wait 2, 4, then 8 s,
/// as pi's.
const TURN_LIMITS: TurnLimits = TurnLimits {
    model_calls: None,
    harness_time: Duration::from_secs(2 * 60 * 60),
    first_retry_wait: Duration::from_secs(2),
};
/// The calls a ticket's agents may have in flight at once to one machine's model server: its
/// other lanes are the user's own chats', which never wait for them.
const TICKET_LANES: usize = 1;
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
/// Why a hire can't be starred, put on Autopilot or deleted by itself. It can be archived.
const HIRES_GO_WITH: &str = "a hired agent goes with the chat that hired it";
/// Why a hire can't be renamed: its hirer named it, and finds it by that name.
const HIRE_KEEPS_ITS_TITLE: &str = "a hired agent keeps the title its hirer gave it";
/// Why a chat in a personal team can't be shared: nobody else may use that team.
const NOT_SHARED_FROM_PERSONAL: &str = "share a chat from a team, not your personal one";
/// How long `Chat::delete` waits for the turns of a chat's tree to end once it stops them.
const DELETE_WAIT: Duration = Duration::from_secs(10);
/// Tool calls run from one model reply; the rest get a "not run" result.
const MAX_TOOL_CALLS_PER_REPLY: usize = 64;
/// The result of a call the user denied.
const DENIED_BY_USER: &str = "Denied by the user.";
/// How many turns run at once; another waits for a slot (`Slots`). The operator sets them
/// (`DIRECTOR_MAX_TURNS`, `DIRECTOR_TEAM_TURNS`, `DIRECTOR_AGENT_TURNS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnSlots {
    /// Across all teams.
    pub server: usize,
    /// Of one team.
    pub team: usize,
    /// Of those, turns an agent's message started (`Start::Woken`): fewer than a team's, so the
    /// user's own never waits behind agents (`plans/foreman.md`, question 4).
    pub agents: usize,
}

impl TurnSlots {
    pub const DEFAULT: TurnSlots = TurnSlots {
        server: 16,
        team: 4,
        agents: 3,
    };
}
/// Longest user message, in characters. The web UI's textarea `maxLength` mirrors it.
pub const MAX_USER_CHARS: usize = 20_000;
/// How long `shutdown` lets stopped turns end before aborting them. A model call is cut at once;
/// a tool call runs to its end.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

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
/// so a change of the system clock delays a timer by at most this. The schedules' task
/// (`Chat::run_schedules`) too.
pub(in crate::chat) const TIMER_CHECK: Duration = Duration::from_secs(60);

/// The sessions' turns. One lock guards all turn state, so "is this session busy" and claiming it
/// are one atomic step, and the lock is never held across an await.
pub struct Chat {
    db: Db,
    inference: Arc<Inference>,
    /// The bytes of the files users attach (`files`).
    files: Arc<FileStore>,
    env: ToolEnv,
    /// What an account's chats may hold: nothing new starts past it, and a turn stops at its
    /// next model call.
    storage: storage::Limits,
    turns: Mutex<Turns>,
    /// Sent when a turn starts or ends and when chats pause without one (`list_changed`): the
    /// session list streams read the list again (`SessionsFollow`).
    list_changed: watch::Sender<()>,
    /// Set once `shutdown` has stopped every turn: the session list streams end.
    closed: watch::Sender<bool>,
    /// Told when a chat the user started finishes its work (`finished`).
    finished: broadcast::Sender<Finished>,
    /// Events streams of either kind open now (`OpenStream`), for the `load` line.
    streams: Arc<AtomicUsize>,
    /// Told when a timer is set, or a wiki page written that one may wait on
    /// (`timers::page_written`), so the firing task (`run_timers`) looks at the timers again
    /// before it would have. Shared with the wiki's routes (`timer_nudge`).
    timer_set: Arc<Notify>,
    /// Told when a schedule is saved, so the schedules' task (`run_schedules`) looks again.
    schedules_changed: Notify,
    /// Told when a ticket is added, dropped or ends, so the tickets' task (`run_tickets`) looks
    /// again.
    tickets_changed: Notify,
    /// Per machine, the lanes of its model server a ticket's calls may take
    /// (`TICKET_LANES`): the rest are kept for the user's own chats (`plans/work-queue.md`, 5).
    ticket_lanes: Mutex<HashMap<i64, Arc<tokio::sync::Semaphore>>>,
    /// The schedules whose run is starting now, by the loop or Run now: one at a time.
    starting: Mutex<HashSet<i64>>,
    /// Told when a user message is stored, so the summarizer (`run_summaries`) looks again.
    summaries_wake: Notify,
    /// Told when memory's settings change, so its worker (`run_memory`) looks again.
    memory_wake: Notify,
}

/// What the tools and the turn loop need besides the database and the model.
struct ToolEnv {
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
}

/// What `GET /api/sessions/:id/export` lines are: version 2, whose user entries list their files
/// (`FileInfo`, without their bytes).
const EXPORT_FORMAT: u32 = 2;

impl Chat {
    /// `slots`: how many turns run at once, each at least 1.
    pub fn new(
        db: Db,
        inference: Arc<Inference>,
        machines: Arc<Machines>,
        files: Arc<FileStore>,
        slots: TurnSlots,
        storage: storage::Limits,
    ) -> Self {
        Self {
            db,
            files,
            storage,
            env: ToolEnv {
                machines,
                sentinel: Sentinel::new(Arc::clone(&inference)),
                limits: TURN_LIMITS,
                slots: Slots::new(slots),
                web: Web::new(),
            },
            inference,
            turns: Mutex::new(Turns::default()),
            list_changed: watch::channel(()).0,
            closed: watch::channel(false).0,
            finished: broadcast::channel(finished::FINISHED_BACKLOG).0,
            streams: Arc::default(),
            timer_set: Arc::new(Notify::new()),
            schedules_changed: Notify::new(),
            tickets_changed: Notify::new(),
            ticket_lanes: Mutex::default(),
            starting: Mutex::default(),
            summaries_wake: Notify::new(),
            memory_wake: Notify::new(),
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

    /// What an account's chats and an org's wiki may hold on this server.
    pub fn storage_limits(&self) -> storage::Limits {
        self.storage
    }

    /// The firing task's nudge (`timer_set`), for the wiki's routes: a person's write may wake a
    /// chat that waits on the page.
    pub fn timer_nudge(&self) -> Arc<Notify> {
        Arc::clone(&self.timer_set)
    }

    /// Events streams of either kind open now.
    pub fn streams_open(&self) -> usize {
        self.streams.load(Ordering::Relaxed)
    }

    /// The same, with the sentinel's reviews off (`Sentinel::turn_off`).
    pub fn with_review_off(mut self) -> Self {
        self.env.sentinel.turn_off();
        self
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

    fn lock(&self) -> std::sync::MutexGuard<'_, Turns> {
        self.turns
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the chat turn lock"))
    }

    /// Told when a session's `running` or `paused` may have changed, and when the server stops:
    /// for the notifications sweep (`Notifier::run_sweeps`).
    pub fn watch_list(&self) -> (watch::Receiver<()>, watch::Receiver<bool>) {
        (self.list_changed.subscribe(), self.closed.subscribe())
    }

    /// Tells the session list streams that a session's `running` or `paused` may have changed.
    fn list_changed(&self) {
        self.list_changed.send_replace(());
    }
}

/// The longest a test waits for turns to end: a turn that never ends fails the test instead of
/// hanging the run. The whole suite takes about 10 s.
#[cfg(test)]
const TEST_TURN_LIMIT: Duration = Duration::from_secs(60);

#[cfg(test)]
mod tests {
    use super::*;

    /// The manual's limits page (`director/limits`) states the turn limits and the retries as
    /// they are, so a model can tell the user why a turn stopped or waited.
    #[test]
    fn the_manual_states_the_turn_limits_and_the_retries() {
        let page = include_str!("../../../docs/manual/limits.md");
        let first = TURN_LIMITS.first_retry_wait.as_secs();
        for says in [
            format!("the same calls {} times", crate::chat_store::REPEATS),
            format!("at most {MODEL_ATTEMPTS} tries"),
            format!("waiting {first}, {}, then {} seconds", first * 2, first * 4),
            format!("up to {} seconds", MAX_RETRY_WAIT.as_secs()),
        ] {
            assert!(page.contains(&says), "director/limits doesn't say {says:?}");
        }
        // Three waits: one before each retry.
        assert_eq!(MODEL_ATTEMPTS, 4);
    }

    /// The full paths a `use` names: `a::{b, c::d}` is `a::b` and `a::c::d`.
    fn paths(tree: &str, prefix: &str, out: &mut Vec<String>) {
        let Some(open) = tree.find('{') else {
            if !tree.is_empty() {
                out.push(format!("{prefix}{tree}"));
            }
            return;
        };
        let prefix = format!("{prefix}{}", &tree[..open]);
        let inner = &tree[open + 1..tree.rfind('}').unwrap()];
        let (mut depth, mut from) = (0, 0);
        for (at, c) in inner.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    paths(&inner[from..at], &prefix, out);
                    from = at + 1;
                }
                _ => {}
            }
        }
        paths(&inner[from..], &prefix, out);
    }

    /// The module's own shape (plans/chat-split.md). Every file names what it imports: no
    /// wildcard outside a `mod tests`. `engine` and `calls` name nothing of `api`, and `engine`
    /// names `calls` only where `engine.rs` says it does. A method of `Chat` needs no import, so
    /// this can't see `cancel_jobs` or `Chat::update`: the areas' docs name those two.
    #[test]
    fn chat_files_name_their_imports_and_the_areas_point_one_way() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![src.join("chat.rs")];
        let mut folders = vec![src.join("chat")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    files.push(path);
                }
            }
        }
        assert!(files.len() > 25, "found only {} chat files", files.len());
        // An import, wherever it starts: `use`, then a path. "use the folder;" in a string isn't.
        let import =
            regex::Regex::new(r"\buse\s+([A-Za-z_]\w*(?:::[^;]*|\s+as\s+\w+)?)\s*;").unwrap();
        let names_api = regex::Regex::new(r"\b(?:chat|super)::api\b").unwrap();
        let names_calls = regex::Regex::new(r"\b(?:chat|super)::calls\b").unwrap();
        let mut engine_names_calls = Vec::new();
        for path in &files {
            let text = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            // A file's tests may take the file's own names whole (`use super::*`), and they
            // drive the engine and the tool calls through the API.
            let code = text.split("\n#[cfg(test)]\nmod tests {").next().unwrap();
            let code: Vec<&str> = code.lines().map(str::trim).collect();
            let code = code.into_iter().filter(|line| !line.starts_with("//"));
            let code = code.collect::<Vec<_>>().join("\n");
            let inside = path.strip_prefix(&src).unwrap().components();
            let inside: Vec<_> = inside
                .map(|part| part.as_os_str().to_string_lossy())
                .collect();
            let file = inside.join("/");
            // `chat/engine/turn.rs` and anything below `chat/engine/` are the engine's.
            let within = path.strip_prefix(src.join("chat")).ok();
            let area = within
                .filter(|within| within.components().count() > 1)
                .and_then(|within| within.components().next())
                .map_or("", |area| area.as_os_str().to_str().unwrap());
            // What the file names: its imports, as full paths, then any path written in place.
            let mut named = Vec::new();
            for found in import.captures_iter(&code) {
                let tree: String = found[1].split_whitespace().collect();
                paths(&tree, "", &mut named);
            }
            assert!(
                !named.iter().any(|path| path.ends_with('*')),
                "{file} has a wildcard import"
            );
            named.extend(import.replace_all(&code, "").lines().map(str::to_owned));
            for path in &named {
                if matches!(area, "engine" | "calls") {
                    assert!(!names_api.is_match(path), "{file} names api: {path}");
                }
                if area == "engine" && names_calls.is_match(path) {
                    engine_names_calls.push(format!("{file}: {path}"));
                }
            }
        }
        engine_names_calls.sort();
        assert_eq!(
            engine_names_calls,
            [
                "chat/engine/turn.rs: crate::chat::calls::tool_calls::answer_pending",
                "chat/engine/turn_call.rs: crate::chat::calls::fanout",
            ],
            "the engine names calls somewhere new: say so in engine.rs"
        );
    }
}
