//! Agents that hire agents (`plans/foreman.md`): how deep an agent is, the machines it may name,
//! the agents it hired, and the report a hired agent's turn sends the agent that hired it. The
//! turns, and the briefs and reports that start them, are `chat`'s.

use rusqlite::{Connection, OptionalExtension, params};

use crate::auth::UserId;
use crate::chat_store::{self, PATH};
use crate::machines::{self, OnMachine, SharedMachine};
use crate::money::UsdNanos;
use crate::sessions::{AgentRef, Role};

/// Most levels of agents below a foreman: managers on the first two, workers on any of the three.
pub const MAX_DEPTH: u32 = 3;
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

/// An agent as `board` lists it: what it is, and what it waits on.
#[derive(Debug)]
pub struct BoardRow {
    pub agent: AgentRef,
    /// It waits for the user's decision on a tool call (`awaiting_call_id`).
    pub awaiting: bool,
    /// It waits for its timer or a background command (`sessions::waiting`).
    pub waiting: bool,
    pub budget: Option<crate::budget::AgentBudget>,
}

/// The agents session `id` hired, oldest first, for `agents_overview`. Whether each is working
/// now is the caller's to add: it is known only to the running turns.
pub fn board(conn: &Connection, id: i64) -> rusqlite::Result<Vec<BoardRow>> {
    let mut rows = Vec::new();
    for agent in hired_by(conn, id)? {
        let awaiting: Option<String> = conn.query_row(
            "SELECT awaiting_call_id FROM chat_sessions WHERE id = ?1",
            [agent.id],
            |row| row.get(0),
        )?;
        rows.push(BoardRow {
            awaiting: awaiting.is_some(),
            waiting: crate::sessions::waiting(conn, agent.id)?,
            budget: crate::budget::of(conn, agent.id)?,
            agent,
        });
    }
    Ok(rows)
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
    fn managers_go_two_levels_below_the_foreman_and_workers_three() {
        for (depth, role, allowed) in [
            (1, Role::Manager, true),
            (2, Role::Manager, true),
            (3, Role::Manager, false),
            (3, Role::Worker, true),
            (4, Role::Worker, false),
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
