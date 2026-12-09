//! Chat sessions: the API types and the SQL behind them. A session is one conversation with the
//! Director, owned by one user and private to them, run in one of their teams (whose keys pay
//! for it), with its own model and tool settings. Its transcript is the `chat_entries` rows that
//! carry its id (`chat_store`); running turns are `chat`'s business.
//!
//! Every function that takes a `UserId` only sees that user's sessions: another user's session
//! is the same as a missing one.

use std::collections::BTreeMap;

use director_machine::protocol::McpServer;
use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent_types::HiredAs;
use crate::auth::UserId;
use crate::budget::{self, AgentBudget};
use crate::chat_completions::{CallOptions, Effort};
use crate::chat_store::{self, ChatEntry};
use crate::compaction::{self, Compactor, ContextLimits};
use crate::director;
use crate::files::{FileInfo, NewFile};
use crate::jobs::{self, Job};
use crate::ledger::SPEND;
use crate::machines::{self, ModelAccess, OnMachine};
use crate::money::{UsdNanos, money_from_nanos};
use crate::providers::NotReady;
use crate::sentinel::ToolReview;
use crate::teams::{self, Team};
use crate::timers::{self, Timer};
use crate::tools::{self, Policy, ToolSettings};

/// Longest session title before the ellipsis, in characters.
const TITLE_MAX_CHARS: usize = 80;

/// An agent's place in its tree (`chat_sessions.role`, `plans/foreman.md`). The Director is the
/// account's agent that takes its work, and every chat the user starts is a chat with it
/// (`plans/director-chats.md`); managers and workers are hired by agents. A plain chat, with no
/// role, is only a test's now. The Director's id is `foreman`, in the API and the database
/// (`plans/director-rename.md`); text people and models read calls it the Director (`label`).
/// `AgentRole` in TypeScript, where `Role` is a member's role in an org.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "AgentRole")]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Foreman,
    Manager,
    Worker,
}

impl Role {
    /// The name stored in `chat_sessions.role`, as the API writes it.
    fn as_str(self) -> &'static str {
        match self {
            Role::Foreman => "foreman",
            Role::Manager => "manager",
            Role::Worker => "worker",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Role::Foreman, Role::Manager, Role::Worker]
            .into_iter()
            .find(|role| role.as_str() == name)
    }

    /// Its name in text people and models read.
    pub fn label(self) -> &'static str {
        match self {
            Role::Foreman => "director",
            Role::Manager => "manager",
            Role::Worker => "worker",
        }
    }
}

/// The role of a chat the user starts (`plans/unified-director.md`): the Director without
/// folders, its project's manager with them. A change to its folders changes it (`update`).
pub fn top_role(folders: &[String]) -> Role {
    match folders.is_empty() {
        true => Role::Foreman,
        false => Role::Manager,
    }
}

/// Why an agent starts no turn on its own until the user's next message, decision or run anyway
/// in its chat, or a brief from the agent that hired it (`chat_sessions.paused`). A plain chat
/// never pauses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum Paused {
    /// The user stopped it, or an agent above it.
    Stopped,
    /// Its tree ran the turns its account allows since the user's last word in it
    /// (`director::unattended_turns`).
    Unattended,
    /// Its next call didn't fit its budget, or one above it, or had no known price.
    Budget,
}

impl Paused {
    /// The name stored in `chat_sessions.paused`, as the API writes it.
    fn as_str(self) -> &'static str {
        match self {
            Paused::Stopped => "stopped",
            Paused::Unattended => "unattended",
            Paused::Budget => "budget",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Paused::Stopped, Paused::Unattended, Paused::Budget]
            .into_iter()
            .find(|paused| paused.as_str() == name)
    }
}

/// An agent, as a budget, a brief or a report names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct AgentRef {
    pub id: i64,
    pub title: String,
    pub role: Role,
}

/// "worker #12 (Fix the login form)".
impl std::fmt::Display for AgentRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} #{} ({})", self.role.label(), self.id, self.title)
    }
}

/// The agent a row's `id`, `title` and `role` columns name. The row must be an agent's.
pub fn agent_from_row(row: &rusqlite::Row) -> rusqlite::Result<AgentRef> {
    let role = role_from_row(row)?.ok_or_else(|| {
        crate::db::column_error(
            0,
            rusqlite::types::Type::Null,
            "chat_sessions.role: not an agent",
        )
    })?;
    Ok(AgentRef {
        id: row.get("id")?,
        title: row.get("title")?,
        role,
    })
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Session {
    pub id: i64,
    /// The first line of the first message, cut to 80 characters (then "…"), until the message's
    /// label replaces it (`summaries::store`), or the title its user, hirer or schedule gave.
    pub title: String,
    /// For a chat the user starts, `foreman` (a chat with their Director) without folders and
    /// `manager` (its project's) with them (`top_role`); a manager or a worker for an agent one
    /// of them hired. (`null`, a plain chat, is no longer made.)
    pub role: Option<Role>,
    /// What an agent and every agent below it may spend, in nanodollars: a chat with the
    /// Director's between the user's messages (its allowance), a hire's in all. A model call that
    /// could take it, or any budget above it, past this isn't made (`budget`).
    pub budget: Option<UsdNanos>,
    /// The agent that hired a manager or a worker; `null` for a chat the user started.
    pub parent_id: Option<i64>,
    /// The name of the type an agent was hired as (`agent_types`); `null` for a plain chat and
    /// an agent hired before types.
    pub agent_type: Option<String>,
    /// Why an agent starts no turn on its own; `null` when it isn't paused, and on a plain chat.
    pub paused: Option<Paused>,
    /// A model id of the session's provider (`providers::check_model`). A change applies from
    /// the session's next model call.
    pub model: String,
    /// Ids of the toolsets the model isn't offered in this session. Known toolsets only, sorted,
    /// unique. A chat with the Director has only its own here: `history` and `wiki` when it has
    /// no `memory`; the Director's (`GET /api/director`) hide more in every chat.
    pub hidden_toolsets: Vec<String>,
    /// What each tool does when the model calls it: every known tool, unset ones as allow. Empty
    /// for a chat with the Director, which has the Director's (`GET /api/director`).
    pub tool_policies: BTreeMap<String, Policy>,
    /// False for a No memory chat, which never sees other chats or the team wiki (`history` and
    /// `wiki`), whatever the Director's settings say. Chosen when it starts (`NewSession`).
    pub memory: bool,
    /// The id of the tool call a stopped turn waits on for the user's allow or deny. While it is
    /// set, send `POST /api/sessions/:id/decision`. It is set when the turn ends, so a client
    /// that sees `running: false` also sees it.
    pub awaiting_approval: Option<String>,
    /// The agent that holds the decision on `awaiting_approval` now: one above, which may allow,
    /// deny or pass it on (`agents_decide`); `null` while it is the user's. The user may decide
    /// either way.
    pub awaiting_with: Option<i64>,
    /// A `providers` id: where the session's model calls go and whose key pays. A change
    /// applies from the session's next model call.
    pub provider: String,
    /// With provider `machine`: the machine (`GET /api/machines`) whose model server its model
    /// runs on, which needn't be the one its folders are on. `null` for every other provider, and
    /// once that machine was removed: the chat then makes no call until another model is picked.
    pub model_machine_id: Option<i64>,
    /// The thinking level its model calls ask for; `null`: the model's default. A change applies
    /// from the session's next model call.
    pub effort: Option<Effort>,
    /// Most tokens each of its replies may use, thinking included; `null`: 32,768, or less by its
    /// model, and 8,192 where the model's own most isn't known. A reply that reaches it is cut
    /// off. A change applies from the session's next model call.
    pub max_output_tokens: Option<u32>,
    /// The folders its file tools work in, on `machine_id`, as that machine's OS resolved them
    /// when they were set; the first is where relative paths start. Empty: none, and no file
    /// tools. A change applies from the session's next model call.
    pub folders: Vec<String>,
    /// The machine (`GET /api/machines`) its folders are on; `null`: this computer, the
    /// daemon's own disk.
    pub machine_id: Option<i64>,
    /// The team (`GET /api/orgs`) whose keys pay for its model calls. A chat whose account may no
    /// longer use it makes none until it moves to another team.
    pub team_id: i64,
    /// Starred, a chat nobody hired: `GET /api/sessions` lists it first.
    pub starred: bool,
    /// Archived by the user, a chat they started or any agent: it and what is below it were
    /// stopped, and a chat they started is listed last. It comes back on Unarchive, the user's next
    /// word in it or anywhere below it, and, for an agent, a brief from the agent that hired it.
    pub archived: bool,
    /// Whether the sentinel decides the calls this chat's tree would ask the user about (a tool
    /// whose policy is ask), instead of the user. Set on a chat nobody hired; a hire shows its
    /// chat's.
    pub autopilot: bool,
    /// The schedule (`GET /api/schedules`) whose run this chat is; `null` for any other chat and
    /// once that schedule is deleted.
    pub schedule_id: Option<i64>,
    /// Shared with its team, which reads it and its hires (`plans/chat-sharing.md`): set on a
    /// chat nobody hired only, by its owner (`SessionUpdate::shared`).
    pub shared: bool,
    /// The name of the account that shared it, when it is someone else's: the reader may only
    /// read it, and isn't shown its tool settings (`hidden_toolsets` and `tool_policies` are
    /// empty). `null` for the reader's own.
    pub shared_by: Option<String>,
    /// Whether a turn is running in this session.
    pub running: bool,
    /// The timer it set (`wake_after`), until it fires or is cancelled (`DELETE
    /// /api/sessions/:id/timer`, or Stop).
    pub timer: Option<Timer>,
    /// The background commands it runs (`shell_start`), oldest first, until each ends: then its
    /// end comes as a message. `POST /api/sessions/:id/jobs/:job/stop` stops one.
    pub jobs: Vec<Job>,
    /// UTC, RFC 3339 with milliseconds, like every timestamp in the API.
    pub created_at: String,
    /// When the newest message arrived or the settings last changed.
    pub updated_at: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct SessionState {
    pub session: Session,
    /// Entries after the requested id, oldest first (see `GET /api/sessions/:id`).
    pub entries: Vec<ChatEntry>,
    /// Without an `after`: whether the transcript has older entries than these, which a chat
    /// past `chat_store::PAGE_LIMIT` entries leaves out. With one, false: the caller has them.
    pub has_older: bool,
    /// The sentinel's review of the call in `awaiting_approval`, when its review is what left it
    /// to the user.
    pub awaiting_review: Option<ToolReview>,
    /// Messages sent while a turn ran, oldest first: waiting for its next step, or, after a turn
    /// that ended without taking them (Stop, a limit, an error, an approval), for the next
    /// message, which stores them first.
    pub queued: Vec<QueuedMessage>,
    /// Labels of the session's long user messages, by entry id (`summaries`). A message missing
    /// here shows its first words. A `BTreeMap`, so the same labels serialize the same: the
    /// events stream sends `state` again only when its JSON changes.
    pub summaries: BTreeMap<i64, String>,
}

/// A message sent while the session's turn ran (`POST /api/sessions/:id/messages`), not stored
/// in the transcript yet: it waits in `chat_queue` (`chat_store::queue`), across restarts too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct QueuedMessage {
    /// What `DELETE /api/sessions/:id/queue/:id` takes; not an entry's id.
    pub id: i64,
    /// May be empty when it has files.
    pub text: String,
    /// The agent that wrote it, a brief or a report; `null` for the user's own.
    pub from: Option<i64>,
    /// Its files, in the order attached; a turn stores them with it.
    pub files: Vec<FileInfo>,
}

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct NewSession {
    /// The first message: at most 20,000 characters, not blank unless it has files.
    pub text: String,
    /// The first message's files, as `NewChatMessage::files`.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<NewFile>>")]
    pub files: Vec<NewFile>,
    /// Defaults to the daemon's `DIRECTOR_MODEL` on OpenRouter; required on any other provider.
    pub model: Option<String>,
    /// False: a No memory chat (`Session::memory`). Left out: true. Its tools are otherwise the
    /// Director's (`GET /api/director`).
    #[serde(default = "with_memory")]
    #[ts(optional, as = "Option<bool>")]
    pub memory: bool,
    /// Defaults to `providers::DEFAULT_PROVIDER`.
    pub provider: Option<String>,
    /// Required with provider `machine`, and only then: one of the caller's machines, whose model
    /// server runs the model.
    #[ts(optional = nullable)]
    pub model_machine_id: Option<i64>,
    /// `null` or left out: the model's default.
    #[ts(optional = nullable)]
    pub effort: Option<Effort>,
    /// At least 1; `null` or left out: the default, from the model (`Session`).
    #[ts(optional = nullable)]
    pub max_output_tokens: Option<u32>,
    /// The folders to work in, as for `SessionUpdate::folders`; left out: none.
    #[ts(optional)]
    pub folders: Option<Vec<String>>,
    /// The machine `folders` are on, one of the caller's; `null` or left out: this computer.
    #[ts(optional = nullable)]
    pub machine_id: Option<i64>,
    /// The team whose keys pay, one the caller may use; `null` or left out: their personal team.
    #[ts(optional = nullable)]
    pub team_id: Option<i64>,
    /// `Session::autopilot`. Left out: false.
    #[serde(default)]
    #[ts(optional, as = "Option<bool>")]
    pub autopilot: bool,
}

/// `NewSession::memory` left out.
fn with_memory() -> bool {
    true
}

/// What a new session starts with when `NewSession` leaves a field out.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct SessionDefaults {
    /// The daemon's `DIRECTOR_MODEL`.
    pub model: String,
    /// A `providers` id.
    pub provider: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct NewSessionReply {
    pub session: Session,
    /// The stored first message; its turn is running.
    pub entry: ChatEntry,
}

/// Fields left out stay as they are.
#[derive(Default, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct SessionUpdate {
    pub model: Option<String>,
    /// Replaces the list of hidden toolsets. A hire's only: 400 for a chat with the Director,
    /// whose are the Director's (`PATCH /api/director`).
    pub hidden_toolsets: Option<Vec<String>>,
    /// Merged into the session's policies: tools left out keep theirs. A hire's only, as
    /// `hidden_toolsets`.
    pub tool_policies: Option<BTreeMap<String, Policy>>,
    pub provider: Option<String>,
    /// Left out: unchanged, and cleared when `provider` moves the session off `machine`. Moving
    /// it onto `machine` needs one of the caller's machines here; another provider takes `null`.
    #[serde(default, with = "present")]
    #[ts(optional, as = "Option<Option<i64>>")]
    pub model_machine_id: Option<Option<i64>>,
    /// Left out: unchanged. `null`: the model's default. The daemon doesn't check that the model
    /// takes the level: a model call it can't take fails with the provider's message (OpenRouter
    /// uses the nearest level the model has).
    #[serde(default, with = "present")]
    #[ts(optional, as = "Option<Option<Effort>>")]
    pub effort: Option<Option<Effort>>,
    /// Left out: unchanged. `null`: the default, from the model. At least 1; the daemon doesn't check it
    /// against the model's own limit, so a model call it's too large for fails with the
    /// provider's message.
    #[serde(default, with = "present")]
    #[ts(optional, as = "Option<Option<u32>>")]
    pub max_output_tokens: Option<Option<u32>>,
    /// Replaces the session's folders; `[]` removes them all. At most 16 existing local folders
    /// on the session's machine (or the `machine_id` this update sets), each stored as that
    /// machine's OS resolves it. Refused: a relative path, a network share or device path, a
    /// filesystem root, the same folder twice, one inside another, and the data directory of the
    /// program serving them, anything inside it or anything holding it. 503 while the machine is
    /// offline.
    #[ts(optional)]
    pub folders: Option<Vec<String>>,
    /// Left out: unchanged. Moves the session's folders to one of the caller's machines, or with
    /// `null` to this computer; without `folders` in the same update, the session then has none.
    #[serde(default, with = "present")]
    #[ts(optional, as = "Option<Option<i64>>")]
    pub machine_id: Option<Option<i64>>,
    /// Left out: unchanged. Moves the session to another team the caller may use, whose keys pay
    /// from its next model call; what it spent so far stays with the team that paid. The Director's
    /// agents move with it; a manager or a worker can't move on its own.
    #[ts(optional)]
    pub team_id: Option<i64>,
    /// Left out: unchanged. A chat's new allowance per message, or a hire's new budget: more than
    /// 0, in nanodollars.
    #[ts(optional)]
    pub budget: Option<UsdNanos>,
    /// Left out: unchanged. Stars or unstars a chat nobody hired; 400 for a hire, which goes with
    /// the chat that hired it.
    #[ts(optional)]
    pub starred: Option<bool>,
    /// Left out: unchanged. Archives a chat or an agent, stopping it and everything below it as
    /// `stop` does, or brings it back.
    #[ts(optional)]
    pub archived: Option<bool>,
    /// Left out: unchanged. Turns `Session::autopilot` on or off for a chat nobody hired and its
    /// whole tree; 400 for a hire. Applies to the calls of each agent's next reply (a CLI
    /// worker's next turn): a call already waiting stays with whoever holds it.
    #[ts(optional)]
    pub autopilot: Option<bool>,
    /// Left out: unchanged. Renames a chat nobody hired, without moving it in time
    /// (`check_title`); 400 for a hire, which keeps the title its hirer gave it.
    #[ts(optional)]
    pub title: Option<String>,
    /// Left out: unchanged. Shares a chat nobody hired with its team, or stops sharing it,
    /// without moving it in time (`Session::shared`); 400 for a hire, and for a chat in a
    /// personal team. With `team_id`, it is shared with the team it moves to; a move alone ends
    /// it.
    #[ts(optional)]
    pub shared: Option<bool>,
}

/// A field whose `null` isn't the same as leaving it out: `Some(None)` for `null`, `None` (by
/// `default`) when it's left out. A `with` module, not `deserialize_with`, because ts-rs reads
/// `with` (and then wants the `ts(as)` type).
mod present {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct SessionContext {
    pub model: String,
    /// Estimates (characters / 4) of what the next model call sends.
    pub system_prompt_tokens: u32,
    pub tool_tokens: u32,
    /// The conversation: the next call's size as compaction estimates it
    /// (`chat_store::context_estimate`, which goes by the newest reported call), less the two
    /// estimates above (never below 0).
    pub message_tokens: u32,
    /// The model's context window, in tokens: as its provider lists it, else
    /// `compaction::UNKNOWN_WINDOW`.
    pub window_tokens: u32,
    /// Whether the provider listed the window; false: it is assumed.
    pub window_known: bool,
    /// The size at which the next call compacts the conversation first
    /// (`compaction::ContextLimits::compact_at`, by the account's limits).
    pub compact_at_tokens: u32,
    /// The sizes at which the chat is warned that its context is filling up, each once, lowest
    /// first (`compaction::ContextLimits::levels`); empty when it compacts before the first.
    pub warn_at_tokens: Vec<u32>,
    /// Output tokens each call may use: the session's reply limit.
    pub output_reserve_tokens: u32,
    /// The newest model call's reported tokens, if it reported them.
    pub last_call: Option<CallTokens>,
    pub spend: SessionSpend,
    /// The session's model calls, newest first, at most `MAX_LISTED_CALLS`; `spend.model_calls`
    /// counts them all.
    pub calls: Vec<ModelCall>,
    /// An agent's budget and what is left of it; `null` for a plain chat.
    pub agent: Option<AgentBudget>,
}

/// Most calls `SessionContext::calls` lists.
const MAX_LISTED_CALLS: u32 = 200;

/// One model call: an assistant entry and what it reported.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ModelCall {
    /// The assistant entry's id.
    pub id: i64,
    pub created_at: String,
    /// The model that answered, as the endpoint reported it.
    pub model: String,
    /// The provider the call went to (a `providers` id).
    pub provider: String,
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    /// Prompt tokens read from the provider's prompt cache.
    pub cached_tokens: Option<u32>,
    /// Prompt tokens written to the cache (models with explicit caching only).
    pub cache_write_tokens: Option<u32>,
    /// Total cost, BYOK charge included; None when not reported.
    pub cost: Option<UsdNanos>,
    /// Names of the tools this call asked to run, in order; empty when it only replied.
    pub tools: Vec<String>,
    /// A compaction's call (`ChatEntry::Compaction`): it wrote a summary, not a reply.
    pub summary: bool,
}

#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct CallTokens {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
}

#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct SessionSpend {
    /// Sum of the calls that reported a cost, BYOK charges included. The sentinel's reviews of
    /// the chat's tool calls count here and in the two call counts; the token counts are the
    /// chat's own calls'.
    pub total: UsdNanos,
    pub model_calls: u32,
    pub unpriced_calls: u32,
    /// Total prompt tokens, cached ones included.
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    /// Prompt tokens served from the provider's cache; calls that didn't report it count as 0.
    pub cached_tokens: u32,
}

/// What a turn needs to know about its session before each model call.
pub struct Settings {
    pub model: String,
    /// The tools its calls are offered and their policies: for a chat with the Director, the
    /// Director's (`director::tools`) with its own hidden toolsets added.
    pub tools: ToolSettings,
    pub provider: String,
    pub options: CallOptions,
    /// The session's folders, as stored; empty when it has none.
    pub folders: Vec<String>,
    /// The machine they are on; `None`: this computer.
    pub machine: Option<OnMachine>,
    /// The MCP servers that machine last reported (`machines::mcp_servers`), whose tools the
    /// session is offered; none on this computer.
    pub mcp: Vec<McpServer>,
    /// The machine its model runs on: `Ok(Some)` for provider `machine` while the chat may use it
    /// (`machines::model_access`); `Ok(None)` for another provider, or once it was removed;
    /// `Err(NoMachine | NotShared)` when it names one the chat may not use now.
    pub model_machine: Result<Option<OnMachine>, NotReady>,
    /// Whose keys pay for its calls (`team`); `None` when its account is no longer in its team.
    pub team: Option<Team>,
    /// Whether its account is the operator, the one account this computer may serve
    /// (`teams::is_operator`); on a server with a public URL it serves nobody (`Machines`).
    pub this_computer: bool,
    /// `None`: a plain chat.
    pub role: Option<Role>,
    /// An agent's budget, which each model call is checked against (`budget`); `None` for a
    /// plain chat.
    pub budget: Option<UsdNanos>,
    /// The account it belongs to; `None` for a session no account owns.
    pub user: Option<UserId>,
    /// The agent that hired it, for a manager or a worker.
    pub parent: Option<i64>,
    /// A hired agent's type as it was at the hire; `None` for one hired before types.
    pub agent_type: Option<HiredAs>,
    /// When it is warned that its context is filling up, and when it compacts by itself: its
    /// account's (`director::context_limits`), or the defaults for a session no account owns.
    pub context: ContextLimits,
    /// How it compacts: its account's (`director::compactor`), or from the cache.
    pub compactor: Compactor,
    /// Its tree's `Session::autopilot`: a call whose policy asks goes to the sentinel, not to
    /// the user.
    pub autopilot: bool,
    /// The user's rules for every agent in its tree, as the root holds them (`set_rules`), which
    /// its system prompt tells word for word; `None` when the user set none.
    pub rules: Option<String>,
    /// Its scratch folder's name on its machine (`director_machine::scratch`): this server's
    /// random id (`this_server`) and the session's, which its file tools, commands and Python
    /// are sent (`Op::Run`'s `scratch`).
    pub scratch: Option<String>,
    /// The team wiki's pages it follows, by path (`follow`), which its system prompt tells.
    pub pages: Vec<String>,
}

/// The context limits of a session owned by `user`.
fn context_limits(conn: &Connection, user: Option<i64>) -> rusqlite::Result<ContextLimits> {
    match user {
        Some(user) => director::context_limits(conn, UserId(user)),
        None => Ok(ContextLimits::DEFAULT),
    }
}

/// A session's columns, its tree's `autopilot` (the root's, as `ROOT` finds it) as
/// `tree_autopilot`, its timer's (`timers`) as `timer_due_at` and `timer_note` (NULL without
/// one), and its running jobs (`jobs`) as `jobs_json`, a JSON array. Also a `RETURNING` clause's,
/// so all but its own columns are subqueries rather than joins.
const COLUMNS: &str = "id, title, role, budget_nanos, parent_id, paused, model, hidden_toolsets, \
                       tool_policies, awaiting_call_id, awaiting_with, provider, model_machine_id, effort, \
                       max_output_tokens, folders, machine_id, team_id, created_at, updated_at, \
                       agent_type, starred_at, archived_at, schedule_id, shared_at, \
                       (WITH RECURSIVE up(id, parent_id) AS ( \
                            SELECT chat_sessions.id, chat_sessions.parent_id \
                            UNION ALL \
                            SELECT s.id, s.parent_id FROM chat_sessions s \
                            JOIN up ON s.id = up.parent_id \
                        ) \
                        SELECT r.autopilot FROM chat_sessions r \
                        WHERE r.id = (SELECT id FROM up WHERE parent_id IS NULL)) \
                           AS tree_autopilot, \
                       (SELECT due_at FROM chat_timers WHERE session_id = chat_sessions.id) \
                           AS timer_due_at, \
                       (SELECT note FROM chat_timers WHERE session_id = chat_sessions.id) \
                           AS timer_note, \
                       (SELECT json_group_array(json_object('id', j.id, 'command', j.command, \
                                                            'machine', m.name, \
                                                            'started_at', j.created_at) \
                                                ORDER BY j.id) \
                        FROM shell_jobs j LEFT JOIN machines m ON m.id = j.machine_id \
                        WHERE j.session_id = chat_sessions.id AND j.ended_at IS NULL) \
                           AS jobs_json";

fn session_from_row(row: &rusqlite::Row) -> rusqlite::Result<Session> {
    let tools = tool_settings_from_row(row)?;
    let role = role_from_row(row)?;
    let parent_id: Option<i64> = row.get("parent_id")?;
    let directors = role.is_some() && parent_id.is_none();
    Ok(Session {
        id: row.get("id")?,
        title: row.get("title")?,
        role,
        budget: money_from_row(row, "budget_nanos")?,
        parent_id,
        agent_type: row
            .get::<_, Option<String>>("agent_type")?
            .map(|json| hired_as_name(&json))
            .transpose()?,
        paused: paused_from_row(row)?,
        model: row.get("model")?,
        tool_policies: match directors {
            true => BTreeMap::new(),
            false => tools.all_policies(),
        },
        memory: !tools::MEMORY_TOOLSETS
            .iter()
            .all(|toolset| tools.is_hidden(toolset)),
        hidden_toolsets: tools.hidden_toolsets,
        awaiting_approval: row.get("awaiting_call_id")?,
        awaiting_with: row.get("awaiting_with")?,
        provider: row.get("provider")?,
        model_machine_id: row.get("model_machine_id")?,
        effort: effort_from_row(row)?,
        max_output_tokens: row.get("max_output_tokens")?,
        folders: folders_from_row(row)?,
        machine_id: row.get("machine_id")?,
        team_id: row.get("team_id")?,
        starred: row.get::<_, Option<String>>("starred_at")?.is_some(),
        archived: row.get::<_, Option<String>>("archived_at")?.is_some(),
        autopilot: row.get("tree_autopilot")?,
        schedule_id: row.get("schedule_id")?,
        shared: row.get::<_, Option<String>>("shared_at")?.is_some(),
        shared_by: None,
        running: false,
        timer: match (row.get("timer_due_at")?, row.get("timer_note")?) {
            (Some(due_at), Some(note)) => Some(Timer { due_at, note }),
            _ => None,
        },
        jobs: parse_json("jobs", &row.get::<_, String>("jobs_json")?)?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

/// The column's CHECK keeps it to `Role`'s names.
fn role_from_row(row: &rusqlite::Row) -> rusqlite::Result<Option<Role>> {
    let name: Option<String> = row.get("role")?;
    name.map(|name| {
        Role::parse(&name).ok_or_else(|| {
            crate::db::column_error(
                0,
                rusqlite::types::Type::Text,
                format!("chat_sessions.role: unknown role {name:?}"),
            )
        })
    })
    .transpose()
}

/// The name of the type a hired agent's `agent_type` column (JSON) holds.
pub(crate) fn hired_as_name(json: &str) -> rusqlite::Result<String> {
    parse_json::<HiredAs>("agent_type", json).map(|hired| hired.name)
}

/// The column's CHECK keeps it to `Paused`'s names.
pub(crate) fn paused_from_row(row: &rusqlite::Row) -> rusqlite::Result<Option<Paused>> {
    let name: Option<String> = row.get("paused")?;
    name.map(|name| {
        Paused::parse(&name).ok_or_else(|| {
            crate::db::column_error(
                0,
                rusqlite::types::Type::Text,
                format!("chat_sessions.paused: unknown reason {name:?}"),
            )
        })
    })
    .transpose()
}

/// An amount of money stored as nanodollars in `column`, which this build only writes in range.
fn money_from_row(row: &rusqlite::Row, column: &str) -> rusqlite::Result<Option<UsdNanos>> {
    let nanos: Option<i64> = row.get(column)?;
    nanos.map(money_from_nanos).transpose()
}

/// The column's CHECK keeps it to `Effort`'s names.
fn effort_from_row(row: &rusqlite::Row) -> rusqlite::Result<Option<Effort>> {
    let name: Option<String> = row.get("effort")?;
    name.map(|name| {
        Effort::parse(&name).ok_or_else(|| {
            crate::db::column_error(
                0,
                rusqlite::types::Type::Text,
                format!("chat_sessions.effort: unknown level {name:?}"),
            )
        })
    })
    .transpose()
}

fn tool_settings_from_row(row: &rusqlite::Row) -> rusqlite::Result<ToolSettings> {
    let hidden: String = row.get("hidden_toolsets")?;
    let policies: String = row.get("tool_policies")?;
    Ok(ToolSettings {
        hidden_toolsets: parse_json("hidden_toolsets", &hidden)?,
        tool_policies: parse_json("tool_policies", &policies)?,
    })
}

/// A row's `folders`, as stored.
pub(crate) fn folders_from_row(row: &rusqlite::Row) -> rusqlite::Result<Vec<String>> {
    let folders: String = row.get("folders")?;
    parse_json("folders", &folders)
}

/// A stored value that can't be what this build wrote: a bug or a hand-edited database.
fn parse_json<T: DeserializeOwned>(column: &str, json: &str) -> rusqlite::Result<T> {
    serde_json::from_str(json).map_err(|err| {
        crate::db::column_error(
            0,
            rusqlite::types::Type::Text,
            format!("chat_sessions.{column}: {err}"),
        )
    })
}

/// A list column's value: the hidden toolsets, or the folders.
pub fn list_json(items: &[String]) -> String {
    serde_json::to_string(items).expect("strings always serialize")
}

/// The policies as stored: only the ones that aren't their tool's default
/// (`tools::default_policy`).
fn policies_json(policies: &BTreeMap<String, Policy>) -> String {
    let set: BTreeMap<&String, Policy> = policies
        .iter()
        .filter(|(name, policy)| **policy != tools::default_policy(name))
        .map(|(name, policy)| (name, *policy))
        .collect();
    serde_json::to_string(&set).expect("strings always serialize")
}

/// `policies` as a JSON merge patch (RFC 7396) for the stored object: a tool's default
/// (`tools::default_policy`) removes its entry.
pub fn policies_patch(policies: &BTreeMap<String, Policy>) -> String {
    let patch: BTreeMap<&String, Option<Policy>> = policies
        .iter()
        .map(|(name, policy)| {
            (
                name,
                (*policy != tools::default_policy(name)).then_some(*policy),
            )
        })
        .collect();
    serde_json::to_string(&patch).expect("strings always serialize")
}

/// The title of a session that starts with `text`: its first non-blank line, trimmed, cut to
/// 80 characters with "…" after the cut. (A first message of files alone is titled by its first
/// file's name instead.)
pub fn title_from(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    match line.char_indices().nth(TITLE_MAX_CHARS) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line.to_owned(),
    }
}

/// A title typed for a chat, trimmed: one line of 1 to `TITLE_MAX_CHARS` characters. The error
/// is a message for the client.
pub fn check_title(title: &str) -> Result<String, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("the title is blank".into());
    }
    if title.chars().any(char::is_control) {
        return Err("the title must be one line of text".into());
    }
    if title.chars().count() > TITLE_MAX_CHARS {
        return Err(format!("the title is at most {TITLE_MAX_CHARS} characters"));
    }
    Ok(title.to_owned())
}

/// Renames `user`'s session `id` to `title` (`check_title`), leaving `updated_at`, and so the
/// chat's place in the list, as it was.
pub fn rename(conn: &Connection, user: UserId, id: i64, title: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET title = ?3 WHERE id = ?1 AND user_id = ?2",
        params![id, user.0, title],
    )?;
    Ok(())
}

/// Who a new session belongs to: its account, and the team (one of the account's) whose keys pay
/// for it.
#[derive(Clone, Copy, Debug)]
pub struct Owner {
    pub user: UserId,
    pub team: Team,
}

/// Creates `owner`'s session, with no folders, on this computer (`update` sets them). `tools`
/// must come from `tools::parse_hidden` and `tools::check_policies`, `provider` must have passed
/// `providers::check_provider`, and a reply limit `check_max_output_tokens`. Call it in the
/// transaction that stores the first message.
pub fn create(
    conn: &Connection,
    owner: Owner,
    title: &str,
    model: &str,
    tools: &ToolSettings,
    provider: &str,
    options: CallOptions,
) -> rusqlite::Result<Session> {
    conn.query_row(
        &format!(
            "INSERT INTO chat_sessions (user_id, team_id, title, model, hidden_toolsets,
                                        tool_policies, provider, effort, max_output_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING {COLUMNS}"
        ),
        params![
            owner.user.0,
            owner.team.id,
            title,
            model,
            list_json(&tools.hidden_toolsets),
            policies_json(&tools.tool_policies),
            provider,
            options.effort.map(Effort::as_str),
            options.max_output_tokens
        ],
        session_from_row,
    )
}

/// Makes `user`'s session `id`, just created, a chat with their Director, with their allowance
/// (`director::DirectorSettings`) as its budget. Call it in the transaction that creates it.
pub fn make_director(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Session> {
    let allowance = director::load(conn, user)?.allowance;
    conn.query_row(
        &format!(
            "UPDATE chat_sessions SET role = 'foreman', budget_nanos = ?3
             WHERE id = ?1 AND user_id = ?2 RETURNING {COLUMNS}"
        ),
        params![id, user.0, allowance.nanos()],
        session_from_row,
    )
}

/// Makes session `id`, a chat with the Director just made (`make_director`), schedule
/// `schedule`'s run, with `budget` as its allowance instead of the account's. `None` when that
/// schedule is gone.
pub fn mark_scheduled(
    conn: &Connection,
    id: i64,
    schedule: i64,
    budget: UsdNanos,
) -> rusqlite::Result<Option<Session>> {
    conn.query_row(
        &format!(
            "UPDATE chat_sessions SET schedule_id = ?2, budget_nanos = ?3
             WHERE id = ?1 AND EXISTS (SELECT 1 FROM schedules WHERE id = ?2)
             RETURNING {COLUMNS}"
        ),
        params![id, schedule, budget.nanos()],
        session_from_row,
    )
    .optional()
}

/// Makes session `id`, just created in the account and team of agent `parent`, an agent of
/// `role` and type `kind` that `parent` hired, with `budget` (more than 0, as `check_budget`
/// asks).
pub fn make_hired(
    conn: &Connection,
    id: i64,
    (role, kind): (Role, &HiredAs),
    budget: UsdNanos,
    parent: i64,
) -> rusqlite::Result<Session> {
    let kind = serde_json::to_string(kind)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(err.into()))?;
    conn.query_row(
        &format!(
            "UPDATE chat_sessions SET role = ?2, budget_nanos = ?3, parent_id = ?4, agent_type = ?5
             WHERE id = ?1 RETURNING {COLUMNS}"
        ),
        params![id, role.as_str(), budget.nanos(), parent, kind],
        session_from_row,
    )
}

/// The root of session ?1's tree, as a subquery: the chat nobody hired at its top, which is the
/// session itself for that chat.
const ROOT: &str = "(WITH RECURSIVE up(id, parent_id) AS (
                         SELECT id, parent_id FROM chat_sessions WHERE id = ?1
                         UNION ALL
                         SELECT s.id, s.parent_id FROM chat_sessions s JOIN up ON s.id = up.parent_id
                     )
                     SELECT id FROM up WHERE parent_id IS NULL)";

/// Why session `id` is paused, if it is.
pub fn paused(conn: &Connection, id: i64) -> rusqlite::Result<Option<Paused>> {
    conn.query_row(
        "SELECT paused FROM chat_sessions WHERE id = ?1",
        [id],
        paused_from_row,
    )
}

/// Pauses session `id` for `why` when it is an agent: a plain chat never pauses.
pub fn pause(conn: &Connection, id: i64, why: Paused) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET paused = ?2 WHERE id = ?1 AND role IS NOT NULL",
        params![id, why.as_str()],
    )?;
    Ok(())
}

/// What `stop_tree` stopped.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stopped {
    /// Every session in the tree from the one stopped down, whose turns are to stop: just that
    /// one for a plain chat.
    pub tree: Vec<i64>,
    /// Those of them whose timer it cancelled, which no longer wait for it (`waiting`).
    pub timers: Vec<i64>,
    /// The background commands running in the tree (`jobs`), to stop: each job and its machine
    /// (`None`: this computer). Each ends when its machine says so, its message queued and
    /// waking no one, since its chat is paused.
    pub jobs: Vec<(i64, Option<i64>)>,
}

/// The user stopped session `id`: when it is an agent, it and every agent below it are paused
/// (`Paused::Stopped`), and every session in its tree from it down loses its timer (`timers`),
/// so nothing wakes where the user stopped it. Its background commands are for the caller to
/// stop, on their machines.
pub fn stop_tree(conn: &Connection, id: i64) -> rusqlite::Result<Stopped> {
    let mut stopped = Stopped {
        tree: tree(conn, id)?,
        ..Stopped::default()
    };
    for &session in &stopped.tree {
        pause(conn, session, Paused::Stopped)?;
        if timers::cancel(conn, session)? {
            stopped.timers.push(session);
        }
        let running = jobs::running_in(conn, session)?;
        stopped
            .jobs
            .extend(running.into_iter().map(|run| (run.job.id, run.machine_id)));
    }
    Ok(stopped)
}

/// Whether session `id` waits to be woken without a turn running: its timer is set (`timers`),
/// or a background command of its runs (`jobs`). An agent that waits reports when the turn its
/// wake starts ends (`Chat::report`).
pub fn waiting(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM chat_timers WHERE session_id = ?1)
             OR EXISTS (SELECT 1 FROM shell_jobs WHERE session_id = ?1 AND ended_at IS NULL)",
        [id],
        |row| row.get(0),
    )
}

/// Whether session `id` has a command running in the background (`shell_jobs`).
pub fn running_job(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM shell_jobs WHERE session_id = ?1 AND ended_at IS NULL)",
        [id],
        |row| row.get(0),
    )
}

/// What a machine calls session `id`'s kernel by (`Op::Python`, `Op::EndSessions`): it keeps no
/// other idea of a chat.
pub fn owner_of(id: i64) -> String {
    format!("chat-{id}")
}

/// Of `ids`, the sessions that hold folders, with their machine (`None`: this computer): the ones
/// that may have a kernel somewhere (`Op::EndSessions`).
pub fn with_folders(conn: &Connection, ids: &[i64]) -> rusqlite::Result<Vec<(i64, Option<i64>)>> {
    let mut found = Vec::new();
    let mut read = conn
        .prepare_cached("SELECT machine_id FROM chat_sessions WHERE id = ?1 AND folders <> '[]'")?;
    for &id in ids {
        if let Some(machine) = read
            .query_row([id], |row| row.get::<_, Option<i64>>(0))
            .optional()?
        {
            found.push((id, machine));
        }
    }
    Ok(found)
}

/// Session `?1` and every chat above it, as a CTE named `up`. Write it after `WITH RECURSIVE`, as
/// `ledger::SPEND` goes after `WITH`; `ancestors` is the list.
const UP: &str = "up(id) AS (
        SELECT ?1
        UNION ALL
        SELECT s.parent_id FROM chat_sessions s JOIN up ON s.id = up.id
        WHERE s.parent_id IS NOT NULL
    )";

/// Session `?1` and every agent below it, as a CTE named `down`; written as `UP` is.
pub(crate) const DOWN: &str = "down(id) AS (
        SELECT ?1
        UNION ALL
        SELECT s.id FROM chat_sessions s JOIN down ON s.parent_id = down.id
    )";

/// Session `id` and every chat above it: its hirers, up to the Director's.
pub fn ancestors(conn: &Connection, id: i64) -> rusqlite::Result<Vec<i64>> {
    conn.prepare_cached(&format!("WITH RECURSIVE {UP} SELECT id FROM up"))?
        .query_map([id], |row| row.get(0))?
        .collect()
}

/// The top of session `id`'s tree: the chat the user started, which is `id` itself for one.
pub fn root(conn: &Connection, id: i64) -> rusqlite::Result<i64> {
    conn.prepare_cached(&format!(
        "WITH RECURSIVE {UP}
         SELECT id FROM chat_sessions WHERE id IN (SELECT id FROM up) AND parent_id IS NULL"
    ))?
    .query_row([id], |row| row.get(0))
}

/// Longest the user's rules and decisions for a tree can be, in characters (`set_rules`).
pub const MAX_RULES_CHARS: usize = 8_000;

/// Sets the user's rules and decisions for every agent in the tree of `id`, a chat nobody hired
/// (`rules_set`),
/// or clears them (`None`). Each agent is told them from its next message: they are part of its
/// context, so a change is a checkpoint (`chat_store::is_checkpoint`). `Err` with why, for a
/// hired agent's chat.
pub fn set_rules(
    conn: &Connection,
    id: i64,
    rules: Option<&str>,
) -> rusqlite::Result<Result<(), &'static str>> {
    let changed = conn.execute(
        "UPDATE chat_sessions SET rules = ?2 WHERE id = ?1 AND parent_id IS NULL",
        params![id, rules],
    )?;
    Ok(match changed {
        0 => Err("only a chat the user started holds the rules for its agents"),
        _ => Ok(()),
    })
}

/// Sets whether hire `id`'s reports wake its hirer at once (`agents_delegate`'s `report`), not
/// with the reports of the hirer's other hires.
pub fn report_at_once(conn: &Connection, id: i64, at_once: bool) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET report_at_once = ?2 WHERE id = ?1",
        params![id, at_once.then_some(1)],
    )?;
    Ok(())
}

/// Keeps hire `id`'s question for the agent that hired it (`hirer_ask`) until its next report
/// (`agents::take_report`); a later one replaces it.
pub fn ask_hirer(conn: &Connection, id: i64, question: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET asks_hirer = ?2 WHERE id = ?1",
        params![id, question],
    )?;
    Ok(())
}

/// Whether hire `id`'s reports wake its hirer at once (`report_at_once`).
pub fn reports_at_once(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT report_at_once IS NOT NULL FROM chat_sessions WHERE id = ?1",
        [id],
        |row| row.get(0),
    )
}

/// Most wiki pages a hire follows: a brief's first links (`follow`).
pub const MAX_FOLLOWED: usize = 8;

/// Where a project's page is kept in the team wiki: `projects/<name>`, by its manager.
const PROJECT_PAGES: &str = "projects/";

/// Has session `id` follow the team wiki's pages that `brief` links (`wiki::links::targets`), in
/// the order it first links them, then its hirer's: the pages the hirer follows and the project
/// pages it wrote, so a hire is told its project's page whether or not the brief links it. At
/// most `MAX_FOLLOWED`; its system prompt tells them (`context::ChatContext::set_pages`). A brief
/// that links none leaves the ones it follows; the wiki's index, which a chat offered the wiki is
/// told anyway, isn't followed.
pub fn follow(conn: &Connection, id: i64, brief: &str) -> rusqlite::Result<()> {
    let mut pages: Vec<String> = crate::wiki::links::targets(brief)
        .into_iter()
        .filter(|path| path != crate::wiki::INDEX)
        .collect();
    // A link's first place in the brief; one written with spaces in its brackets goes last.
    pages.sort_by_key(|path| brief.find(&format!("[[{path}")).unwrap_or(usize::MAX));
    let followed = |id: i64| -> rusqlite::Result<Vec<String>> {
        let json: String = conn.query_row(
            "SELECT pages FROM chat_sessions WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&json).unwrap_or_default())
    };
    if pages.is_empty() {
        pages = followed(id)?;
    }
    let hirer: Option<i64> = conn.query_row(
        "SELECT parent_id FROM chat_sessions WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?;
    if let Some(hirer) = hirer {
        let wrote = conn
            .prepare_cached(
                "SELECT p.path FROM wiki_pages p
                 WHERE p.text IS NOT NULL AND substr(p.path, 1, length(?2)) = ?2
                   AND EXISTS (SELECT 1 FROM wiki_revisions r
                               WHERE r.page_id = p.id AND r.session_id = ?1)
                 ORDER BY p.path",
            )?
            .query_map(params![hirer, PROJECT_PAGES], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        for path in followed(hirer)?.into_iter().chain(wrote) {
            if !pages.contains(&path) {
                pages.push(path);
            }
        }
    }
    if pages.is_empty() {
        return Ok(());
    }
    pages.truncate(MAX_FOLLOWED);
    let json = serde_json::to_string(&pages).expect("paths always serialize");
    conn.execute(
        "UPDATE chat_sessions SET pages = ?2 WHERE id = ?1",
        params![id, json],
    )?;
    Ok(())
}

/// Session `id` and every agent below it.
pub fn tree(conn: &Connection, id: i64) -> rusqlite::Result<Vec<i64>> {
    conn.prepare_cached(&format!("WITH RECURSIVE {DOWN} SELECT id FROM down"))?
        .query_map([id], |row| row.get(0))?
        .collect()
}

/// A brief from the agent that hired session `id` resumes it.
pub fn unpause(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("UPDATE chat_sessions SET paused = NULL WHERE id = ?1", [id])?;
    Ok(())
}

/// A brief from the agent that hired session `id` brings it back from the archive.
pub fn unarchive(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET archived_at = NULL WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// The user acted in session `id` (a message, a decision, run anyway): it is no longer paused,
/// its tree has run no turn unattended (`count_unattended`), and neither it nor any chat above it
/// is archived, so the agent they reached comes back with the hirers that lead to it.
pub fn attended(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    unpause(conn, id)?;
    conn.execute(
        &format!("UPDATE chat_sessions SET unattended_turns = 0 WHERE id = {ROOT}"),
        [id],
    )?;
    conn.execute(
        &format!(
            "WITH RECURSIVE {UP}
             UPDATE chat_sessions SET archived_at = NULL
             WHERE id IN (SELECT id FROM up) AND archived_at IS NOT NULL"
        ),
        [id],
    )?;
    Ok(())
}

/// Whether session `id`, or any chat above it, is archived: the user put it away, and what is
/// below it with it.
pub fn archived_in_chain(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        &format!(
            "WITH RECURSIVE {UP}
             SELECT EXISTS (SELECT 1 FROM chat_sessions
                            WHERE id IN (SELECT id FROM up) AND archived_at IS NOT NULL)"
        ),
        [id],
        |row| row.get(0),
    )
}

/// Counts a turn an agent's message starts in session `id` against its tree, on the root.
/// `Err(turns)`, counting nothing, once the tree has run the `turns` its account allows
/// (`director::unattended_turns`) since the user's last word in it (`attended`).
pub fn count_unattended(conn: &Connection, id: i64) -> rusqlite::Result<Result<(), u32>> {
    let user = conn.query_row(
        "SELECT user_id FROM chat_sessions WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?;
    let turns = crate::director::unattended_turns(conn, UserId(user))?;
    let counted = conn.execute(
        &format!(
            "UPDATE chat_sessions SET unattended_turns = unattended_turns + 1
             WHERE id = {ROOT} AND unattended_turns < ?2"
        ),
        params![id, turns],
    )?;
    Ok(if counted == 1 { Ok(()) } else { Err(turns) })
}

/// Whether `tokens` can be a session's reply limit.
pub fn check_max_output_tokens(tokens: u32) -> Result<(), String> {
    if tokens == 0 {
        return Err("max_output_tokens must be at least 1".into());
    }
    Ok(())
}

/// Whether `budget` can be an agent's.
pub fn check_budget(budget: UsdNanos) -> Result<(), String> {
    if budget <= UsdNanos::ZERO {
        return Err("budget must be more than 0".into());
    }
    Ok(())
}

/// `user`'s session `id`, or `None` if it doesn't exist or is someone else's.
pub fn get(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Option<Session>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM chat_sessions WHERE id = ?1 AND user_id = ?2"),
        params![id, user.0],
        session_from_row,
    )
    .optional()
}

/// Session `id`, when it is someone else's in a chat shared with a team `user` may use
/// (`teams::usable`) that isn't a personal one, as `user` is shown it (`Session::shared_by`).
/// `None` otherwise, the same as a missing one, and once its owner may no longer use that team
/// (`plans/chat-sharing.md`).
pub fn shared_with(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Option<Session>> {
    let root: Option<(i64, i64, String)> = conn
        .query_row(
            &format!(
                "WITH RECURSIVE {UP}
                 SELECT s.team_id, s.user_id, u.name FROM chat_sessions s
                 JOIN users u ON u.id = s.user_id
                 WHERE s.id IN up AND s.parent_id IS NULL AND s.shared_at IS NOT NULL
                   AND s.user_id IS NOT ?2"
            ),
            params![id, user.0],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((team, owner, name)) = root else {
        return Ok(None);
    };
    if teams::is_personal(conn, team)?
        || teams::usable(conn, user, team)?.is_none()
        || teams::usable(conn, UserId(owner), team)?.is_none()
    {
        return Ok(None);
    }
    let session = get(conn, UserId(owner), id)?.map(|mut session| {
        session.shared_by = Some(name);
        session.hidden_toolsets.clear();
        session.tool_policies.clear();
        session
    });
    Ok(session)
}

/// The chats shared with `user` (`shared_with`) that aren't archived, as `user` is shown them,
/// most recently updated first: what "Shared with you" lists.
pub fn shared_list(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Session>> {
    let ids: Vec<i64> = conn
        .prepare_cached(
            "SELECT id FROM chat_sessions
             WHERE shared_at IS NOT NULL AND archived_at IS NULL AND user_id IS NOT ?1
               AND team_id IN (SELECT t.id FROM teams t
                               JOIN org_members m ON m.org_id = t.org_id AND m.user_id = ?1)
             ORDER BY updated_at DESC, id DESC",
        )?
        .query_map([user.0], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut list = Vec::new();
    for id in ids {
        list.extend(shared_with(conn, user, id)?);
    }
    Ok(list)
}

/// All of `user`'s sessions: starred ones first, then the rest, archived ones last, each most
/// recently updated first. Unpaginated, like projects: one person's conversations, not a feed.
pub fn list(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Session>> {
    conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM chat_sessions WHERE user_id = ?1
         ORDER BY archived_at IS NOT NULL, starred_at IS NULL, updated_at DESC, id DESC"
    ))?
    .query_map([user.0], session_from_row)?
    .collect()
}

/// What `mark` changes on a chat: each `Some` sets it, `None` leaves it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Marks {
    pub starred: Option<bool>,
    pub archived: Option<bool>,
    pub autopilot: Option<bool>,
}

/// Stars or unstars, archives or brings back, and turns Autopilot on or off for `user`'s session
/// `id`, as `marks` says; none moves `updated_at`. The table's CHECKs refuse starring and Autopilot
/// on a hire; archiving is for any agent.
pub fn mark(conn: &Connection, user: UserId, id: i64, marks: Marks) -> rusqlite::Result<()> {
    const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
    conn.execute(
        &format!(
            "UPDATE chat_sessions
             SET starred_at = CASE WHEN ?3 IS NULL THEN starred_at
                                   WHEN ?3 THEN COALESCE(starred_at, {NOW})
                              END,
                 archived_at = CASE WHEN ?4 IS NULL THEN archived_at
                                    WHEN ?4 THEN COALESCE(archived_at, {NOW})
                               END,
                 autopilot = COALESCE(?5, autopilot)
             WHERE id = ?1 AND user_id = ?2"
        ),
        params![id, user.0, marks.starred, marks.archived, marks.autopilot],
    )?;
    Ok(())
}

/// Shares `user`'s session `id` with its team, or stops sharing it, leaving `updated_at`. The
/// table's CHECK refuses it on a hire.
pub fn share(conn: &Connection, user: UserId, id: i64, shared: bool) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions
         SET shared_at = CASE WHEN ?3
                              THEN COALESCE(shared_at, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
                         END
         WHERE id = ?1 AND user_id = ?2",
        params![id, user.0, shared],
    )?;
    Ok(())
}

/// Deletes `user`'s session `id` and every agent below it, keeping what their model calls,
/// reviews and tools' paid work (`tool_spend`) cost as `deleted_spend` (migration 43), so a
/// team's spend and the ledger stay as they were. Their entries, queued messages and reviews go with them (`ON DELETE CASCADE`); wiki
/// revisions they made stay, made by no one. False, changing nothing, when it isn't theirs. Call
/// it in a transaction, once their turns have ended (`Chat::delete`).
pub fn delete(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<bool> {
    if get(conn, user, id)?.is_none() {
        return Ok(false);
    }
    conn.execute(
        &format!(
            "WITH RECURSIVE {DOWN}, {SPEND}
             INSERT INTO deleted_spend (team_id, user_id, day, review, provider, machine_id,
                                        model, calls, unpriced_calls, cost_nanos, prompt_tokens,
                                        cached_tokens, completion_tokens)
             SELECT team_id, ?2, date(at), review, provider, machine_id, model, SUM(calls),
                    SUM(unpriced), COALESCE(SUM(cost), 0), SUM(prompt), SUM(cached),
                    SUM(completion)
             FROM spend WHERE session_id IN down AND calls > 0
             GROUP BY team_id, date(at), review, provider, machine_id, model"
        ),
        params![id, user.0],
    )?;
    conn.execute(
        "DELETE FROM chat_sessions WHERE id = ?1 AND user_id = ?2",
        params![id, user.0],
    )?;
    Ok(true)
}

/// What `update` changes; a field left `None` keeps its stored value.
#[derive(Default, PartialEq)]
pub struct Changes<'a> {
    pub model: Option<&'a str>,
    /// Replaces the stored list. From `tools::parse_hidden`.
    pub hidden_toolsets: Option<&'a [String]>,
    /// Merged into the stored policies. Checked by `tools::check_policies`.
    pub tool_policies: Option<&'a BTreeMap<String, Policy>>,
    pub provider: Option<&'a str>,
    /// One of the session's account's machines, with provider `machine` as it will be (the table's
    /// CHECK); `Some(None)` clears it. Left out, it is kept while the provider stays `machine` and
    /// cleared when it moves off.
    pub model_machine_id: Option<Option<i64>>,
    /// `Some(None)` sets the model's default.
    pub effort: Option<Option<Effort>>,
    /// `Some(None)` sets the default; a limit must have passed `check_max_output_tokens`.
    pub max_output_tokens: Option<Option<u32>>,
    /// Replaces the stored folders and the machine they are on, together.
    pub folders: Option<Folders<'a>>,
    /// A team the session's account may use (`teams::usable`).
    pub team_id: Option<i64>,
    /// An agent's new budget, which passed `check_budget`. The table's CHECK refuses one on a
    /// plain chat.
    pub budget: Option<UsdNanos>,
}

/// A session's folders and the machine they are on, stored together: the machine checked them
/// (`Op::CheckFolders`), and its tools resolve paths against them.
#[derive(Clone, Copy, PartialEq)]
pub struct Folders<'a> {
    /// One of the session's account's machines; `None`: this computer.
    pub machine_id: Option<i64>,
    pub paths: &'a [String],
}

/// Makes `changes`, and moves `updated_at`, in `user`'s session `id`. `None` if it doesn't exist
/// or is someone else's. A new provider must have passed `providers::check_provider`. New
/// folders on a chat the user started give it the role they call for (`top_role`); a hire's stays.
pub fn update(
    conn: &Connection,
    user: UserId,
    id: i64,
    changes: &Changes,
) -> rusqlite::Result<Option<Session>> {
    conn.query_row(
        &format!(
            "UPDATE chat_sessions
             SET model = COALESCE(?3, model),
                 hidden_toolsets = COALESCE(?4, hidden_toolsets),
                 tool_policies = CASE WHEN ?5 IS NULL THEN tool_policies
                                      ELSE json_patch(tool_policies, ?5) END,
                 provider = COALESCE(?6, provider),
                 effort = CASE WHEN ?7 THEN ?8 ELSE effort END,
                 max_output_tokens = CASE WHEN ?9 THEN ?10 ELSE max_output_tokens END,
                 folders = COALESCE(?11, folders),
                 machine_id = CASE WHEN ?11 IS NULL THEN machine_id ELSE ?12 END,
                 team_id = COALESCE(?13, team_id),
                 model_machine_id = CASE WHEN ?14 THEN ?15
                                         WHEN COALESCE(?6, provider) = 'machine'
                                             THEN model_machine_id
                                         ELSE NULL END,
                 budget_nanos = COALESCE(?16, budget_nanos),
                 role = CASE WHEN ?17 IS NOT NULL AND parent_id IS NULL AND role IS NOT NULL
                             THEN ?17 ELSE role END,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1 AND user_id = ?2 RETURNING {COLUMNS}"
        ),
        params![
            id,
            user.0,
            changes.model,
            changes.hidden_toolsets.map(list_json),
            changes.tool_policies.map(policies_patch),
            changes.provider,
            changes.effort.is_some(),
            changes.effort.flatten().map(Effort::as_str),
            changes.max_output_tokens.is_some(),
            changes.max_output_tokens.flatten(),
            changes.folders.map(|folders| list_json(folders.paths)),
            changes.folders.and_then(|folders| folders.machine_id),
            changes.team_id,
            changes.model_machine_id.is_some(),
            changes.model_machine_id.flatten(),
            changes.budget.map(UsdNanos::nanos),
            changes
                .folders
                .map(|folders| top_role(folders.paths).as_str())
        ],
        session_from_row,
    )
    .optional()
}

/// Moves every agent below session `id` to team `team`, as the chat at its top moved: a tree runs
/// in one team. Call it in the transaction that moves that chat.
pub fn move_agents(conn: &Connection, id: i64, team: i64) -> rusqlite::Result<()> {
    conn.execute(
        "WITH RECURSIVE below(id) AS (
             SELECT id FROM chat_sessions WHERE parent_id = ?1
             UNION ALL
             SELECT s.id FROM chat_sessions s JOIN below ON s.parent_id = below.id
         )
         UPDATE chat_sessions SET team_id = ?2 WHERE id IN below",
        params![id, team],
    )?;
    Ok(())
}

/// Records that the session's stopped turn waits for a decision on call `call_id`: the user's, or
/// agent `with`'s, which may pass it on (`agents::wait`).
pub fn set_awaiting(
    conn: &Connection,
    id: i64,
    call_id: &str,
    with: Option<i64>,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET awaiting_call_id = ?2, awaiting_with = ?3 WHERE id = ?1",
        params![id, call_id, with],
    )?;
    Ok(())
}

/// The CLI's own conversation for a harness chat (Claude Code's session uuid, Codex's thread
/// id), once its first turn started one.
pub fn harness_session(conn: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT harness_session FROM chat_sessions WHERE id = ?1",
        [id],
        |row| row.get(0),
    )
}

pub fn set_harness_session(conn: &Connection, id: i64, session: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET harness_session = ?2 WHERE id = ?1",
        params![id, session],
    )?;
    Ok(())
}

/// Records the tool call the session's turn is about to run whose effect is outside the
/// database (`Some`), or that it has stored that call's result (`None`, in the same
/// transaction). `chat_store::repair` reads it after a crash.
pub fn set_running(conn: &Connection, id: i64, call_id: Option<&str>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET running_call_id = ?2 WHERE id = ?1",
        params![id, call_id],
    )?;
    Ok(())
}

/// Clears the wait if the session is waiting on `call_id`; whether it was.
pub fn clear_awaiting(conn: &Connection, id: i64, call_id: &str) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE chat_sessions SET awaiting_call_id = NULL, awaiting_with = NULL
         WHERE id = ?1 AND awaiting_call_id = ?2",
        params![id, call_id],
    )?;
    Ok(changed > 0)
}

/// Moves a session's `updated_at` to now: a message arrived.
pub fn touch(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// The session's model and tool switches as they are now. A running turn reads them before each
/// model call, which is how a change applies from the next call.
pub fn settings(conn: &Connection, id: i64) -> rusqlite::Result<Settings> {
    let (settings, user, team_id, model_machine_id) = conn.query_row(
        &format!(
            "SELECT s.model, s.hidden_toolsets, s.tool_policies, s.provider, s.effort,
                    s.max_output_tokens, s.folders, s.machine_id, m.name AS machine_name,
                    m.os AS machine_os, s.model_machine_id, s.user_id, s.team_id, s.role,
                    s.budget_nanos, s.parent_id, s.agent_type, s.pages,
                    (SELECT autopilot FROM chat_sessions WHERE id = {ROOT}) AS autopilot,
                    (SELECT rules FROM chat_sessions WHERE id = {ROOT}) AS rules,
                    (SELECT random_id FROM this_server) || '-' || s.id AS scratch
             FROM chat_sessions s LEFT JOIN machines m ON m.id = s.machine_id
             WHERE s.id = ?1"
        ),
        [id],
        |row| {
            let machine = row
                .get::<_, Option<i64>>("machine_id")?
                .map(|id| {
                    Ok::<_, rusqlite::Error>(OnMachine {
                        id,
                        name: row.get("machine_name")?,
                        os: row.get("machine_os")?,
                    })
                })
                .transpose()?;
            let settings = Settings {
                model: row.get("model")?,
                tools: tool_settings_from_row(row)?,
                provider: row.get("provider")?,
                options: CallOptions {
                    effort: effort_from_row(row)?,
                    max_output_tokens: row.get("max_output_tokens")?,
                    conversation: None,
                    native_pdfs: false,
                },
                folders: folders_from_row(row)?,
                machine,
                mcp: Vec::new(),
                model_machine: Ok(None),
                team: None,
                this_computer: false,
                role: role_from_row(row)?,
                budget: money_from_row(row, "budget_nanos")?,
                user: None,
                parent: row.get("parent_id")?,
                agent_type: row
                    .get::<_, Option<String>>("agent_type")?
                    .map(|json| parse_json("agent_type", &json))
                    .transpose()?,
                context: ContextLimits::DEFAULT,
                compactor: Compactor::default(),
                autopilot: row.get("autopilot")?,
                rules: row.get("rules")?,
                scratch: row.get("scratch")?,
                pages: parse_json("pages", &row.get::<_, String>("pages")?)?,
            };
            Ok((
                settings,
                row.get::<_, Option<i64>>("user_id")?,
                row.get::<_, Option<i64>>("team_id")?,
                row.get::<_, Option<i64>>("model_machine_id")?,
            ))
        },
    )?;
    let this_computer = match user {
        Some(user) => teams::is_operator(conn, UserId(user))?,
        None => false,
    };
    let model_machine = match (model_machine_id, user, team_id) {
        (None, ..) => Ok(None),
        (Some(machine), Some(user), Some(team)) => {
            match machines::model_access(conn, UserId(user), team, machine)? {
                ModelAccess::Usable(machine) => Ok(Some(machine)),
                ModelAccess::NotShared => Err(NotReady::NotShared),
                ModelAccess::Gone => Err(NotReady::NoMachine),
            }
        }
        // A session no account owns, or with no team, makes no calls (`team` is `None`).
        (Some(_), ..) => Err(NotReady::NotShared),
    };
    let mcp = match &settings.machine {
        Some(machine) => machines::mcp_servers(conn, machine.id)?,
        None => Vec::new(),
    };
    // A chat with the Director has the Director's tool settings, and hides its own on top: the
    // memory toolsets of a No memory chat. A hire has its own copy.
    let tools = match (settings.role, settings.parent, user) {
        (Some(_), None, Some(user)) => {
            director::tools(conn, UserId(user))?.hiding(&settings.tools.hidden_toolsets)
        }
        _ => settings.tools.clone(),
    };
    Ok(Settings {
        tools,
        mcp,
        model_machine,
        team: team(conn, id)?,
        this_computer,
        user: user.map(UserId),
        context: context_limits(conn, user)?,
        compactor: match user {
            Some(user) => director::compactor(conn, UserId(user))?,
            None => Compactor::default(),
        },
        ..settings
    })
}

/// The team session `id` runs in, while its account may use it (`teams::usable`); `None` once
/// the account has left it, or for a session no account owns.
pub fn team(conn: &Connection, id: i64) -> rusqlite::Result<Option<Team>> {
    let owner: Option<(Option<i64>, Option<i64>)> = conn
        .query_row(
            "SELECT user_id, team_id FROM chat_sessions WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match owner {
        Some((Some(user), Some(team))) => teams::usable(conn, UserId(user), team),
        _ => Ok(None),
    }
}

/// The context the session's next model call would use. `system_prompt_chars` and `tool_chars`
/// are the sizes of the system prompt and the `tools` array that call would send, `output_limit`
/// its reply limit, and `window` its model's window, when the provider lists it.
pub fn context(
    conn: &Connection,
    id: i64,
    model: String,
    system_prompt_chars: usize,
    tool_chars: usize,
    output_limit: u32,
    window: Option<u32>,
) -> rusqlite::Result<SessionContext> {
    let system_prompt_tokens = compaction::tokens(system_prompt_chars);
    let tool_tokens = compaction::tokens(tool_chars);
    let estimate =
        chat_store::context_estimate(conn, id, system_prompt_tokens.saturating_add(tool_tokens))?;
    let window_tokens = window.unwrap_or(compaction::UNKNOWN_WINDOW);
    let user = conn.query_row(
        "SELECT user_id FROM chat_sessions WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?;
    let limits = context_limits(conn, user)?;
    let compact_at_tokens = limits.compact_at(window_tokens, output_limit);
    Ok(SessionContext {
        model,
        system_prompt_tokens,
        tool_tokens,
        message_tokens: estimate
            .saturating_sub(system_prompt_tokens)
            .saturating_sub(tool_tokens),
        window_tokens,
        window_known: window.is_some(),
        compact_at_tokens,
        warn_at_tokens: limits.levels(window_tokens, compact_at_tokens),
        output_reserve_tokens: output_limit,
        last_call: last_call(conn, id)?,
        spend: spend(conn, id)?,
        calls: calls(conn, id)?,
        agent: budget::of(conn, id)?,
    })
}

/// The session's newest `MAX_LISTED_CALLS` model calls, newest first.
fn calls(conn: &Connection, id: i64) -> rusqlite::Result<Vec<ModelCall>> {
    conn.prepare_cached(
        "SELECT id, created_at, model, provider, prompt_tokens, completion_tokens, cached_tokens,
                cache_write_tokens, cost_nanos, tool_calls, kind = 'compaction' AS summary
         FROM chat_entries WHERE session_id = ?1 AND kind IN ('assistant', 'compaction')
         ORDER BY id DESC LIMIT ?2",
    )?
    .query_map(params![id, MAX_LISTED_CALLS], |row| {
        let cost: Option<i64> = row.get("cost_nanos")?;
        // A compaction's call offered no tools.
        let tool_calls: Option<String> = row.get("tool_calls")?;
        Ok(ModelCall {
            id: row.get("id")?,
            created_at: row.get("created_at")?,
            model: row.get("model")?,
            provider: row.get("provider")?,
            prompt_tokens: row.get("prompt_tokens")?,
            completion_tokens: row.get("completion_tokens")?,
            cached_tokens: row.get("cached_tokens")?,
            cache_write_tokens: row.get("cache_write_tokens")?,
            cost: cost.map(money_from_nanos).transpose()?,
            tools: chat_store::tool_names(tool_calls.as_deref().unwrap_or("[]"))?,
            summary: row.get("summary")?,
        })
    })?
    .collect()
}

/// The transcript's newest assistant entry that reported both token counts (on the branch on
/// screen: the next call continues that one).
fn last_call(conn: &Connection, id: i64) -> rusqlite::Result<Option<CallTokens>> {
    conn.query_row(
        &format!(
            "{} SELECT prompt_tokens, completion_tokens FROM chat_entries
             WHERE id IN path AND kind = 'assistant'
               AND prompt_tokens IS NOT NULL AND completion_tokens IS NOT NULL
             ORDER BY id DESC LIMIT 1",
            chat_store::PATH
        ),
        [id],
        |row| {
            Ok(CallTokens {
                prompt_tokens: row.get(0)?,
                completion_tokens: row.get(1)?,
            })
        },
    )
    .optional()
}

/// What the session's model calls reported: each assistant or compaction entry is one call, and
/// each review (`tool_reviews`) and tool's paid work (`tool_spend`) its own count of them.
fn spend(conn: &Connection, id: i64) -> rusqlite::Result<SessionSpend> {
    let (total, calls, unpriced, prompt, completion, cached): (i64, i64, i64, i64, i64, i64) = conn
        .query_row(
            &format!(
                "WITH {SPEND}
                 SELECT COALESCE(SUM(cost), 0), COALESCE(SUM(calls), 0),
                        COALESCE(SUM(unpriced), 0), COALESCE(SUM(prompt), 0),
                        COALESCE(SUM(completion), 0), COALESCE(SUM(cached), 0)
                 FROM spend WHERE session_id = ?1"
            ),
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )?;
    // Token and call counts past u32 are far beyond any real session; they stop at the maximum.
    let count = |n: i64| u32::try_from(n).unwrap_or(u32::MAX);
    Ok(SessionSpend {
        total: money_from_nanos(total)?,
        model_calls: count(calls),
        unpriced_calls: count(unpriced),
        prompt_tokens: count(prompt),
        completion_tokens: count(completion),
        cached_tokens: count(cached),
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::db::Db;

    /// Inserts a user with their personal team, as sign-up does, and returns its id; the first
    /// in a database is the operator. (The real sign-up lives in the accounts module.)
    pub fn insert_user(conn: &Connection, email: &str) -> UserId {
        conn.execute(
            "INSERT INTO users (email, name, password_hash) VALUES (?1, 'Test', 'not a hash')",
            [email],
        )
        .unwrap();
        let user = UserId(conn.last_insert_rowid());
        let first: bool = conn
            .query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM orgs WHERE operator = 1)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        teams::ensure_personal(conn, user, first).unwrap();
        user
    }

    /// `user` in their personal team, for a new session.
    pub fn owner(conn: &Connection, user: UserId) -> Owner {
        Owner {
            user,
            team: teams::personal(conn, user).unwrap().unwrap(),
        }
    }

    /// A brief's links are followed in the order it first links them, the index left out and at
    /// most `MAX_FOLLOWED`; a later brief with links replaces them, and one without keeps them.
    #[test]
    fn a_brief_sets_the_pages_its_hire_follows() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let user = insert_user(conn, "ann");
            let chat = create(
                conn,
                owner(conn, user),
                "Hire",
                "a/b",
                &ToolSettings::default(),
                "openrouter",
                CallOptions::default(),
            )?;
            let followed = |conn: &Connection| settings(conn, chat.id).map(|s| s.pages);
            follow(
                conn,
                chat.id,
                "See [[b/two]], then [[index]] and [[a/one|the first]].",
            )?;
            assert_eq!(followed(conn)?, ["b/two", "a/one"]);
            follow(conn, chat.id, "No links, and `[[c/code]]` is code.")?;
            assert_eq!(followed(conn)?, ["b/two", "a/one"], "kept");
            let many: String = (0..10).map(|n| format!("[[p/{n}]] ")).collect();
            follow(conn, chat.id, &many)?;
            let first: Vec<String> = (0..MAX_FOLLOWED).map(|n| format!("p/{n}")).collect();
            assert_eq!(followed(conn)?, first);
            Ok(())
        })
        .unwrap();
    }

    /// A hire follows its hirer's pages after its own brief's: the ones the hirer follows and
    /// the project pages the hirer wrote, each once, and not a page the hirer deleted or one
    /// outside `projects/`.
    #[test]
    fn a_hire_follows_its_hirers_pages_and_the_project_pages_it_wrote() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let user = insert_user(conn, "ann");
            let make = |title: &str| {
                let options = CallOptions::default();
                let tools = ToolSettings::default();
                create(
                    conn,
                    owner(conn, user),
                    title,
                    "a/b",
                    &tools,
                    "openrouter",
                    options,
                )
                .map(|chat| chat.id)
            };
            let (manager, worker) = (make("Manager")?, make("Worker")?);
            conn.execute(
                "UPDATE chat_sessions SET role = 'foreman', budget_nanos = 2 WHERE id = ?1",
                [manager],
            )?;
            conn.execute(
                "UPDATE chat_sessions SET role = 'worker', budget_nanos = 1, parent_id = ?2
                 WHERE id = ?1",
                [worker, manager],
            )?;
            let team = owner(conn, user).team.id;
            let write = |path: &str, text: Option<&str>| {
                let by = crate::wiki::Author::Agent(manager);
                let limits = crate::storage::Limits::DEFAULT;
                crate::wiki::write(conn, limits, team, path, text, by, None).map(|done| {
                    done.unwrap();
                })
            };
            for path in ["projects/api", "projects/old", "how/release"] {
                write(path, Some("# Page"))?;
            }
            write("projects/old", None)?;
            follow(conn, manager, "Use [[projects/ledger]].")?;
            let followed = |conn: &Connection| settings(conn, worker).map(|s| s.pages);

            follow(conn, worker, "No links.")?;
            assert_eq!(followed(conn)?, ["projects/ledger", "projects/api"]);
            follow(conn, worker, "See [[specs/43]] and [[projects/api]].")?;
            assert_eq!(
                followed(conn)?,
                ["specs/43", "projects/api", "projects/ledger"],
                "the brief's first, each once"
            );
            follow(conn, worker, "Go on.")?;
            assert_eq!(
                followed(conn)?,
                ["specs/43", "projects/api", "projects/ledger"]
            );
            Ok(())
        })
        .unwrap();
    }

    /// A shared chat and its hires are read by whoever may use its team, an org admin
    /// included, without the owner's tool settings; not by its owner (whose own `get` reads
    /// it), by an org member outside the team, or by anyone once it's unshared.
    #[test]
    fn a_shared_chat_is_read_by_those_who_may_use_its_team() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let [ann, cousin, admin, outsider] =
                ["ann", "cousin", "admin", "outsider"].map(|name| insert_user(conn, name));
            let org: i64 = conn
                .query_row(
                    "INSERT INTO orgs (name) VALUES ('Family') RETURNING id",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let team: i64 = conn
                .query_row(
                    "INSERT INTO teams (org_id, name) VALUES (?1, 'Everyone') RETURNING id",
                    [org],
                    |row| row.get(0),
                )
                .unwrap();
            conn.execute(
                "INSERT INTO org_members (org_id, user_id, role)
                 VALUES (?1, ?2, 'owner'), (?1, ?3, 'member'), (?1, ?4, 'admin'), (?1, ?5, 'member')",
                params![org, ann.0, cousin.0, admin.0, outsider.0],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2), (?1, ?3)",
                params![team, ann.0, cousin.0],
            )
            .unwrap();
            conn.execute("UPDATE users SET name = 'Ann' WHERE id = ?1", [ann.0])
                .unwrap();
            conn.execute(
                "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos,
                                            shared_at)
                 VALUES (1, ?1, ?2, 'Trip', 'a/b', 'foreman', 1, 'now')",
                params![ann.0, team],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos,
                                            parent_id, hidden_toolsets)
                 VALUES (2, ?1, ?2, 'Hire', 'a/b', 'worker', 1, 1, '[\"web\"]')",
                params![ann.0, team],
            )
            .unwrap();

            let hire = get(conn, ann, 2).unwrap().unwrap();
            assert_eq!(hire.hidden_toolsets, ["web"]);
            assert!(!hire.tool_policies.is_empty());
            let shown = shared_with(conn, cousin, 2).unwrap().unwrap();
            assert_eq!(shown.shared_by.as_deref(), Some("Ann"));
            assert!(shown.hidden_toolsets.is_empty() && shown.tool_policies.is_empty());
            let readers = |id: i64| {
                [ann, cousin, admin, outsider]
                    .map(|user| shared_with(conn, user, id).unwrap().is_some())
            };
            assert_eq!(readers(1), [false, true, true, false]);
            assert_eq!(readers(3), [false; 4]);
            // Its owner left the org.
            conn.execute("DELETE FROM org_members WHERE user_id = ?1", [ann.0])?;
            assert_eq!(readers(1), [false; 4]);
            conn.execute(
                "INSERT INTO org_members (org_id, user_id, role) VALUES (?1, ?2, 'owner')",
                params![org, ann.0],
            )?;
            assert_eq!(readers(1), [false, true, true, false]);
            conn.execute("UPDATE chat_sessions SET shared_at = NULL", [])
                .unwrap();
            assert_eq!(readers(1), [false; 4]);
            assert_eq!(readers(2), [false; 4]);
            Ok(())
        })
        .unwrap();
    }

    fn hide_wake() -> ToolSettings {
        ToolSettings {
            hidden_toolsets: vec!["wake".to_owned()],
            tool_policies: BTreeMap::new(),
        }
    }

    fn policies(list: &[(&str, Policy)]) -> BTreeMap<String, Policy> {
        list.iter()
            .map(|(name, p)| ((*name).to_owned(), *p))
            .collect()
    }

    /// An MCP tool asks by default, so its allow is stored, at creation and in a merge, and its
    /// ask isn't; only the ones set are shown.
    #[tokio::test]
    async fn an_mcp_tools_policy_is_stored_against_its_own_default() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let tools = ToolSettings {
                hidden_toolsets: vec![],
                tool_policies: policies(&[
                    ("mcp__fake__echo", Policy::Allow),
                    ("mcp__fake__push", Policy::Ask),
                ]),
            };
            let session = create(
                conn,
                owner(conn, ann),
                "t",
                "a/b",
                &tools,
                "openrouter",
                CallOptions::default(),
            )?;
            let stored = |conn: &Connection| -> rusqlite::Result<String> {
                conn.query_row("SELECT tool_policies FROM chat_sessions", [], |r| r.get(0))
            };
            assert_eq!(stored(conn)?, r#"{"mcp__fake__echo":"allow"}"#);
            assert_eq!(
                session.tool_policies.get("mcp__fake__echo"),
                Some(&Policy::Allow)
            );
            assert_eq!(session.tool_policies.get("mcp__fake__push"), None);
            let changes = Changes {
                tool_policies: Some(&policies(&[
                    ("mcp__fake__echo", Policy::Ask),
                    ("mcp__fake__push", Policy::Allow),
                ])),
                ..Default::default()
            };
            update(conn, ann, session.id, &changes)?.unwrap();
            assert_eq!(stored(conn)?, r#"{"mcp__fake__push":"allow"}"#);
            let read = settings(conn, session.id)?;
            assert_eq!(read.tools.policy("mcp__fake__echo"), Policy::Ask);
            assert_eq!(read.tools.policy("mcp__fake__push"), Policy::Allow);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn policies_are_stored_without_allow_merged_on_update_and_shown_for_every_tool() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let tools = ToolSettings {
                hidden_toolsets: vec![],
                tool_policies: policies(&[
                    ("files_write", Policy::Ask),
                    ("wiki_list", Policy::Allow),
                ]),
            };
            let session = create(
                conn,
                owner(conn, ann),
                "t",
                "a/b",
                &tools,
                "openrouter",
                CallOptions::default(),
            )?;
            let stored = |conn: &Connection| -> rusqlite::Result<String> {
                conn.query_row("SELECT tool_policies FROM chat_sessions", [], |r| r.get(0))
            };
            // An allow entry isn't stored, but every tool shows up in the session.
            assert_eq!(stored(conn)?, r#"{"files_write":"ask"}"#);
            assert_eq!(
                session.tool_policies,
                policies(&[
                    ("history_search", Policy::Allow),
                    ("history_read", Policy::Allow),
                    ("wiki_list", Policy::Allow),
                    ("wiki_read", Policy::Allow),
                    ("wiki_search", Policy::Allow),
                    ("wiki_find", Policy::Allow),
                    ("wiki_write", Policy::Allow),
                    ("wiki_edit", Policy::Allow),
                    ("wiki_delete", Policy::Allow),
                    ("notes_read", Policy::Allow),
                    ("notes_find", Policy::Allow),
                    ("notes_write", Policy::Allow),
                    ("notes_edit", Policy::Allow),
                    ("files_list", Policy::Allow),
                    ("files_read", Policy::Allow),
                    ("files_search", Policy::Allow),
                    ("files_write", Policy::Ask),
                    ("files_edit", Policy::Allow),
                    ("shell_run", Policy::Allow),
                    ("shell_start", Policy::Allow),
                    ("shell_stop", Policy::Allow),
                    ("agents_delegate", Policy::Allow),
                    ("agents_overview", Policy::Allow),
                    ("agents_decide", Policy::Allow),
                    ("wake_after", Policy::Allow),
                    ("context_compact", Policy::Allow),
                    ("web_search", Policy::Allow),
                    ("web_fetch", Policy::Allow),
                    ("llm_map", Policy::Allow),
                    ("python_run", Policy::Allow),
                    ("terminal_send", Policy::Allow),
                    ("tasks_update", Policy::Allow),
                    ("rules_set", Policy::Allow),
                    ("user_tell", Policy::Allow),
                    ("hirer_ask", Policy::Allow),
                ])
            );

            // A merge changes the tools it names and leaves the others; allow removes an entry.
            fn merge(policies: &BTreeMap<String, Policy>) -> Changes<'_> {
                Changes {
                    tool_policies: Some(policies),
                    ..Default::default()
                }
            }
            let merged = update(
                conn,
                ann,
                session.id,
                &merge(&policies(&[
                    ("wiki_list", Policy::Deny),
                    ("files_write", Policy::Allow),
                ])),
            )?
            .unwrap();
            assert_eq!(stored(conn)?, r#"{"wiki_list":"deny"}"#);
            assert_eq!(merged.tool_policies["wiki_list"], Policy::Deny);
            assert_eq!(merged.tool_policies["files_write"], Policy::Allow);
            let also = update(
                conn,
                ann,
                session.id,
                &merge(&policies(&[("history_read", Policy::Ask)])),
            )?
            .unwrap();
            assert_eq!(
                also.tool_policies["wiki_list"],
                Policy::Deny,
                "still denied"
            );
            assert_eq!(also.tool_policies["history_read"], Policy::Ask);
            // An empty merge and a missing one change nothing.
            update(conn, ann, session.id, &merge(&BTreeMap::new()))?;
            let model = Changes {
                model: Some("c/d"),
                ..Default::default()
            };
            update(conn, ann, session.id, &model)?;
            assert_eq!(settings(conn, session.id)?.tools.tool_policies.len(), 2);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_awaited_call_is_set_and_cleared_only_for_that_call() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let id = create(
                conn,
                owner(conn, ann),
                "t",
                "a/b",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?
            .id;
            set_awaiting(conn, id, "call-1", None)?;
            assert_eq!(
                get(conn, ann, id)?.unwrap().awaiting_approval.as_deref(),
                Some("call-1")
            );
            assert!(!clear_awaiting(conn, id, "call-2")?);
            assert_eq!(
                get(conn, ann, id)?.unwrap().awaiting_approval.as_deref(),
                Some("call-1")
            );
            assert!(clear_awaiting(conn, id, "call-1")?);
            assert!(!clear_awaiting(conn, id, "call-1")?);
            assert_eq!(get(conn, ann, id)?.unwrap().awaiting_approval, None);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn titles_are_the_first_line_trimmed_and_cut_on_a_character_boundary() {
        assert_eq!(title_from("  Hello there \nsecond line"), "Hello there");
        assert_eq!(title_from("\n\r\n  \n  Start here\r\nmore"), "Start here");
        assert_eq!(title_from("one line"), "one line");
        // Exactly 80 characters: kept whole. 81: cut, with an ellipsis after the 80th.
        let exact = "é".repeat(TITLE_MAX_CHARS);
        assert_eq!(title_from(&exact), exact);
        assert_eq!(title_from(&format!("{exact}é")), format!("{exact}…"));
        // Four-byte characters: the cut lands between characters, never inside one.
        let crabs = "🦀".repeat(100);
        assert_eq!(title_from(&crabs), format!("{}…", "🦀".repeat(80)));
        // A space at the cut is not left dangling before the ellipsis.
        let spaced = format!("{} tail", "a".repeat(TITLE_MAX_CHARS - 1));
        assert_eq!(
            title_from(&spaced),
            format!("{}…", "a".repeat(TITLE_MAX_CHARS - 1))
        );
    }

    #[test]
    fn a_typed_title_is_trimmed_and_one_line_of_at_most_80_characters() {
        assert_eq!(check_title("  Trip plans \n").unwrap(), "Trip plans");
        let exact = "é".repeat(TITLE_MAX_CHARS);
        assert_eq!(check_title(&exact).unwrap(), exact);
        assert_eq!(
            check_title(&format!("{exact}é")).unwrap_err(),
            "the title is at most 80 characters"
        );
        assert_eq!(check_title(" \t ").unwrap_err(), "the title is blank");
        for split in ["one\ntwo", "one\rtwo", "tab\there"] {
            assert_eq!(
                check_title(split).unwrap_err(),
                "the title must be one line of text",
                "{split:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_user_only_sees_and_changes_their_own_sessions() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let bob = insert_user(conn, "bob@example.com");
            let first = create(
                conn,
                owner(conn, ann),
                "first",
                "a/b",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?;
            let second = create(
                conn,
                owner(conn, ann),
                "second",
                "a/b",
                &hide_wake(),
                "openrouter",
                CallOptions::default(),
            )?;
            let theirs = create(
                conn,
                owner(conn, bob),
                "bobs",
                "a/b",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?;
            assert_eq!(second.hidden_toolsets, ["wake"]);
            assert!(!first.running);
            assert_eq!(first.awaiting_approval, None);

            assert!(get(conn, ann, first.id)?.is_some());
            assert!(get(conn, ann, theirs.id)?.is_none());
            assert!(get(conn, ann, 999)?.is_none());
            // Ordered by last update, newest first.
            conn.execute(
                "UPDATE chat_sessions SET updated_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
                [first.id],
            )?;
            conn.execute(
                "UPDATE chat_sessions SET updated_at = '2021-01-01T00:00:00.000Z' WHERE id = ?1",
                [second.id],
            )?;
            let titles: Vec<String> = list(conn, ann)?.into_iter().map(|s| s.title).collect();
            assert_eq!(titles, ["second", "first"]);
            touch(conn, first.id)?;
            let titles: Vec<String> = list(conn, ann)?.into_iter().map(|s| s.title).collect();
            assert_eq!(titles, ["first", "second"]);

            // Bob can't update Ann's session.
            let to_xy = Changes {
                model: Some("x/y"),
                ..Default::default()
            };
            assert!(update(conn, bob, first.id, &to_xy)?.is_none());
            assert_eq!(get(conn, ann, first.id)?.unwrap().model, "a/b");
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_update_changes_only_the_fields_given_and_moves_updated_at() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let session = create(
                conn,
                owner(conn, ann),
                "t",
                "a/b",
                &hide_wake(),
                "openrouter",
                CallOptions::default(),
            )?;
            let old = "2020-01-01T00:00:00.000Z";
            conn.execute("UPDATE chat_sessions SET updated_at = ?1", [old])?;

            let only_model = update(
                conn,
                ann,
                session.id,
                &Changes {
                    model: Some("c/d"),
                    ..Default::default()
                },
            )?
            .unwrap();
            assert_eq!(only_model.model, "c/d");
            assert_eq!(only_model.hidden_toolsets, ["wake"]);
            assert!(only_model.updated_at.as_str() > old);
            assert_eq!(only_model.created_at, session.created_at);

            let only_hidden = update(
                conn,
                ann,
                session.id,
                &Changes {
                    hidden_toolsets: Some(&[]),
                    ..Default::default()
                },
            )?
            .unwrap();
            assert_eq!(only_hidden.model, "c/d");
            assert!(only_hidden.hidden_toolsets.is_empty());

            let settings = settings(conn, session.id)?;
            assert_eq!(settings.model, "c/d");
            assert_eq!(settings.tools, ToolSettings::default());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_level_and_reply_limit_are_stored_kept_by_other_changes_and_cleared_by_null() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let plain = create(
                conn,
                owner(conn, ann),
                "t",
                "a/b",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?;
            assert_eq!((plain.effort, plain.max_output_tokens), (None, None));
            let chosen = CallOptions {
                effort: Some(Effort::Xhigh),
                max_output_tokens: Some(64_000),
                conversation: None,
                native_pdfs: false,
            };
            let session = create(
                conn,
                owner(conn, ann),
                "t",
                "a/b",
                &Default::default(),
                "openrouter",
                chosen,
            )?;
            assert_eq!(
                (session.effort, session.max_output_tokens),
                (Some(Effort::Xhigh), Some(64_000))
            );
            assert_eq!(settings(conn, session.id)?.options, chosen);
            let change = |effort, max_output_tokens| Changes {
                effort,
                max_output_tokens,
                ..Default::default()
            };

            let model_only = Changes {
                model: Some("c/d"),
                ..Default::default()
            };
            let kept = update(conn, ann, session.id, &model_only)?.unwrap();
            assert_eq!(
                (kept.effort, kept.max_output_tokens),
                (Some(Effort::Xhigh), Some(64_000))
            );
            // Each is changed alone.
            let set = update(
                conn,
                ann,
                session.id,
                &change(Some(Some(Effort::None)), None),
            )?;
            assert_eq!(
                settings(conn, session.id)?.options,
                CallOptions {
                    effort: Some(Effort::None),
                    max_output_tokens: Some(64_000),
                    conversation: None,
                    native_pdfs: false,
                }
            );
            assert_eq!(set.unwrap().effort, Some(Effort::None));
            let set = update(conn, ann, session.id, &change(None, Some(Some(1_024))))?;
            assert_eq!(set.unwrap().max_output_tokens, Some(1_024));
            assert_eq!(
                settings(conn, session.id)?.options,
                CallOptions {
                    effort: Some(Effort::None),
                    max_output_tokens: Some(1_024),
                    conversation: None,
                    native_pdfs: false,
                }
            );
            let cleared = update(conn, ann, session.id, &change(Some(None), Some(None)))?.unwrap();
            assert_eq!((cleared.effort, cleared.max_output_tokens), (None, None));
            assert_eq!(settings(conn, session.id)?.options, CallOptions::default());
            let untouched = get(conn, ann, plain.id)?.unwrap();
            assert_eq!(
                (untouched.effort, untouched.max_output_tokens),
                (None, None)
            );

            // The column takes only the levels' names.
            let unknown = conn.execute(
                "UPDATE chat_sessions SET effort = 'ultra' WHERE id = ?1",
                [session.id],
            );
            assert!(unknown.is_err(), "{unknown:?}");
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn an_update_tells_a_left_out_level_or_limit_from_a_null_one() {
        let parse = |json: &str| serde_json::from_str::<SessionUpdate>(json).unwrap();
        let effort = |json: &str| parse(json).effort;
        assert_eq!(effort("{}"), None);
        assert_eq!(effort(r#"{"effort": null}"#), Some(None));
        assert_eq!(effort(r#"{"effort": "max"}"#), Some(Some(Effort::Max)));
        assert!(serde_json::from_str::<SessionUpdate>(r#"{"effort": "ultra"}"#).is_err());
        let limit = |json: &str| parse(json).max_output_tokens;
        assert_eq!(limit("{}"), None);
        assert_eq!(limit(r#"{"max_output_tokens": null}"#), Some(None));
        assert_eq!(limit(r#"{"max_output_tokens": 32768}"#), Some(Some(32_768)));
        for bad in ["-1", "1.5", "4294967296", "\"8k\""] {
            let json = format!(r#"{{"max_output_tokens": {bad}}}"#);
            assert!(
                serde_json::from_str::<SessionUpdate>(&json).is_err(),
                "{bad}"
            );
        }
        assert!(check_max_output_tokens(0).is_err());
        assert_eq!(check_max_output_tokens(1), Ok(()));
    }

    #[tokio::test]
    async fn a_session_runs_in_its_team_while_its_account_is_in_it() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let bob = insert_user(conn, "bob@example.com");
            let new = |owner: Owner| {
                create(
                    conn,
                    owner,
                    "t",
                    "a/b",
                    &Default::default(),
                    "openrouter",
                    CallOptions::default(),
                )
                .map(|session| session.id)
            };
            let anns = new(owner(conn, ann))?;
            let bobs = new(owner(conn, bob))?;
            let ann_settings = settings(conn, anns)?;
            assert_eq!(ann_settings.team, Some(owner(conn, ann).team));
            assert!(ann_settings.this_computer, "the operator's");
            let bob_settings = settings(conn, bobs)?;
            assert_eq!(bob_settings.team, Some(owner(conn, bob).team));
            assert!(!bob_settings.this_computer);
            // In an org Ann owns and Bob is a member of: out of its team, Bob's session has none
            // to pay for its calls, while Ann, its owner, may use every team of it.
            let org: i64 = conn.query_row(
                "INSERT INTO orgs (name) VALUES ('Acme') RETURNING id",
                [],
                |r| r.get(0),
            )?;
            let acme: i64 = conn.query_row(
                "INSERT INTO teams (org_id, name) VALUES (?1, 'Everyone') RETURNING id",
                [org],
                |r| r.get(0),
            )?;
            conn.execute(
                "INSERT INTO org_members (org_id, user_id, role)
                 VALUES (?1, ?2, 'owner'), (?1, ?3, 'member')",
                params![org, ann.0, bob.0],
            )?;
            conn.execute(
                "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2)",
                params![acme, bob.0],
            )?;
            let in_acme = |user| -> rusqlite::Result<Owner> {
                Ok(Owner {
                    user,
                    team: teams::usable(conn, user, acme)?.expect("may use it"),
                })
            };
            let bobs_in_acme = new(in_acme(bob)?)?;
            let anns_in_acme = new(in_acme(ann)?)?;
            conn.execute("DELETE FROM team_members WHERE team_id = ?1", [acme])?;
            assert_eq!(settings(conn, bobs_in_acme)?.team, None);
            let anns_team = settings(conn, anns_in_acme)?.team.unwrap();
            assert_eq!((anns_team.id, anns_team.manages), (acme, true));
            // An account's session can't be without a team.
            assert!(
                conn.execute(
                    "UPDATE chat_sessions SET team_id = NULL WHERE id = ?1",
                    [anns]
                )
                .is_err()
            );
            assert!(
                conn.execute(
                    "INSERT INTO chat_sessions (user_id, title, model) VALUES (?1, 't', 'a/b')",
                    [ann.0],
                )
                .is_err()
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    fn insert_call(
        conn: &Connection,
        session: i64,
        cost: Option<i64>,
        tokens: Option<(u32, u32)>,
    ) -> rusqlite::Result<()> {
        conn.execute(
            "INSERT INTO chat_entries
                 (session_id, kind, text, model, tool_calls, cost_nanos, prompt_tokens,
                  completion_tokens, provider, parent_id)
             VALUES (?1, 'assistant', 'ok', 'm', '[]', ?2, ?3, ?4, 'openrouter',
                     (SELECT head_id FROM chat_sessions WHERE id = ?1))",
            params![session, cost, tokens.map(|t| t.0), tokens.map(|t| t.1)],
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn spend_sums_one_sessions_calls_and_counts_the_unpriced() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let a = create(
                conn,
                owner(conn, ann),
                "a",
                "x/y",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?
            .id;
            let b = create(
                conn,
                owner(conn, ann),
                "b",
                "x/y",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?
            .id;
            insert_call(conn, a, Some(1_000), Some((100, 10)))?;
            insert_call(conn, a, Some(250), Some((200, 20)))?;
            insert_call(conn, a, None, None)?; // no cost, no tokens reported
            insert_call(conn, b, Some(9_999), Some((5, 5)))?;
            chat_store::insert_user(conn, a, "a user entry is not a call", None)?;

            assert_eq!(
                spend(conn, a)?,
                SessionSpend {
                    total: UsdNanos::from_nanos(1_250).unwrap(),
                    model_calls: 3,
                    unpriced_calls: 1,
                    prompt_tokens: 300,
                    completion_tokens: 30,
                    cached_tokens: 0,
                }
            );
            let empty = create(
                conn,
                owner(conn, ann),
                "c",
                "x/y",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?
            .id;
            assert_eq!(
                spend(conn, empty)?,
                SessionSpend {
                    total: UsdNanos::ZERO,
                    model_calls: 0,
                    unpriced_calls: 0,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    cached_tokens: 0,
                }
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn spend_sums_cached_tokens_counting_unreported_as_zero() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let a = create(
                conn,
                owner(conn, ann),
                "a",
                "x/y",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?
            .id;
            insert_call(conn, a, None, None)?;
            insert_call(conn, a, None, None)?;
            insert_call(conn, a, None, None)?;
            conn.execute(
                "UPDATE chat_entries SET cached_tokens = id * 10 WHERE id <> 2",
                [],
            )?;
            assert_eq!(spend(conn, a)?.cached_tokens, 10 + 30);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_call_list_is_newest_first_capped_and_one_sessions_own() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let a = create(
                conn,
                owner(conn, ann),
                "a",
                "x/y",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?
            .id;
            let b = create(
                conn,
                owner(conn, ann),
                "b",
                "x/y",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?
            .id;
            let total = MAX_LISTED_CALLS + 5;
            for _ in 0..total {
                insert_call(conn, a, Some(1), Some((1, 1)))?;
            }
            insert_call(conn, b, Some(1), Some((1, 1)))?;
            chat_store::insert_user(conn, a, "not a call", None)?;
            conn.execute(
                "UPDATE chat_entries SET provider = 'anthropic' WHERE id = ?1",
                [i64::from(total)],
            )?;

            let listed = calls(conn, a)?;
            assert_eq!(listed.len(), MAX_LISTED_CALLS as usize);
            assert_eq!(
                (listed[0].provider.as_str(), listed[1].provider.as_str()),
                ("anthropic", "openrouter")
            );
            assert!(listed.windows(2).all(|pair| pair[0].id > pair[1].id));
            // The five oldest calls fell off the end, and none of b's is in the list.
            assert_eq!(listed[0].id, i64::from(total));
            assert_eq!(listed.last().unwrap().id, 6);
            let full = context(conn, a, "x/y".into(), 0, 0, 8_192, None)?;
            assert_eq!(full.calls.len(), MAX_LISTED_CALLS as usize);
            assert_eq!(full.spend.model_calls, total);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn context_is_estimated_before_a_call_and_reported_after_it() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let id = create(
                conn,
                owner(conn, ann),
                "t",
                "x/y",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?
            .id;
            // 12 characters of user text and a 6-character notice that is never sent.
            chat_store::insert_user(conn, id, "twelve chars", None)?;
            chat_store::insert_notice(conn, id, "ignore")?;

            // 41 characters of system prompt is 11 tokens; 8 of tools is 2.
            let before = context(conn, id, "x/y".into(), 41, 8, 32_768, None)?;
            assert_eq!(before.system_prompt_tokens, 11);
            assert_eq!(before.tool_tokens, 2);
            assert_eq!(before.message_tokens, 3);
            assert_eq!(before.last_call, None);
            // The reserve is the session's reply limit. A window nobody lists is assumed, and
            // compaction comes at three quarters of it, or that reserve (at least 16,384) short
            // of it if sooner, as here.
            assert_eq!(before.output_reserve_tokens, 32_768);
            assert_eq!(
                (before.window_tokens, before.window_known),
                (compaction::UNKNOWN_WINDOW, false)
            );
            assert_eq!(
                before.compact_at_tokens,
                compaction::UNKNOWN_WINDOW - 32_768
            );
            assert_eq!(before.warn_at_tokens, [64_000, 76_800, 89_600]);
            assert_eq!(before.model, "x/y");
            let listed = context(conn, id, "x/y".into(), 41, 8, 8_192, Some(200_000))?;
            assert_eq!((listed.window_tokens, listed.window_known), (200_000, true));
            assert_eq!(listed.compact_at_tokens, 150_000);
            assert_eq!(listed.warn_at_tokens, [100_000, 120_000, 140_000]);
            // The account's own limits.
            conn.execute(
                "INSERT INTO director_settings (user_id, context_warn_tokens, context_compact_percent)
                 VALUES (?1, 50000, 90)",
                [ann.0],
            )?;
            let set = context(conn, id, "x/y".into(), 41, 8, 8_192, Some(200_000))?;
            assert_eq!(set.compact_at_tokens, 180_000);
            assert_eq!(
                set.warn_at_tokens,
                [50_000, 70_000, 90_000, 110_000, 130_000, 150_000, 170_000]
            );

            // A reply that reported 100 + 20 tokens: messages are the total minus the estimates.
            insert_call(conn, id, Some(5), Some((100, 20)))?;
            let after = context(conn, id, "x/y".into(), 41, 8, 8_192, None)?;
            assert_eq!(
                after.last_call,
                Some(CallTokens {
                    prompt_tokens: 100,
                    completion_tokens: 20
                })
            );
            assert_eq!(after.message_tokens, 120 - 11 - 2);
            assert_eq!(after.spend.model_calls, 1);

            // The newest call that reported tokens is the one used; one that didn't is skipped.
            insert_call(conn, id, Some(5), Some((300, 40)))?;
            insert_call(conn, id, None, None)?;
            let newest = context(conn, id, "x/y".into(), 41, 8, 8_192, None)?;
            assert_eq!(newest.last_call.unwrap().prompt_tokens, 300);
            assert_eq!(newest.spend.unpriced_calls, 1);

            // Estimates larger than the reported total leave 0, not an underflow.
            let tiny = context(conn, id, "x/y".into(), 4_000, 4_000, 8_192, None)?;
            assert_eq!(tiny.message_tokens, 0);
            Ok(())
        })
        .await
        .unwrap();
    }
}
