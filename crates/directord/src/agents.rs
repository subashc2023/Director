//! Agents that hire agents (`plans/foreman.md`): how deep an agent is, the machines it may name,
//! the agents it hired, and the report a hired agent's turn sends the agent that hired it. The
//! turns, and the briefs and reports that start them, are `chat`'s.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use ts_rs::TS;

use crate::auth::UserId;
use crate::chat_completions::ToolCall;
use crate::chat_store::{self, PATH};
use crate::ledger::SPEND;
use crate::machines::{self, OnMachine, SharedMachine};
use crate::money::{UsdNanos, money_from_nanos};
use crate::sentinel::{Stage, Verdict, cut};
use crate::sessions::{self, AgentRef, Paused, Role};

/// Most levels of agents below the Director: managers on the first five, workers on any of the six.
/// Budgets roll up the tree and are checked before every call, so depth doesn't widen spend.
pub const MAX_DEPTH: u32 = 6;
/// Most levels a manager may be on: its workers need one more.
pub const MAX_MANAGER_DEPTH: u32 = MAX_DEPTH - 1;
/// Longest report, in characters; the rest is cut, saying how much.
pub const MAX_REPORT_CHARS: usize = 20_000;
/// What `agents_overview` calls the server's own disk, and `agents_delegate` takes for it.
pub const THIS_COMPUTER: &str = "this computer";

/// Whether an agent of `role` may hire: the Director or a manager. A worker does its job itself.
pub fn hires(role: Option<Role>) -> bool {
    matches!(role, Some(Role::Foreman | Role::Manager))
}

/// Whether an agent of `role` may be hired on level `depth` below the tree's top (1 for the
/// Director's own agents). The error is for the model that asked.
pub fn check_depth(depth: u32, role: Role) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!(
            "agents go at most {MAX_DEPTH} levels below the Director, and this one would be on \
             level {depth}: do the job yourself"
        ));
    }
    if role == Role::Manager && depth > MAX_MANAGER_DEPTH {
        return Err("a manager this deep couldn't hire workers of its own: hire a worker".into());
    }
    Ok(())
}

/// How many agents are above session `id`: 0 for a chat nobody hired.
pub fn depth(conn: &Connection, id: i64) -> rusqlite::Result<u32> {
    // `ancestors` counts the session itself.
    let above = sessions::ancestors(conn, id)?.len() - 1;
    Ok(u32::try_from(above).unwrap_or(u32::MAX))
}

/// `user`'s machine called `name`, as `agents_overview` lists it.
pub fn machine_named(
    conn: &Connection,
    user: UserId,
    name: &str,
) -> rusqlite::Result<Option<OnMachine>> {
    conn.query_row(
        "SELECT id, name, os FROM machines WHERE user_id = ?1 AND name = ?2 ORDER BY id LIMIT 1",
        params![user.0, name],
        |row| {
            Ok(OnMachine {
                id: row.get(0)?,
                name: row.get(1)?,
                os: row.get(2)?,
            })
        },
    )
    .optional()
}

/// How an agent names a machine whose models it may run on (`agents_overview`, `agents_delegate`'s
/// `on`): one of its account's by name, one shared with its team as `gufo (Ana)`, so neither is
/// taken for the other.
pub fn shared_label(shared: &SharedMachine) -> String {
    format!("{} ({})", shared.machine.name, shared.owner_name)
}

/// The machines shared with team `team` whose models an agent of `user`'s there may run on, its
/// account's own left out, as `machines::shared_with` lists them.
pub fn shared_machines(
    conn: &Connection,
    user: UserId,
    team: i64,
) -> rusqlite::Result<Vec<SharedMachine>> {
    let mut shared = machines::shared_with(conn, user, team)?;
    shared.retain(|machine| machine.owner != user);
    Ok(shared)
}

/// The machine `on` names for a model of an agent of `user`'s in team `team`, as `agents_overview`
/// lists it: one of `user`'s by name (`machine_named`), else one shared with the team by its label.
pub fn model_machine_named(
    conn: &Connection,
    user: UserId,
    team: i64,
    on: &str,
) -> rusqlite::Result<Option<OnMachine>> {
    if let Some(own) = machine_named(conn, user, on)? {
        return Ok(Some(own));
    }
    Ok(shared_machines(conn, user, team)?
        .into_iter()
        .find(|shared| shared_label(shared) == on)
        .map(|shared| shared.machine))
}

/// `machine`'s name as an agent of `user`'s in team `team` sees it: its own name for one of
/// `user`'s, `shared_label` for one shared with the team.
pub fn machine_label(
    conn: &Connection,
    user: UserId,
    team: i64,
    machine: &OnMachine,
) -> rusqlite::Result<String> {
    Ok(shared_machines(conn, user, team)?
        .iter()
        .find(|shared| shared.machine.id == machine.id)
        .map_or_else(|| machine.name.clone(), shared_label))
}

/// Session `id` as an agent, and the agent that hired it; `None` for a plain chat.
pub fn agent(conn: &Connection, id: i64) -> rusqlite::Result<Option<(AgentRef, Option<i64>)>> {
    conn.query_row(
        "SELECT id, title, role, parent_id FROM chat_sessions
         WHERE id = ?1 AND role IS NOT NULL",
        [id],
        |row| Ok((crate::sessions::agent_from_row(row)?, row.get("parent_id")?)),
    )
    .optional()
}

/// The agents session `id` hired, oldest first.
pub fn hired_by(conn: &Connection, id: i64) -> rusqlite::Result<Vec<AgentRef>> {
    conn.prepare_cached(
        "SELECT id, title, role FROM chat_sessions WHERE parent_id = ?1 ORDER BY id",
    )?
    .query_map([id], crate::sessions::agent_from_row)?
    .collect()
}

/// Why a tool call waits for a decision (`chat::CallStep::Waiting`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Its tool's policy is ask.
    Policy,
    /// The sentinel's review left it to the user.
    SentinelReferral,
    /// It touches what only the user may allow: a name the machine protects (a file tool's ask
    /// may be for that or for its policy, and doesn't say, so it counts here), a path outside a
    /// harness worker's folders, the wiki pages that shape every agent, or the user's own notes.
    Protected,
}

impl Ask {
    /// Whether an ask for this reason goes to the asker's hirer first, as `asks_go_to` says.
    pub fn goes_up(self, asks_go_to: crate::director::AsksGoTo) -> bool {
        self != Ask::Protected && asks_go_to == crate::director::AsksGoTo::Hirer
    }
}

/// Who holds the decision on a waiting call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    User,
    Agent(i64),
}

impl Holder {
    /// As `chat_sessions.awaiting_with` stores it.
    pub fn agent(self) -> Option<i64> {
        match self {
            Holder::User => None,
            Holder::Agent(id) => Some(id),
        }
    }
}

/// How an ask sent up starts, in the chat of the agent that holds it.
pub const ASK: &str = "Ask from ";
/// What follows the asker's name in an ask, before the call it waits on.
pub const ASK_FOR: &str = ": it waits for a decision on ";
/// How the notice of a pass starts, in the asker's chat.
pub const PASSED: &str = "Passed up by ";
/// Longest a call's arguments are shown in an ask, in characters.
const ASK_ARGUMENTS_CHARS: usize = 2_000;

/// Session `asker`'s turn stops on `call` for `ask`: records who holds the decision, and when that
/// is an agent, queues the ask in its chat (`ask_text`), which the caller wakes once the turn ends
/// (`Chat::report`). The ask goes to the asker's hirer, or the first above it that may decide
/// (`decider_from`), unless it is the user's alone or the account sends asks to the user
/// (`Ask::goes_up`). Call it in a transaction.
pub fn wait(conn: &Connection, asker: i64, call: &ToolCall, ask: Ask) -> rusqlite::Result<Holder> {
    let (user, hirer): (i64, Option<i64>) = conn.query_row(
        "SELECT user_id, parent_id FROM chat_sessions WHERE id = ?1",
        [asker],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let holder = if ask.goes_up(crate::director::asks_go_to(conn, UserId(user))?) {
        decider_from(conn, hirer)?
    } else {
        Holder::User
    };
    crate::sessions::set_awaiting(conn, asker, &call.id, holder.agent())?;
    if let Holder::Agent(holder) = holder {
        chat_store::queue_from(conn, holder, asker, &ask_text(conn, asker, call)?)?;
    }
    Ok(holder)
}

/// The first agent from `start` up that may decide an ask: one that hires, offered
/// `agents_decide` and not denied it; the user above them all.
pub fn decider_from(conn: &Connection, start: Option<i64>) -> rusqlite::Result<Holder> {
    let mut next = start;
    while let Some(id) = next {
        let settings = crate::sessions::settings(conn, id)?;
        if hires(settings.role)
            && !settings.tools.is_hidden("agents")
            && settings.tools.policy("agents_decide") != crate::tools::Policy::Deny
        {
            return Ok(Holder::Agent(id));
        }
        next = settings.parent;
    }
    Ok(Holder::User)
}

/// The ask that agent `asker`'s waiting `call` sends up: who asks, the call and where it runs, why
/// it asks, who passed it up so far, and how to answer.
pub fn ask_text(conn: &Connection, asker: i64, call: &ToolCall) -> rusqlite::Result<String> {
    let settings = crate::sessions::settings(conn, asker)?;
    let named = |id: i64| -> rusqlite::Result<String> {
        Ok(agent(conn, id)?.map_or_else(|| format!("chat #{id}"), |(agent, _)| agent.to_string()))
    };
    let who = match settings.parent {
        Some(hirer) => format!("{}, hired by {}", named(asker)?, named(hirer)?),
        None => named(asker)?,
    };
    let machine = settings
        .machine
        .as_ref()
        .map_or_else(|| THIS_COMPUTER.to_owned(), |machine| machine.name.clone());
    let place = match settings.folders.first() {
        Some(folder) => format!(" on {machine} in {folder}"),
        None => String::new(),
    };
    // Worded for the agent that decides. Why no review could be made (no key, no team, an error)
    // is the user's to fix, and the user's ask card says it.
    let why = match crate::sentinel::review_of(conn, asker, &call.id)? {
        Some(review) if review.verdict == Verdict::AskUser && review.stage == Stage::Unreviewed => {
            "the call is reviewed before it runs, and no review could be made".to_owned()
        }
        // The reviewer's reason is a sentence, and the line ends with a period of its own.
        Some(review) if review.verdict == Verdict::AskUser => format!(
            "the sentinel's reviewer didn't decide it: {}",
            review.reason.trim_end_matches('.')
        ),
        _ => format!("its tool settings ask before each {}", call.name),
    };
    let mut text = format!(
        "{ASK}{who}{ASK_FOR}{} {}{place}.\nWhy it asks: {why}.",
        call.name,
        cut(&call.arguments, ASK_ARGUMENTS_CHARS)
    );
    for pass in passes(conn, asker)? {
        text.push('\n');
        text.push_str(&pass);
    }
    text.push_str(&format!(
        "\nDecide with agents_decide {{\"agent\": {asker}, \"call\": {}, \"decision\": \"allow\", \
         \"deny\" or \"pass\", \"note\": \"why\"}}: allow what its brief needs and you would do \
         yourself; deny what it shouldn't do, saying why; pass anything irreversible, \
         outward-facing, spending money, touching secrets or outside the brief.",
        serde_json::Value::from(call.id.as_str())
    ));
    Ok(text)
}

/// What happened to the ask session `id` waits on so far: the notices since its newest reply
/// (the one with the waiting call), oldest first, such as who passed it up and why. Notices aren't
/// sent to the model.
pub fn ask_notes(conn: &Connection, id: i64) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(
        "SELECT text FROM chat_entries
         WHERE session_id = ?1 AND kind = 'notice'
           AND id > (SELECT COALESCE(MAX(id), 0) FROM chat_entries
                     WHERE session_id = ?1 AND kind = 'assistant')
         ORDER BY id",
    )?
    .query_map([id], |row| row.get::<_, Option<String>>(0))?
    .filter_map(Result::transpose)
    .collect()
}

/// The passes in `ask_notes`.
fn passes(conn: &Connection, id: i64) -> rusqlite::Result<Vec<String>> {
    Ok(ask_notes(conn, id)?
        .into_iter()
        .filter(|note| note.starts_with(PASSED))
        .collect())
}

/// Whether `holder` holds agent `agent`'s ask on `call_id` now. The change checks again
/// (`decided`, `passed`), so a stale answer never counts.
pub fn holds(conn: &Connection, holder: i64, agent: i64, call_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM chat_sessions
                        WHERE id = ?1 AND awaiting_call_id = ?2 AND awaiting_with = ?3)",
        params![agent, call_id, holder],
        |row| row.get(0),
    )
}

/// Ends agent `agent`'s wait on `call_id` if `holder` still holds it, in the caller's transaction;
/// whether it did. The compare and the change are one statement, so of two answers only one
/// counts, the user's included.
pub fn decided(
    conn: &Connection,
    holder: i64,
    agent: i64,
    call_id: &str,
) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "UPDATE chat_sessions SET awaiting_call_id = NULL, awaiting_with = NULL
         WHERE id = ?1 AND awaiting_call_id = ?2 AND awaiting_with = ?3",
        params![agent, call_id, holder],
    )? == 1)
}

/// Moves agent `agent`'s ask on `call_id` from `holder` to `to` if `holder` still holds it, in the
/// caller's transaction; whether it did.
pub fn passed(
    conn: &Connection,
    holder: i64,
    agent: i64,
    call_id: &str,
    to: Holder,
) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "UPDATE chat_sessions SET awaiting_with = ?4
         WHERE id = ?1 AND awaiting_call_id = ?2 AND awaiting_with = ?3",
        params![agent, call_id, holder, to.agent()],
    )? == 1)
}

/// The agent that holds session `id`'s ask, while it waits on one an agent holds.
pub fn ask_holder(conn: &Connection, id: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT awaiting_with FROM chat_sessions WHERE id = ?1 AND awaiting_call_id IS NOT NULL",
        [id],
        |row| row.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// Whether session `id` waits on an ask held above `hirer`, its hirer: by the user, or an agent
/// higher up. Its hirer then has nothing to report until that ask is decided.
pub fn waits_above(conn: &Connection, id: i64, hirer: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM chat_sessions
                        WHERE id = ?1 AND awaiting_call_id IS NOT NULL
                          AND (awaiting_with IS NULL OR awaiting_with <> ?2))",
        params![id, hirer],
        |row| row.get(0),
    )
}

/// An ask the user holds, for the Agents page (`GET /api/agents`).
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct HeldAsk {
    /// The chat whose call waits: an agent, or a chat with the Director.
    pub session: i64,
    pub title: String,
    pub role: Option<Role>,
    pub call_id: String,
    pub tool: String,
    /// The call's arguments as the model wrote them, cut at 2,000 characters.
    pub arguments: String,
    /// The sentinel's review, when it is what left the call to the user.
    pub review: Option<crate::sentinel::ToolReview>,
    /// What happened to the ask so far, oldest first: who passed it up, and why.
    pub notes: Vec<String>,
}

/// The asks `user` holds, in any of their chats, oldest first. An agent archived, or below one
/// that is, holds none that need them (`sessions::archived_in_chain`).
pub fn held_asks(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<HeldAsk>> {
    let waiting: Vec<(i64, String, String)> = conn
        .prepare_cached(
            "SELECT id, title, awaiting_call_id FROM chat_sessions
             WHERE user_id = ?1 AND awaiting_call_id IS NOT NULL AND awaiting_with IS NULL
             ORDER BY id",
        )?
        .query_map([user.0], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut asks = Vec::new();
    for (session, title, call_id) in waiting {
        if sessions::archived_in_chain(conn, session)? {
            continue;
        }
        let call = chat_store::unanswered_calls(conn, session)?
            .into_iter()
            .map(|(_, call)| call)
            .find(|call| call.id == call_id);
        let Some(call) = call else { continue };
        let review = crate::sentinel::review_of(conn, session, &call_id)?
            .filter(|review| review.verdict == crate::sentinel::Verdict::AskUser);
        asks.push(HeldAsk {
            session,
            title,
            role: agent(conn, session)?.map(|(agent, _)| agent.role),
            call_id,
            tool: call.name,
            arguments: cut(&call.arguments, ASK_ARGUMENTS_CHARS),
            review,
            notes: ask_notes(conn, session)?,
        });
    }
    Ok(asks)
}

/// What the Agents page shows (`GET /api/agents`): the account's board, and the asks the user
/// holds.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct AgentsPage {
    pub board: Board,
    pub asks: Vec<HeldAsk>,
}

/// Most agents `board` lists; it counts the rest.
pub const BOARD_ROWS: usize = 200;
/// An idle agent with no entry for this many days, and nothing newer below it, is counted on the
/// board rather than listed.
pub const BOARD_IDLE_DAYS: u32 = 7;
/// Longest `BoardAgent::last_report`, in characters.
const LAST_REPORT_CHARS: usize = 600;
/// How many of an agent's newest calls `BoardAgent::cache_percent` covers.
const CACHE_CALLS: u32 = 20;

/// Whose agents `board` lists.
#[derive(Clone, Copy, Debug)]
pub enum Scope {
    /// Every tree of the account's: each manager the user started, each chat with the Director
    /// that hired anyone, and every agent below them.
    Account(UserId),
    /// Every agent below session `id`, not it.
    Below(i64),
    /// Session `id`, a chat the user started, and every agent below it, whatever their age: the
    /// idle cut-off doesn't apply (`BOARD_IDLE_DAYS`), since an old agent is still part of its
    /// tree's history. The first `BOARD_ROWS` are listed all the same.
    Tree(i64),
}

/// What an agent on the board is doing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BoardState {
    /// A turn of its runs.
    Working,
    /// It waits for a decision on tool call `call_id`, held by agent `held_by`, or by the user
    /// when `null`.
    Asking {
        call_id: String,
        held_by: Option<i64>,
    },
    Paused {
        why: Paused,
    },
    /// It waits for its timer or a background command (`sessions::waiting`).
    Waiting,
    Idle,
}

/// An agent as the board lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct BoardAgent {
    pub id: i64,
    /// The agent that hired it; `null` for a chat the user started (the Director or a project's
    /// manager), a tree's top.
    pub hired_by: Option<i64>,
    /// How many agents are above it: 0 for a chat the user started.
    pub level: u32,
    pub role: Role,
    /// The type it was hired as; `null` for a chat the user started and an agent hired before
    /// types.
    pub agent_type: Option<String>,
    pub title: String,
    pub provider: String,
    pub model: String,
    /// The machine its folders are on, by name; `null`: this computer, or no folders.
    pub machine: Option<String>,
    /// Its folders, as stored; the first is its project, for a manager.
    pub folders: Vec<String>,
    pub state: BoardState,
    /// The user archived it, which stopped it and every agent below it. Those below aren't
    /// marked: they are with it (`sessions::archived_in_chain`).
    pub archived: bool,
    /// Its task list (`tasks_update`), as it last set it; empty before it has one.
    pub tasks: Vec<crate::tasks::Task>,
    /// Its budget, or for a chat the user started, its allowance per message; `null` without one.
    pub budget: Option<UsdNanos>,
    /// What it and every agent below it spent against `budget`.
    pub spent: Option<UsdNanos>,
    /// When its newest entry was stored, else when it was made. UTC, RFC 3339.
    pub last_active: String,
    /// The first paragraph of the answer in its newest report to its hirer, or how it stopped, cut
    /// at 600 characters.
    pub last_report: Option<String>,
    /// How full its context is; `null` with no call since its last compaction.
    pub context: Option<BoardContext>,
    /// The share of its last 20 calls' prompt tokens read from the cache, in percent; `null`
    /// before any call.
    pub cache_percent: Option<u8>,
}

/// How full an agent's context is (`BoardAgent::context`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct BoardContext {
    /// What it held after its newest call since its last compaction, in tokens: that call's
    /// prompt and reply (`chat_store::newest_call_tokens`).
    pub tokens: u32,
    /// Its model's window, in tokens, when its provider lists it; filled by `GET /api/agents`, as
    /// the context panel finds it.
    pub window: Option<u32>,
}

/// Every agent in a `Scope`, with what each is doing: `agents_overview` and `GET /api/agents`.
#[derive(Debug, Default, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct Board {
    /// Each tree depth first: its top, then each agent followed by the agents it hired, oldest
    /// hire first. The account's trees go most recently active first.
    pub agents: Vec<BoardAgent>,
    /// Agents left out as idle for `BOARD_IDLE_DAYS` days with nothing newer below them, those
    /// below them included.
    pub idle_left_out: u32,
    /// Agents left out past the first `BOARD_ROWS`.
    pub past_the_cap: u32,
}

/// A row of the board's query, before the tree is laid out.
struct Found {
    agent: BoardAgent,
    /// Its newest entry, or its making, is `BOARD_IDLE_DAYS` old.
    old: bool,
}

/// The board of `scope`. `busy` are the sessions a turn runs in now, which only the running
/// turns know. Reads at most `BOARD_ROWS` agents' budgets and reports.
pub fn board(conn: &Connection, scope: Scope, busy: &HashSet<i64>) -> rusqlite::Result<Board> {
    const SELECT: &str = "SELECT s.id, s.parent_id, s.role, s.title, s.agent_type, s.provider,
               s.model, m.name AS machine, s.folders, s.paused, s.awaiting_call_id,
               s.awaiting_with, s.created_at, s.archived_at IS NOT NULL AS archived, s.tasks,
               (SELECT created_at FROM chat_entries WHERE session_id = s.id
                ORDER BY id DESC LIMIT 1) AS newest,
               EXISTS (SELECT 1 FROM chat_timers WHERE session_id = s.id)
               OR EXISTS (SELECT 1 FROM shell_jobs WHERE session_id = s.id AND ended_at IS NULL)
                   AS waiting
        FROM chat_sessions s LEFT JOIN machines m ON m.id = s.machine_id";
    // Timestamps are all RFC 3339 UTC with milliseconds, so they compare as text.
    const OLD: &str = "SELECT *, COALESCE(newest, created_at)
                              < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2) AS old FROM";
    let (sql, key, top_level) = match scope {
        // A chat with the Director that hired no one is just a chat, unless a schedule started
        // it: nobody watched it start. A manager the user started is listed from the start, as
        // its project's.
        Scope::Account(user) => (
            format!(
                "{OLD} ({SELECT} WHERE s.user_id = ?1 AND s.role IS NOT NULL
                   AND (s.parent_id IS NOT NULL OR s.role = 'manager' OR s.schedule_id IS NOT NULL
                        OR EXISTS (SELECT 1 FROM chat_sessions c WHERE c.parent_id = s.id)))"
            ),
            user.0,
            0,
        ),
        Scope::Below(id) => (
            format!(
                "WITH RECURSIVE down(id) AS (
                     SELECT id FROM chat_sessions WHERE parent_id = ?1
                     UNION ALL
                     SELECT c.id FROM chat_sessions c JOIN down ON c.parent_id = down.id
                 )
                 {OLD} ({SELECT} WHERE s.id IN down)"
            ),
            id,
            depth(conn, id)? + 1,
        ),
        Scope::Tree(id) => (
            format!(
                "WITH RECURSIVE {DOWN} {OLD} ({SELECT} WHERE s.id IN (SELECT id FROM down))",
                DOWN = sessions::DOWN
            ),
            id,
            0,
        ),
    };
    let cutoff = format!("-{BOARD_IDLE_DAYS} days");
    let mut found: Vec<Found> = conn
        .prepare(&sql)?
        .query_map(params![key, cutoff], |row| {
            let id: i64 = row.get("id")?;
            let created: String = row.get("created_at")?;
            let newest: Option<String> = row.get("newest")?;
            let paused = crate::sessions::paused_from_row(row)?;
            let awaiting: Option<String> = row.get("awaiting_call_id")?;
            let with: Option<i64> = row.get("awaiting_with")?;
            let state = board_state(
                busy.contains(&id),
                awaiting.map(|call_id| (call_id, with)),
                paused,
                row.get("waiting")?,
            );
            Ok(Found {
                agent: BoardAgent {
                    id,
                    hired_by: row.get("parent_id")?,
                    level: 0,
                    role: crate::sessions::agent_from_row(row)?.role,
                    agent_type: row
                        .get::<_, Option<String>>("agent_type")?
                        .map(|json| crate::sessions::hired_as_name(&json))
                        .transpose()?,
                    title: row.get("title")?,
                    provider: row.get("provider")?,
                    model: row.get("model")?,
                    machine: row.get("machine")?,
                    folders: crate::sessions::folders_from_row(row)?,
                    state,
                    archived: row.get("archived")?,
                    tasks: crate::tasks::parse_stored(row.get("tasks")?)?,
                    budget: None,
                    spent: None,
                    last_active: newest.unwrap_or(created),
                    last_report: None,
                    context: None,
                    cache_percent: None,
                },
                old: row.get("old")?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let top = match scope {
        Scope::Account(_) | Scope::Tree(_) => None,
        Scope::Below(id) => Some(id),
    };
    if matches!(scope, Scope::Tree(_)) {
        for row in &mut found {
            row.old = false;
        }
    }
    let mut board = lay_out(found, top, top_level);
    for agent in &mut board.agents {
        if let Some((budget, spent)) = crate::budget::own(conn, agent.id)? {
            agent.budget = Some(budget);
            agent.spent = Some(spent);
        }
        if let Some(hirer) = agent.hired_by {
            agent.last_report = newest_report(conn, agent.id, hirer)?;
        }
        agent.context =
            chat_store::newest_call_tokens(conn, agent.id)?.map(|tokens| BoardContext {
                tokens,
                window: None,
            });
        agent.cache_percent = cache_percent(conn, agent.id)?;
    }
    Ok(board)
}

/// The share of agent `id`'s last `CACHE_CALLS` calls' prompt tokens read from the cache, in
/// percent, rounded; `None` before a call that reported its prompt. Every prompt token counts,
/// the cached ones among them (`Completion::prompt_tokens`).
fn cache_percent(conn: &Connection, id: i64) -> rusqlite::Result<Option<u8>> {
    let (cached, prompt): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT SUM(COALESCE(cached_tokens, 0)), SUM(prompt_tokens) FROM (
             SELECT cached_tokens, prompt_tokens FROM chat_entries
             WHERE session_id = ?1 AND kind = 'assistant' AND prompt_tokens > 0
             ORDER BY id DESC LIMIT ?2)",
        params![id, CACHE_CALLS],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(match (cached, prompt) {
        (Some(cached), Some(prompt)) if prompt > 0 => {
            let percent = (cached.clamp(0, prompt) * 100 + prompt / 2) / prompt;
            Some(u8::try_from(percent).unwrap_or(100))
        }
        _ => None,
    })
}

/// What an agent is doing, by precedence: a running turn, an ask waiting, a pause, a timer or
/// background command, else nothing.
fn board_state(
    busy: bool,
    awaiting: Option<(String, Option<i64>)>,
    paused: Option<Paused>,
    waiting: bool,
) -> BoardState {
    match (busy, awaiting, paused) {
        (true, ..) => BoardState::Working,
        (false, Some((call_id, held_by)), _) => BoardState::Asking { call_id, held_by },
        (false, None, Some(why)) => BoardState::Paused { why },
        (false, None, None) if waiting => BoardState::Waiting,
        (false, None, None) => BoardState::Idle,
    }
}

/// The board of `found`, the rows of one scope: the trees whose tops are the rows hired by `top`
/// (by nobody, for an account), on level `top_level`. A stale agent (idle, old, and everything
/// below it stale) is counted with its tree rather than listed, and so is every agent past the
/// first `BOARD_ROWS`.
fn lay_out(found: Vec<Found>, top: Option<i64>, top_level: u32) -> Board {
    let mut hires: HashMap<Option<i64>, Vec<usize>> = HashMap::new();
    for (index, row) in found.iter().enumerate() {
        hires.entry(row.agent.hired_by).or_default().push(index);
    }
    for list in hires.values_mut() {
        list.sort_by_key(|&index| found[index].agent.id);
    }
    // Memoised over the tree: whether a row and everything below it is stale, how many rows the
    // subtree holds, and its newest activity.
    fn walk(
        index: usize,
        found: &[Found],
        hires: &HashMap<Option<i64>, Vec<usize>>,
        facts: &mut Vec<Option<(bool, u32, String)>>,
    ) -> (bool, u32, String) {
        if let Some(known) = &facts[index] {
            return known.clone();
        }
        let row = &found[index];
        let mut stale = row.old && row.agent.state == BoardState::Idle;
        let mut size = 1;
        let mut newest = row.agent.last_active.clone();
        for &child in hires.get(&Some(row.agent.id)).into_iter().flatten() {
            let (child_stale, child_size, child_newest) = walk(child, found, hires, facts);
            stale &= child_stale;
            size += child_size;
            newest = newest.max(child_newest);
        }
        facts[index] = Some((stale, size, newest.clone()));
        (stale, size, newest)
    }
    let mut facts = vec![None; found.len()];
    let mut tops = hires.get(&top).cloned().unwrap_or_default();
    for &index in &tops {
        walk(index, &found, &hires, &mut facts);
    }
    if top.is_none() {
        // The account's trees: most recently active first, then the newest.
        tops.sort_by(|&a, &b| {
            let newest = |index: usize| facts[index].as_ref().map(|fact| fact.2.clone());
            newest(b)
                .cmp(&newest(a))
                .then(found[b].agent.id.cmp(&found[a].agent.id))
        });
    }
    let mut board = Board::default();
    let mut order = Vec::new();
    let mut stack: Vec<(usize, u32)> = tops.iter().rev().map(|&i| (i, top_level)).collect();
    while let Some((index, level)) = stack.pop() {
        let (stale, size, _) = walk(index, &found, &hires, &mut facts);
        if stale {
            board.idle_left_out += size;
            continue;
        }
        order.push((index, level));
        for &child in hires
            .get(&Some(found[index].agent.id))
            .into_iter()
            .flatten()
            .rev()
        {
            stack.push((child, level + 1));
        }
    }
    let listed = order.len().min(BOARD_ROWS);
    board.past_the_cap = u32::try_from(order.len() - listed).unwrap_or(u32::MAX);
    let mut rows: Vec<Option<Found>> = found.into_iter().map(Some).collect();
    board.agents = order
        .into_iter()
        .take(listed)
        .filter_map(|(index, level)| {
            rows[index]
                .take()
                .map(|row| BoardAgent { level, ..row.agent })
        })
        .collect();
    board
}

pub use self::checked::{Hire, Readable, hire, readable};

/// Agent ids a model names in a tool call, as values only their checks make
/// (`plans/ownership-by-type.md`): the fields are private to this module.
mod checked {
    use rusqlite::{Connection, OptionalExtension, params};

    /// An agent session `reader` may read (`readable`).
    #[derive(Debug, Clone, Copy)]
    pub struct Readable {
        id: i64,
    }

    impl Readable {
        pub fn id(self) -> i64 {
            self.id
        }
    }

    /// An agent session `hirer` hired itself (`hire`).
    #[derive(Debug, Clone, Copy)]
    pub struct Hire {
        id: i64,
    }

    impl Hire {
        pub fn id(self) -> i64 {
            self.id
        }
    }

    /// Agent `agent`, if session `reader` may read its conversation (`history_search`,
    /// `history_read`): a chat with the Director (`director`), any agent its account hired, in
    /// any of its chats; any other agent, one below it. Never another account's, nor a chat with
    /// the Director, which shares nothing with another but notes, settings and the wiki.
    pub fn readable(
        conn: &Connection,
        reader: i64,
        director: bool,
        agent: i64,
    ) -> rusqlite::Result<Option<Readable>> {
        let found: bool = if director {
            conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM chat_sessions a JOIN chat_sessions r ON r.id = ?1
                                WHERE a.id = ?2 AND a.user_id = r.user_id
                                  AND a.parent_id IS NOT NULL)",
                params![reader, agent],
                |row| row.get(0),
            )?
        } else {
            conn.query_row(
                "WITH RECURSIVE down(id) AS (
                     SELECT id FROM chat_sessions WHERE parent_id = ?1
                     UNION ALL
                     SELECT c.id FROM chat_sessions c JOIN down ON c.parent_id = down.id
                 )
                 SELECT EXISTS (SELECT 1 FROM down WHERE id = ?2)",
                params![reader, agent],
                |row| row.get(0),
            )?
        };
        Ok(found.then_some(Readable { id: agent }))
    }

    /// Agent `agent`, if session `hirer` hired it (`agents_delegate` with an `agent`, and the
    /// model it moves the hire to).
    pub fn hire(conn: &Connection, hirer: i64, agent: i64) -> rusqlite::Result<Option<Hire>> {
        let parent: Option<Option<i64>> = conn
            .query_row(
                "SELECT parent_id FROM chat_sessions WHERE id = ?1 AND role IS NOT NULL",
                [agent],
                |row| row.get(0),
            )
            .optional()?;
        Ok((parent == Some(Some(hirer))).then_some(Hire { id: agent }))
    }
}

/// The first paragraph of the answer in agent `id`'s newest report to `hirer`, else the report's
/// own first line ("… stopped without a final answer: …"), cut at `LAST_REPORT_CHARS`.
fn newest_report(conn: &Connection, id: i64, hirer: i64) -> rusqlite::Result<Option<String>> {
    let text: Option<String> = conn
        .query_row(
            "SELECT text FROM (
                 SELECT id, text, 1 AS queued FROM chat_queue
                 WHERE session_id = ?2 AND from_session_id = ?1 AND text NOT LIKE ?3 || '%'
                 UNION ALL
                 SELECT id, text, 0 FROM chat_entries
                 WHERE session_id = ?2 AND from_session_id = ?1 AND kind = 'user'
                   AND text NOT LIKE ?3 || '%'
             ) ORDER BY queued DESC, id DESC LIMIT 1",
            params![id, hirer, ASK],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(text.map(|text| cut(&report_paragraph(&text), LAST_REPORT_CHARS)))
}

/// A report's first paragraph worth showing: the answer's, past the "Report from …:" line it
/// starts with, its lines as written; else the report's own first line.
fn report_paragraph(text: &str) -> String {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    if first.starts_with(REPORT) {
        let answer: Vec<&str> = lines
            .skip_while(|line| line.trim().is_empty())
            .take_while(|line| !line.trim().is_empty())
            .collect();
        if !answer.is_empty() {
            return answer.join("\n").trim().to_owned();
        }
    }
    first.trim().to_owned()
}

/// At startup, before anything is served: repairs every turn the last process left running
/// (`chat_store::repair_interrupted`), and queues the report of each hired agent's among them for
/// the agent that hired it, saying how its turn stopped. The agents with messages waiting wake
/// once the server runs (`Chat::wake_agents`). How many turns were repaired. Call it in a
/// transaction.
pub fn repair_interrupted(conn: &Connection) -> rusqlite::Result<usize> {
    let repaired = chat_store::repair_interrupted(conn)?;
    for &id in &repaired {
        let Some((agent, Some(parent))) = agent(conn, id)? else {
            continue;
        };
        if let Some(text) = report(conn, &agent)? {
            chat_store::queue_from(conn, parent, id, &text)?;
        }
    }
    Ok(repaired.len())
}

/// An entry's id, text and tool calls, as `report` reads them.
type Entry = (i64, Option<String>, Option<String>);

/// What `agent`'s turn that just ended tells the agent that hired it: its final answer, or how
/// it stopped, cut at `MAX_REPORT_CHARS`. `None` while it waits for the user to decide on a tool
/// call: it reports when the turn Allow starts ends, or on Deny, which ends it.
pub fn report(conn: &Connection, agent: &AgentRef) -> rusqlite::Result<Option<String>> {
    let awaiting: Option<String> = conn.query_row(
        "SELECT awaiting_call_id FROM chat_sessions WHERE id = ?1",
        [agent.id],
        |row| row.get(0),
    )?;
    if awaiting.is_some() {
        return Ok(None);
    }
    let newest = |kind: &str| -> rusqlite::Result<Option<Entry>> {
        conn.query_row(
            &format!(
                "{PATH} SELECT id, text, tool_calls FROM chat_entries
                 WHERE id IN path AND kind = ?2 ORDER BY id DESC LIMIT 1"
            ),
            params![agent.id, kind],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
    };
    let reply = newest("assistant")?;
    let notice = newest("notice")?;
    // A notice after the last reply says how the turn stopped, unless it says only that the reply
    // hit its token limit: then the reply is still the answer, perhaps cut short.
    let after = notice
        .as_ref()
        .filter(|(notice, ..)| reply.as_ref().is_some_and(|(reply, ..)| notice > reply));
    let at_limit =
        after.is_some_and(|(_, text, _)| text.as_deref() == Some(chat_store::CUT_AT_LIMIT));
    let answer = match (&reply, after) {
        (Some(_), Some(_)) if !at_limit => None,
        (Some((_, Some(text), calls)), _) if calls.as_deref() == Some("[]") => Some(text.clone()),
        _ => None,
    };
    let text = match answer {
        Some(text) if at_limit => format!(
            "{REPORT}{agent}, whose reply hit the token limit and may be cut off:\n\n{text}"
        ),
        Some(text) => format!("{REPORT}{agent}:\n\n{text}"),
        None => {
            let why = notice
                .and_then(|(_, text, _)| text)
                .unwrap_or_else(|| "its turn ended".to_owned());
            format!(
                "{} stopped without a final answer: {why}",
                capitalized(agent)
            )
        }
    };
    Ok(Some(cut(&text, MAX_REPORT_CHARS)))
}

/// How a report with a final answer starts: one that doesn't start so says how its turn stopped.
const REPORT: &str = "Report from ";
/// How far back `track_record` looks, in days.
pub const TRACK_DAYS: u32 = 30;

/// How agents of one type on one model did: what an account learns of which model fits which job
/// (`plans/superagent.md`, Phase 3), for `agents_overview`.
#[derive(Debug, PartialEq)]
pub struct TrackRecord {
    /// The type's name; an agent hired before types counts as its plain role's.
    pub kind: String,
    pub provider: String,
    pub model: String,
    /// Agents hired.
    pub hired: u32,
    /// The reports they sent, one a job.
    pub reports: u32,
    /// Of those, the ones without a final answer.
    pub without_an_answer: u32,
    /// What they spent themselves, calls, reviews and their tools' paid work; their own agents'
    /// isn't counted.
    pub spent: UsdNanos,
}

/// `user`'s agents hired in the last `TRACK_DAYS` days, by type and model, most hired first. A
/// report is a user entry, or a queued message, from the agent in its hirer's chat.
///
/// `paid` filters `spend` by `IN hired` rather than by a correlated `session_id = h.id`, which
/// SQLite doesn't push into the view: it would scan every entry.
pub fn track_record(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<TrackRecord>> {
    conn.prepare_cached(&format!(
        "WITH hired AS (
             SELECT id, parent_id, provider, model,
                    COALESCE(json_extract(agent_type, '$.name'),
                             CASE role WHEN 'manager' THEN 'manager' ELSE 'worker' END) AS kind
             FROM chat_sessions
             WHERE user_id = ?1 AND parent_id IS NOT NULL
               AND created_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2)),
         reports AS (
             SELECT e.from_session_id AS agent, e.text FROM chat_entries e
             JOIN hired h ON h.id = e.from_session_id AND e.session_id = h.parent_id
             WHERE e.kind = 'user' AND e.text NOT LIKE ?4 || '%'
             UNION ALL
             SELECT q.from_session_id, q.text FROM chat_queue q
             JOIN hired h ON h.id = q.from_session_id AND q.session_id = h.parent_id
             WHERE q.text NOT LIKE ?4 || '%'),
         {SPEND},
         paid AS (
             SELECT session_id, SUM(cost) AS cost FROM spend
             WHERE session_id IN (SELECT id FROM hired) GROUP BY session_id)
         SELECT kind, provider, model, COUNT(*) AS hired,
                SUM((SELECT COUNT(*) FROM reports r WHERE r.agent = h.id)) AS reports,
                SUM((SELECT COUNT(*) FROM reports r
                     WHERE r.agent = h.id AND r.text NOT LIKE ?3 || '%')) AS short,
                SUM(COALESCE((SELECT cost FROM paid WHERE session_id = h.id), 0)) AS spent
         FROM hired h
         GROUP BY kind, provider, model
         ORDER BY hired DESC, kind, provider, model"
    ))?
    .query_map(
        params![user.0, format!("-{TRACK_DAYS} days"), REPORT, ASK],
        |row| {
            let spent: i64 = row.get("spent")?;
            Ok(TrackRecord {
                kind: row.get("kind")?,
                provider: row.get("provider")?,
                model: row.get("model")?,
                hired: row.get("hired")?,
                reports: row.get("reports")?,
                without_an_answer: row.get("short")?,
                spent: money_from_nanos(spent)?,
            })
        },
    )?
    .collect()
}

/// "Worker #12 (Fix the login form)".
fn capitalized(agent: &AgentRef) -> String {
    let named = agent.to_string();
    let mut chars = named.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => named,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_completions::{Completion, FinishReason, ToolCall};
    use crate::chat_store;

    #[test]
    fn managers_go_five_levels_below_the_foreman_and_workers_six() {
        for (depth, role, allowed) in [
            (1, Role::Manager, true),
            (5, Role::Manager, true),
            (6, Role::Manager, false),
            (6, Role::Worker, true),
            (7, Role::Worker, false),
        ] {
            assert_eq!(
                check_depth(depth, role).is_ok(),
                allowed,
                "{depth} {role:?}"
            );
        }
    }

    /// An account's track record counts each type on each model it hired in the last 30 days:
    /// its agents, their reports and those without an answer, and what they spent themselves.
    #[tokio::test]
    async fn the_track_record_counts_by_type_and_model_over_the_last_30_days() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let record = db
            .call(|conn| {
                use crate::sessions::tests::{insert_user, owner};
                let (ann, bob) = (insert_user(conn, "ann@example.com"), insert_user(conn, "bob@example.com"));
                let team = |user| owner(conn, user).team.id;
                let teams = [(ann.0, team(ann)), (bob.0, team(bob))];
                let team_of = |user: i64| teams.iter().find(|(u, _)| *u == user).unwrap().1;
                let committer = r#"{"name":"committer","source":"built in","prompt":"x"}"#;
                conn.execute(
                    "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos)
                     VALUES (1, ?1, ?2, 'Boss', 'm', 'foreman', 100),
                            (9, ?3, ?4, 'Bob', 'm', 'foreman', 100)",
                    params![ann.0, team_of(ann.0), bob.0, team_of(bob.0)],
                )?;
                for (id, user, model, kind, age) in [
                    (2, ann.0, "vendor/fast", Some(committer), "+0 days"),
                    (3, ann.0, "vendor/fast", Some(committer), "+0 days"),
                    // Hired before types: its plain role's.
                    (4, ann.0, "m", None, "+0 days"),
                    (5, ann.0, "vendor/fast", Some(committer), "-31 days"),
                    (6, bob.0, "vendor/fast", Some(committer), "+0 days"),
                ] {
                    let parent = if user == ann.0 { 1 } else { 9 };
                    conn.execute(
                        "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role,
                                                    budget_nanos, parent_id, agent_type, created_at)
                         VALUES (?1, ?2, ?3, 't', ?4, 'worker', 10, ?5, ?6,
                                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?7))",
                        params![id, user, team_of(user), model, parent, kind, age],
                    )?;
                }
                // Agent 2 answered, then stopped short; agent 3's report waits in the queue.
                chat_store::queue_from(conn, 1, 2, "Report from worker #2 (t):\n\nDone.")?;
                chat_store::queue_from(conn, 1, 2, "Worker #2 (t) stopped without a final answer")?;
                chat_store::deliver_queued(conn, 1)?;
                chat_store::queue_from(conn, 1, 3, "Report from worker #3 (t):\n\nDone.")?;
                // A brief to agent 2 is no report.
                chat_store::queue_from(conn, 2, 1, "Brief")?;
                chat_store::deliver_queued(conn, 2)?;
                let mut costly = reply(Some("x"), vec![]);
                costly.cost = Some(UsdNanos::from_nanos(1_500).unwrap());
                chat_store::insert_assistant(conn, 2, None, "openrouter", None, &costly)?;
                chat_store::insert_assistant(conn, 3, None, "openrouter", None, &costly)?;
                track_record(conn, ann)
            })
            .await
            .unwrap();
        let shown: Vec<(&str, &str, u32, u32, u32, i64)> = record
            .iter()
            .map(|r| {
                let (kind, model) = (r.kind.as_str(), r.model.as_str());
                (
                    kind,
                    model,
                    r.hired,
                    r.reports,
                    r.without_an_answer,
                    r.spent.nanos(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("committer", "vendor/fast", 2, 3, 1, 3_000),
                ("worker", "m", 1, 0, 0, 0),
            ]
        );
    }

    /// Inserts session `id` of `user`'s, hired by `parent` (a chat with the Director when
    /// `None`), made `age` ago ("-8 days").
    fn insert_agent(
        conn: &Connection,
        id: i64,
        user: UserId,
        parent: Option<i64>,
        role: &str,
        age: &str,
    ) {
        let team = crate::sessions::tests::owner(conn, user).team.id;
        conn.execute(
            "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos,
                                        parent_id, created_at)
             VALUES (?1, ?2, ?3, ?4, 'm', ?5, 1000, ?6, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?7))",
            params![id, user.0, team, format!("Agent {id}"), role, parent, age],
        )
        .unwrap();
    }

    fn ids_and_levels(board: &Board) -> Vec<(i64, u32)> {
        board
            .agents
            .iter()
            .map(|agent| (agent.id, agent.level))
            .collect()
    }

    /// A manager the user started is on the account's board from the start, as its project's,
    /// though it hired no one, and so is a schedule's run; a chat with the Director that hired no
    /// one isn't.
    #[tokio::test]
    async fn the_board_lists_a_manager_the_user_started_and_a_scheduled_run_before_they_hire() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let account = db
            .call(|conn| {
                let ann = crate::sessions::tests::insert_user(conn, "ann@example.com");
                insert_agent(conn, 1, ann, None, "manager", "+0 days");
                insert_agent(conn, 2, ann, None, "foreman", "+0 days");
                insert_agent(conn, 3, ann, None, "foreman", "+0 days");
                conn.execute(
                    "INSERT INTO schedules (id, user_id, team_id, name, spec, days, minute,
                                            budget_nanos, enabled, next_run_at)
                     SELECT 1, ?1, team_id, 'Nightly', '{\"text\":\"go\"}', 127, 0, 1, 0, NULL
                     FROM chat_sessions WHERE id = 3",
                    [ann.0],
                )?;
                conn.execute("UPDATE chat_sessions SET schedule_id = 1 WHERE id = 3", [])?;
                board(conn, Scope::Account(ann), &HashSet::new())
            })
            .await
            .unwrap();
        assert_eq!(ids_and_levels(&account), [(3, 0), (1, 0)]);
    }

    /// An account's board is every tree whose top hired anyone, depth first with hires oldest
    /// first; another account's agents never show. Below an agent, it is that agent's subtree.
    /// Each agent says what it does and the gist of its newest report.
    #[tokio::test]
    async fn the_board_lists_the_account_s_trees_and_a_manager_s_subtree() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let (account, below_manager, below_director) = db
            .call(|conn| {
                use crate::sessions::tests::insert_user;
                let (ann, bob) = (
                    insert_user(conn, "ann@example.com"),
                    insert_user(conn, "bob@example.com"),
                );
                insert_agent(conn, 1, ann, None, "foreman", "+0 days");
                insert_agent(conn, 2, ann, Some(1), "manager", "+0 days");
                insert_agent(conn, 3, ann, Some(2), "worker", "+0 days");
                insert_agent(conn, 4, ann, Some(1), "worker", "+0 days");
                // A chat that hired no one, and Bob's tree.
                insert_agent(conn, 7, ann, None, "foreman", "+0 days");
                insert_agent(conn, 9, bob, None, "foreman", "+0 days");
                insert_agent(conn, 10, bob, Some(9), "worker", "+0 days");
                crate::sessions::set_awaiting(conn, 3, "call-1", None)?;
                crate::sessions::pause(conn, 4, Paused::Budget)?;
                chat_store::queue_from(
                    conn,
                    2,
                    3,
                    "Report from worker #3 (t):\n\n  All tests pass.\nMore.\n\nLater.",
                )?;
                chat_store::deliver_queued(conn, 2)?;
                // Two calls of the worker's: its context is the newest's, its cache share both's.
                for (prompt, cached, completion) in [(1000, 0, 10), (3000, 2500, 20)] {
                    let call = Completion {
                        prompt_tokens: Some(prompt),
                        cached_tokens: Some(cached),
                        completion_tokens: Some(completion),
                        ..reply(Some("Working."), vec![])
                    };
                    chat_store::insert_assistant(conn, 3, None, "openrouter", None, &call)?;
                }
                chat_store::queue_from(
                    conn,
                    1,
                    4,
                    "Worker #4 (t) stopped without a final answer: out of budget\nx",
                )?;
                let busy = HashSet::from([2]);
                Ok((
                    board(conn, Scope::Account(ann), &busy)?,
                    board(conn, Scope::Below(2), &busy)?,
                    board(conn, Scope::Below(1), &busy)?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(ids_and_levels(&account), [(1, 0), (2, 1), (3, 2), (4, 1)]);
        assert_eq!(ids_and_levels(&below_manager), [(3, 2)]);
        assert_eq!(ids_and_levels(&below_director), [(2, 1), (3, 2), (4, 1)]);
        let states: Vec<&BoardState> = account.agents.iter().map(|agent| &agent.state).collect();
        assert_eq!(
            states,
            [
                &BoardState::Idle,
                &BoardState::Working,
                &BoardState::Asking {
                    call_id: "call-1".into(),
                    held_by: None
                },
                &BoardState::Paused {
                    why: Paused::Budget
                },
            ]
        );
        let reports: Vec<Option<&str>> = account
            .agents
            .iter()
            .map(|agent| agent.last_report.as_deref())
            .collect();
        assert_eq!(
            reports,
            [
                None,
                None,
                Some("All tests pass.\nMore."),
                Some("Worker #4 (t) stopped without a final answer: out of budget"),
            ]
        );
        let fill: Vec<(Option<u32>, Option<u8>)> = account
            .agents
            .iter()
            .map(|agent| {
                (
                    agent.context.as_ref().map(|c| c.tokens),
                    agent.cache_percent,
                )
            })
            .collect();
        // 2,500 of 4,000 prompt tokens cached.
        assert_eq!(
            fill,
            [
                (None, None),
                (None, None),
                (Some(3020), Some(63)),
                (None, None)
            ]
        );
        let worker = &account.agents[2];
        assert_eq!(
            (
                worker.hired_by,
                worker.role,
                worker.budget.map(UsdNanos::nanos)
            ),
            (Some(2), Role::Worker, Some(1000))
        );
        assert_eq!((account.idle_left_out, account.past_the_cap), (0, 0));
    }

    /// An idle agent with nothing for a week, and nothing newer below it, is counted with its
    /// tree; one that waits on a timer isn't idle. The account's most recently active tree goes
    /// first. Past the first 200, agents are counted.
    #[tokio::test]
    async fn idle_week_old_agents_are_counted_and_so_are_agents_past_the_cap() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let (aged, capped) = db
            .call(|conn| {
                use crate::sessions::tests::insert_user;
                let (ann, cy) = (
                    insert_user(conn, "ann@example.com"),
                    insert_user(conn, "cy@example.com"),
                );
                insert_agent(conn, 1, ann, None, "foreman", "-8 days");
                insert_agent(conn, 2, ann, Some(1), "manager", "-8 days");
                insert_agent(conn, 3, ann, Some(2), "worker", "-8 days");
                insert_agent(conn, 4, ann, Some(1), "worker", "-8 days");
                crate::timers::set(conn, 4, 5, "Check CI.")?;
                // A whole tree a week old, and a newer one.
                insert_agent(conn, 5, ann, None, "foreman", "-9 days");
                insert_agent(conn, 6, ann, Some(5), "worker", "-9 days");
                insert_agent(conn, 11, ann, None, "foreman", "-1 days");
                insert_agent(conn, 12, ann, Some(11), "worker", "+0 days");
                insert_agent(conn, 100, cy, None, "foreman", "+0 days");
                for id in 101..=305 {
                    insert_agent(conn, id, cy, Some(100), "worker", "+0 days");
                }
                let busy = HashSet::new();
                Ok((
                    board(conn, Scope::Account(ann), &busy)?,
                    board(conn, Scope::Account(cy), &busy)?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(ids_and_levels(&aged), [(11, 0), (12, 1), (1, 0), (4, 1)]);
        assert_eq!(aged.agents[3].state, BoardState::Waiting);
        // 2 and 3 below it; 5 and 6.
        assert_eq!((aged.idle_left_out, aged.past_the_cap), (4, 0));
        assert_eq!(capped.agents.len(), BOARD_ROWS);
        assert_eq!((capped.agents[0].id, capped.agents[199].id), (100, 299));
        assert_eq!((capped.idle_left_out, capped.past_the_cap), (0, 6));
    }

    /// A chat with the Director reads any agent its account hired; a manager, only those below
    /// it; nobody, another account's agent or a chat with the Director.
    #[tokio::test]
    async fn who_may_read_whose_history_and_who_hired_whom() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let seen = db
            .call(|conn| {
                use crate::sessions::tests::insert_user;
                let (ann, bob) = (
                    insert_user(conn, "ann@example.com"),
                    insert_user(conn, "bob@example.com"),
                );
                insert_agent(conn, 1, ann, None, "foreman", "+0 days");
                insert_agent(conn, 2, ann, Some(1), "manager", "+0 days");
                insert_agent(conn, 3, ann, Some(2), "worker", "+0 days");
                insert_agent(conn, 4, ann, Some(1), "worker", "+0 days");
                insert_agent(conn, 5, ann, None, "foreman", "+0 days");
                insert_agent(conn, 6, ann, Some(5), "worker", "+0 days");
                insert_agent(conn, 9, bob, None, "foreman", "+0 days");
                insert_agent(conn, 10, bob, Some(9), "worker", "+0 days");
                let mut seen = Vec::new();
                for (reader, director, agent) in [
                    (1, true, 3),
                    (1, true, 6),
                    (1, true, 5),
                    (1, true, 10),
                    (2, false, 3),
                    (2, false, 4),
                    (2, false, 2),
                    (3, false, 2),
                ] {
                    seen.push(readable(conn, reader, director, agent)?.is_some());
                }
                // A hire is one the hirer made itself: not one below it, nor its own chat, nor
                // another account's.
                for (hirer, agent, hired) in [
                    (1, 2, true),
                    (2, 3, true),
                    (1, 3, false),
                    (5, 2, false),
                    (1, 1, false),
                    (1, 10, false),
                    (9, 10, true),
                ] {
                    let hire = hire(conn, hirer, agent)?;
                    assert_eq!(
                        hire.map(Hire::id),
                        hired.then_some(agent),
                        "{hirer} {agent}"
                    );
                }
                Ok(seen)
            })
            .await
            .unwrap();
        assert_eq!(seen, [true, true, false, false, true, false, false, false]);
    }

    /// An ask goes to the asker's hirer, with the ask queued in its chat; a protected one, or any
    /// when the account sends asks to the user, goes to the user; past a hirer that may not
    /// decide, to the one above. Only the holder's answer counts, and not after the user's.
    #[tokio::test]
    async fn an_ask_goes_to_the_first_hirer_that_may_decide_and_only_its_holder_answers() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let (routes, queued, answers) = db
            .call(|conn| {
                let ann = crate::sessions::tests::insert_user(conn, "ann@example.com");
                insert_agent(conn, 1, ann, None, "foreman", "+0 days");
                insert_agent(conn, 2, ann, Some(1), "manager", "+0 days");
                insert_agent(conn, 3, ann, Some(2), "worker", "+0 days");
                let call = ToolCall {
                    id: "a".into(),
                    name: "shell_run".into(),
                    arguments: r#"{"command":"ls"}"#.into(),
                };
                let policy = wait(conn, 3, &call, Ask::Policy)?;
                let queued = chat_store::queued(conn, 2)?;
                let protected = wait(conn, 3, &call, Ask::Protected)?;
                conn.execute(
                    r#"UPDATE chat_sessions SET tool_policies = '{"agents_decide":"deny"}'
                       WHERE id = 2"#,
                    [],
                )?;
                let past_the_manager = wait(conn, 3, &call, Ask::SentinelReferral)?;
                conn.execute(
                    "INSERT INTO director_settings (user_id, asks_go_to) VALUES (?1, 'user')",
                    [ann.0],
                )?;
                let all_to_the_user = wait(conn, 3, &call, Ask::Policy)?;

                crate::sessions::set_awaiting(conn, 3, "a", Some(2))?;
                let not_the_holder = decided(conn, 1, 3, "a")?;
                let another_call = decided(conn, 2, 3, "b")?;
                // The user's answer comes first.
                crate::sessions::clear_awaiting(conn, 3, "a")?;
                let after_the_user =
                    decided(conn, 2, 3, "a")? || passed(conn, 2, 3, "a", Holder::Agent(1))?;
                crate::sessions::set_awaiting(conn, 3, "a", Some(2))?;
                let moved = passed(conn, 2, 3, "a", Holder::Agent(1))?;
                let now = ask_holder(conn, 3)?;
                let decides = decided(conn, 1, 3, "a")?;
                Ok((
                    [policy, protected, past_the_manager, all_to_the_user],
                    queued,
                    (
                        not_the_holder,
                        another_call,
                        after_the_user,
                        moved,
                        now,
                        decides,
                    ),
                ))
            })
            .await
            .unwrap();
        assert_eq!(
            routes,
            [
                Holder::Agent(2),
                Holder::User,
                Holder::Agent(1),
                Holder::User
            ]
        );
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].from, Some(3));
        assert!(
            queued[0].text.starts_with(
                "Ask from worker #3 (Agent 3), hired by manager #2 (Agent 2): it waits for a \
                 decision on shell_run {\"command\":\"ls\"}.\nWhy it asks: its tool settings ask \
                 before each shell_run.\nDecide with agents_decide"
            ),
            "{}",
            queued[0].text
        );
        assert_eq!(answers, (false, false, false, true, Some(1), true));
    }

    /// An ask the user holds is theirs to answer unless its agent, or one above it, is archived;
    /// the board says which agent is archived, and the user's word below one brings it back.
    #[tokio::test]
    async fn an_archived_agent_and_the_agents_below_it_hold_no_asks_for_the_user() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let (open, archived, listed, back) = db
            .call(|conn| {
                let ann = crate::sessions::tests::insert_user(conn, "ann@example.com");
                insert_agent(conn, 1, ann, None, "foreman", "+0 days");
                insert_agent(conn, 2, ann, Some(1), "manager", "+0 days");
                insert_agent(conn, 3, ann, Some(2), "worker", "+0 days");
                insert_agent(conn, 4, ann, Some(1), "worker", "+0 days");
                // Workers 3 and 4 each wait on a call that only the user may decide.
                for asker in [3, 4] {
                    let call = ToolCall {
                        id: "a".into(),
                        name: "files_write".into(),
                        arguments: "{}".into(),
                    };
                    chat_store::insert_assistant(
                        conn,
                        asker,
                        None,
                        "openrouter",
                        None,
                        &reply(None, vec![call.clone()]),
                    )?;
                    wait(conn, asker, &call, Ask::Protected)?;
                }
                let asking = |conn: &Connection| -> rusqlite::Result<Vec<i64>> {
                    Ok(held_asks(conn, ann)?
                        .iter()
                        .map(|ask| ask.session)
                        .collect())
                };
                let open = asking(conn)?;
                crate::sessions::mark(
                    conn,
                    ann,
                    2,
                    crate::sessions::Marks {
                        archived: Some(true),
                        ..Default::default()
                    },
                )?;
                let archived = asking(conn)?;
                let board = board(conn, Scope::Below(1), &HashSet::new())?;
                let listed: Vec<(i64, bool)> = board
                    .agents
                    .iter()
                    .map(|agent| (agent.id, agent.archived))
                    .collect();
                crate::sessions::attended(conn, 3)?;
                Ok((open, archived, listed, asking(conn)?))
            })
            .await
            .unwrap();
        assert_eq!(open, [3, 4]);
        assert_eq!(
            archived,
            [4],
            "the worker below the archived manager is left out"
        );
        // Only the manager is marked; the worker below it is with it.
        assert_eq!(listed, [(2, true), (3, false), (4, false)]);
        assert_eq!(
            back,
            [3, 4],
            "the user's word in the worker brings the manager back"
        );
    }

    /// The ask agent 2's call `a` sends up, after the sentinel's review at `stage` with `reason`.
    async fn ask_after_review(stage: &'static str, reason: &'static str) -> String {
        let db = crate::db::Db::open_in_memory().unwrap();
        db.call(move |conn| {
            let ann = crate::sessions::tests::insert_user(conn, "ann@example.com");
            insert_agent(conn, 1, ann, None, "foreman", "+0 days");
            insert_agent(conn, 2, ann, Some(1), "worker", "+0 days");
            conn.execute(
                "INSERT INTO tool_reviews
                     (session_id, call_id, tool_name, arguments, stage, verdict, reason, ms)
                 VALUES (2, 'a', 'shell_run', '{}', ?1, 'ask_user', ?2, 0)",
                [stage, reason],
            )?;
            let call = ToolCall {
                id: "a".into(),
                name: "shell_run".into(),
                arguments: r#"{"command":"rm -r x"}"#.into(),
            };
            ask_text(conn, 2, &call)
        })
        .await
        .unwrap()
    }

    /// An ask the sentinel's reviewer left to a decision quotes its reason, which ends a sentence,
    /// once.
    #[tokio::test]
    async fn an_ask_quotes_the_sentinel_s_reason_with_one_period() {
        let text = ask_after_review("review", "It deletes a folder.").await;
        assert!(
            text.contains(
                "\nWhy it asks: the sentinel's reviewer didn't decide it: It deletes a folder.\n"
            ),
            "{text}"
        );
    }

    /// An ask no review could be made of says so to the agent that decides, without the cause,
    /// which is the user's to fix.
    #[tokio::test]
    async fn an_unreviewed_ask_leaves_out_why_there_was_no_review() {
        let text = ask_after_review(
            "unreviewed",
            "it wasn't reviewed: this chat's team has no OpenRouter key, which the sentinel needs",
        )
        .await;
        assert!(
            text.contains(
                "\nWhy it asks: the call is reviewed before it runs, and no review could be made.\n"
            ),
            "{text}"
        );
        for cause in ["key", "OpenRouter", "the user"] {
            assert!(!text.contains(cause), "{cause}: {text}");
        }
    }

    fn reply(text: Option<&str>, calls: Vec<ToolCall>) -> Completion {
        Completion {
            text: text.map(str::to_owned),
            thinking: None,
            tool_calls: calls,
            native: None,
            model: "m".into(),
            cost: None,
            prompt_tokens: None,
            completion_tokens: None,
            cached_tokens: None,
            cache_write_tokens: None,
            finish_reason: FinishReason::Stop,
            call_ms: None,
        }
    }

    /// A worker's report is its final answer, or says how it stopped; it waits while the worker
    /// waits for a decision; and it is cut at `MAX_REPORT_CHARS`.
    #[tokio::test]
    async fn a_report_is_the_final_answer_or_how_the_turn_stopped() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let reports = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO chat_sessions (id, title, model, role, budget_nanos)
                         VALUES (1, 'Boss', 'm', 'foreman', 10);
                     INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id)
                         VALUES (2, 'Fix it', 'm', 'worker', 5, 1);",
                )?;
                let worker = AgentRef {
                    id: 2,
                    title: "Fix it".into(),
                    role: Role::Worker,
                };
                let mut reports = Vec::new();
                chat_store::queue_from(conn, 2, 1, "Brief")?;
                chat_store::deliver_queued(conn, 2)?;
                chat_store::insert_assistant(
                    conn,
                    2,
                    None,
                    "openrouter",
                    None,
                    &reply(Some("Fixed."), vec![]),
                )?;
                reports.push(report(conn, &worker)?);
                chat_store::insert_notice(conn, 2, "Stopped.")?;
                reports.push(report(conn, &worker)?);
                let call = ToolCall {
                    id: "a".into(),
                    name: "shell_run".into(),
                    arguments: "{}".into(),
                };
                chat_store::insert_assistant(
                    conn,
                    2,
                    None,
                    "openrouter",
                    None,
                    &reply(None, vec![call]),
                )?;
                conn.execute(
                    "UPDATE chat_sessions SET awaiting_call_id = 'a' WHERE id = 2",
                    [],
                )?;
                reports.push(report(conn, &worker)?);
                conn.execute(
                    "UPDATE chat_sessions SET awaiting_call_id = NULL WHERE id = 2",
                    [],
                )?;
                let long = "x".repeat(MAX_REPORT_CHARS + 5);
                chat_store::insert_assistant(
                    conn,
                    2,
                    None,
                    "openrouter",
                    None,
                    &reply(Some(&long), vec![]),
                )?;
                reports.push(report(conn, &worker)?);
                Ok(reports)
            })
            .await
            .unwrap();
        assert_eq!(
            reports[0].as_deref(),
            Some("Report from worker #2 (Fix it):\n\nFixed.")
        );
        assert_eq!(
            reports[1].as_deref(),
            Some("Worker #2 (Fix it) stopped without a final answer: Stopped.")
        );
        assert_eq!(reports[2], None);
        let long = reports[3].as_deref().unwrap();
        let heading = "Report from worker #2 (Fix it):\n\n";
        assert!(long.starts_with(heading));
        let left_out = heading.chars().count() + 5;
        let tail = format!("… ({left_out} more characters)");
        assert!(long.ends_with(&tail), "{}", &long[long.len() - 40..]);
        assert_eq!(
            long.chars().count(),
            MAX_REPORT_CHARS + tail.chars().count()
        );
    }

    /// A final answer that hit the reply's token limit is still the report, saying it may be cut:
    /// the notice after it says only that, not how the turn stopped.
    #[tokio::test]
    async fn a_final_answer_cut_at_the_token_limit_is_still_the_report() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let report = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO chat_sessions (id, title, model, role, budget_nanos)
                         VALUES (1, 'Boss', 'm', 'foreman', 10);
                     INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id)
                         VALUES (2, 'Fix it', 'm', 'worker', 5, 1);",
                )?;
                let worker = AgentRef {
                    id: 2,
                    title: "Fix it".into(),
                    role: Role::Worker,
                };
                chat_store::queue_from(conn, 2, 1, "Brief")?;
                chat_store::deliver_queued(conn, 2)?;
                let mut cut = reply(Some("Fixed the first half"), vec![]);
                cut.finish_reason = FinishReason::Length;
                chat_store::insert_assistant(conn, 2, None, "openrouter", None, &cut)?;
                chat_store::insert_notice(conn, 2, chat_store::CUT_AT_LIMIT)?;
                report(conn, &worker)
            })
            .await
            .unwrap();
        assert_eq!(
            report.as_deref(),
            Some(
                "Report from worker #2 (Fix it), whose reply hit the token limit and may be cut \
                 off:\n\nFixed the first half"
            )
        );
    }
}
