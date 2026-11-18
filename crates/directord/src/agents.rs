//! Agents that hire agents (`plans/foreman.md`): how deep an agent is, the machines it may name,
//! the agents it hired, and the report a hired agent's turn sends the agent that hired it. The
//! turns, and the briefs and reports that start them, are `chat`'s.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use ts_rs::TS;

use crate::auth::UserId;
use crate::chat_store::{self, PATH};
use crate::machines::{self, OnMachine, SharedMachine};
use crate::money::UsdNanos;
use crate::sessions::{AgentRef, Paused, Role};

/// Most levels of agents below a foreman: managers on the first five, workers on any of the six.
/// Budgets roll up the tree and are checked before every call, so depth doesn't widen spend.
pub const MAX_DEPTH: u32 = 6;
/// Most levels a manager may be on: its workers need one more.
pub const MAX_MANAGER_DEPTH: u32 = MAX_DEPTH - 1;
/// Longest report, in characters; the rest is cut, saying how much.
pub const MAX_REPORT_CHARS: usize = 20_000;
/// Most turns agents' messages may start in a tree since the user's last word in it: the next
/// pauses its chat (`sessions::Paused::Unattended`), so free models can't loop unwatched.
pub const MAX_UNATTENDED_TURNS: i64 = 100;
/// What `agents_overview` calls the server's own disk, and `agents_delegate` takes for it.
pub const THIS_COMPUTER: &str = "this computer";

/// Whether an agent of `role` may hire: a foreman or a manager. A worker does its job itself.
pub fn hires(role: Option<Role>) -> bool {
    matches!(role, Some(Role::Foreman | Role::Manager))
}

/// Whether an agent of `role` may be hired on level `depth` below the foreman (1 for the
/// foreman's own agents). The error is for the model that asked.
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

/// How many agents are above session `id`: 0 for a foreman or a plain chat.
pub fn depth(conn: &Connection, id: i64) -> rusqlite::Result<u32> {
    conn.query_row(
        "WITH RECURSIVE up(id, depth) AS (
             SELECT parent_id, 1 FROM chat_sessions WHERE id = ?1 AND parent_id IS NOT NULL
             UNION ALL
             SELECT s.parent_id, up.depth + 1 FROM chat_sessions s JOIN up ON s.id = up.id
             WHERE s.parent_id IS NOT NULL
         )
         SELECT COALESCE(MAX(depth), 0) FROM up",
        [id],
        |row| row.get(0),
    )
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

/// Most agents `board` lists; it counts the rest.
pub const BOARD_ROWS: usize = 200;
/// An idle agent with no entry for this many days, and nothing newer below it, is counted on the
/// board rather than listed.
pub const BOARD_IDLE_DAYS: u32 = 7;
/// Longest `BoardAgent::last_report`, in characters.
const LAST_REPORT_CHARS: usize = 200;

/// Whose agents `board` lists.
#[derive(Clone, Copy, Debug)]
pub enum Scope {
    /// Every tree of the account's: each chat with the Director that hired anyone, and every
    /// agent below it.
    Account(UserId),
    /// Every agent below session `id`, not it.
    Below(i64),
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
    /// The agent that hired it; `null` for a chat with the Director, a tree's top.
    pub hired_by: Option<i64>,
    /// How many agents are above it: 0 for a chat with the Director.
    pub level: u32,
    pub role: Role,
    /// The type it was hired as; `null` for a chat with the Director and an agent hired before
    /// types.
    pub agent_type: Option<String>,
    pub title: String,
    pub provider: String,
    pub model: String,
    /// The machine its folders are on, by name; `null`: this computer, or no folders.
    pub machine: Option<String>,
    pub state: BoardState,
    /// Its budget, a chat with the Director's allowance per message; `null` without one.
    pub budget: Option<UsdNanos>,
    /// What it and every agent below it spent against `budget`.
    pub spent: Option<UsdNanos>,
    /// When its newest entry was stored, else when it was made. UTC, RFC 3339.
    pub last_active: String,
    /// The first line of the answer in its newest report to its hirer, or how it stopped, cut at
    /// 200 characters.
    pub last_report: Option<String>,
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
               s.model, m.name AS machine, s.paused, s.awaiting_call_id, s.created_at,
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
        // A chat with the Director that hired no one is just a chat.
        Scope::Account(user) => (
            format!(
                "{OLD} ({SELECT} WHERE s.user_id = ?1 AND s.role IS NOT NULL
                   AND (s.parent_id IS NOT NULL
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
    };
    let cutoff = format!("-{BOARD_IDLE_DAYS} days");
    let found: Vec<Found> = conn
        .prepare(&sql)?
        .query_map(params![key, cutoff], |row| {
            let id: i64 = row.get("id")?;
            let created: String = row.get("created_at")?;
            let newest: Option<String> = row.get("newest")?;
            let paused = crate::sessions::paused_from_row(row)?;
            let state = board_state(
                busy.contains(&id),
                row.get("awaiting_call_id")?,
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
                    state,
                    budget: None,
                    spent: None,
                    last_active: newest.unwrap_or(created),
                    last_report: None,
                },
                old: row.get("old")?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let top = match scope {
        Scope::Account(_) => None,
        Scope::Below(id) => Some(id),
    };
    let mut board = lay_out(found, top, top_level);
    for agent in &mut board.agents {
        if let Some((budget, spent)) = crate::budget::own(conn, agent.id)? {
            agent.budget = Some(budget);
            agent.spent = Some(spent);
        }
        if let Some(hirer) = agent.hired_by {
            agent.last_report = newest_report(conn, agent.id, hirer)?;
        }
    }
    Ok(board)
}

/// What an agent is doing, by precedence: a running turn, an ask waiting, a pause, a timer or
/// background command, else nothing.
fn board_state(
    busy: bool,
    awaiting: Option<String>,
    paused: Option<Paused>,
    waiting: bool,
) -> BoardState {
    match (busy, awaiting, paused) {
        (true, ..) => BoardState::Working,
        (false, Some(call_id), _) => BoardState::Asking {
            call_id,
            held_by: None,
        },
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

/// Whether session `reader` may read agent `agent`'s conversation (`history_search`,
/// `history_read`): a chat with the Director (`director`), any agent its account hired, in any of
/// its chats; any other agent, one below it. Never another account's, nor a chat with the
/// Director, which shares nothing with another but notes, settings and the wiki.
pub fn readable(
    conn: &Connection,
    reader: i64,
    director: bool,
    agent: i64,
) -> rusqlite::Result<bool> {
    if director {
        return conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM chat_sessions a JOIN chat_sessions r ON r.id = ?1
                            WHERE a.id = ?2 AND a.user_id = r.user_id
                              AND a.parent_id IS NOT NULL)",
            params![reader, agent],
            |row| row.get(0),
        );
    }
    conn.query_row(
        "WITH RECURSIVE down(id) AS (
             SELECT id FROM chat_sessions WHERE parent_id = ?1
             UNION ALL
             SELECT c.id FROM chat_sessions c JOIN down ON c.parent_id = down.id
         )
         SELECT EXISTS (SELECT 1 FROM down WHERE id = ?2)",
        params![reader, agent],
        |row| row.get(0),
    )
}

/// The first line of the answer in agent `id`'s newest report to `hirer`, else the report's own
/// first line ("… stopped without a final answer: …"), cut at `LAST_REPORT_CHARS`.
fn newest_report(conn: &Connection, id: i64, hirer: i64) -> rusqlite::Result<Option<String>> {
    let text: Option<String> = conn
        .query_row(
            "SELECT text FROM (
                 SELECT id, text, 1 AS queued FROM chat_queue
                 WHERE session_id = ?2 AND from_session_id = ?1
                 UNION ALL
                 SELECT id, text, 0 FROM chat_entries
                 WHERE session_id = ?2 AND from_session_id = ?1 AND kind = 'user'
             ) ORDER BY queued DESC, id DESC LIMIT 1",
            params![id, hirer],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(text.map(|text| cut(&report_line(&text), LAST_REPORT_CHARS)))
}

/// A report's first line worth showing: the answer's, past the "Report from …:" line it starts
/// with, else its own first line.
fn report_line(text: &str) -> String {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    if first.starts_with(REPORT)
        && let Some(answer) = lines.find(|line| !line.trim().is_empty())
    {
        return answer.trim().to_owned();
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
    /// What they spent themselves, calls and reviews; their own agents' isn't counted.
    pub spent: UsdNanos,
}

/// `user`'s agents hired in the last `TRACK_DAYS` days, by type and model, most hired first. A
/// report is a user entry, or a queued message, from the agent in its hirer's chat.
pub fn track_record(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<TrackRecord>> {
    conn.prepare_cached(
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
             WHERE e.kind = 'user'
             UNION ALL
             SELECT q.from_session_id, q.text FROM chat_queue q
             JOIN hired h ON h.id = q.from_session_id AND q.session_id = h.parent_id)
         SELECT kind, provider, model, COUNT(*) AS hired,
                SUM((SELECT COUNT(*) FROM reports r WHERE r.agent = h.id)) AS reports,
                SUM((SELECT COUNT(*) FROM reports r
                     WHERE r.agent = h.id AND r.text NOT LIKE ?3 || '%')) AS short,
                SUM((SELECT COALESCE(SUM(cost_nanos), 0) FROM chat_entries
                     WHERE session_id = h.id)
                    + (SELECT COALESCE(SUM(cost_nanos), 0) FROM tool_reviews
                       WHERE session_id = h.id)) AS spent
         FROM hired h
         GROUP BY kind, provider, model
         ORDER BY hired DESC, kind, provider, model",
    )?
    .query_map(
        params![user.0, format!("-{TRACK_DAYS} days"), REPORT],
        |row| {
            let spent: i64 = row.get("spent")?;
            Ok(TrackRecord {
                kind: row.get("kind")?,
                provider: row.get("provider")?,
                model: row.get("model")?,
                hired: row.get("hired")?,
                reports: row.get("reports")?,
                without_an_answer: row.get("short")?,
                spent: UsdNanos::from_nanos(spent).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Integer,
                        err.to_string().into(),
                    )
                })?,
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

/// `text`, or its first `max` characters and how many were left out.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!(
            "{}… ({} more characters)",
            &text[..end],
            text[end..].chars().count()
        ),
        None => text.to_owned(),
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
                crate::sessions::set_awaiting(conn, 3, "call-1")?;
                crate::sessions::pause(conn, 4, Paused::Budget)?;
                chat_store::queue_from(
                    conn,
                    2,
                    3,
                    "Report from worker #3 (t):\n\n  All tests pass.\nMore.",
                )?;
                chat_store::deliver_queued(conn, 2)?;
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
                Some("All tests pass."),
                Some("Worker #4 (t) stopped without a final answer: out of budget"),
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
    async fn who_may_read_whose_history() {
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
                    seen.push(readable(conn, reader, director, agent)?);
                }
                Ok(seen)
            })
            .await
            .unwrap();
        assert_eq!(seen, [true, true, false, false, true, false, false, false]);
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
