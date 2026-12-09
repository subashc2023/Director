//! Tickets (`plans/work-queue.md`, 2): packets of work that wait until the machines they need are
//! free, then run as a new chat with the Director. This is the store: the table (migration 87),
//! what a ticket needs (`Ticket::needs`), the order they are taken in (`waiting`), and their
//! states. The loop that takes them, the routes and `tickets_add` are `chat::api::tickets`.
//!
//! A ticket's request is a schedule's (`schedules::Spec`): its brief is the chat's first message,
//! its folders' machine and its model's machine are what it needs. One ticket runs on a machine at
//! a time; a ticket that needs no machine runs one at a time on the server.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::UserId;
use crate::schedules::Spec;

/// Longest title, in characters.
pub const MAX_TITLE_CHARS: usize = 80;
/// Longest brief, in characters: a schedule's message's.
pub const MAX_BRIEF_CHARS: usize = 19_500;
/// The most tickets an account may have waiting at once.
pub const MAX_WAITING: i64 = 200;

/// How soon a ticket should run: of the tickets a free machine fits, it takes the soonest, then
/// the oldest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, rename = "TicketPriority")]
pub enum Priority {
    Now,
    #[default]
    Soon,
    Whenever,
}

impl Priority {
    fn as_str(self) -> &'static str {
        match self {
            Priority::Now => "now",
            Priority::Soon => "soon",
            Priority::Whenever => "whenever",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        match name {
            "now" => Some(Priority::Now),
            "soon" => Some(Priority::Soon),
            "whenever" => Some(Priority::Whenever),
            _ => None,
        }
    }
}

/// Where a ticket is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, rename = "TicketState")]
pub enum State {
    /// Waits for the machines it needs.
    Waiting,
    /// Its chat works or waits (`Ticket::needs_you` says when on the user).
    Running,
    /// Its chat ended with an answer, its result.
    Done,
    /// Its chat ended without one, or couldn't start.
    Failed,
    /// Someone took it off the queue before it ran.
    Dropped,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Waiting => "waiting",
            State::Running => "running",
            State::Done => "done",
            State::Failed => "failed",
            State::Dropped => "dropped",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        match name {
            "waiting" => Some(State::Waiting),
            "running" => Some(State::Running),
            "done" => Some(State::Done),
            "failed" => Some(State::Failed),
            "dropped" => Some(State::Dropped),
            _ => None,
        }
    }
}

/// A ticket, as the Agents page's Tickets show it.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Ticket {
    pub id: i64,
    pub team_id: i64,
    pub title: String,
    /// Its chat's request: the brief is `spec.text`.
    pub spec: Spec,
    pub priority: Priority,
    /// A GPU of at least this many GB it needs: on its machine, or on whichever free machine
    /// has one when it names none.
    pub gpu_gb: Option<u32>,
    /// The agent that added it; `null` when the user did, or that chat is gone.
    pub added_by: Option<i64>,
    pub state: State,
    /// A running ticket's chat waits on the user: an ask, or a pause.
    pub needs_you: bool,
    /// Its chat, once it runs.
    pub session_id: Option<i64>,
    /// Its chat's answer when done; why when failed.
    pub result: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
}

impl Ticket {
    /// The machines it needs free: its folders' and its model's. Empty: it needs none, and runs
    /// on the server.
    pub fn needs(&self) -> Vec<i64> {
        let mut needs: Vec<i64> = [self.spec.machine_id, self.spec.model_machine_id]
            .into_iter()
            .flatten()
            .collect();
        needs.sort_unstable();
        needs.dedup();
        needs
    }
}

/// A new ticket, as `POST /api/tickets` and `tickets_add` take it.
#[derive(Clone, Debug, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct NewTicket {
    /// 1 to 80 characters, trimmed.
    pub title: String,
    /// Left out: soon.
    #[serde(default)]
    #[ts(optional, as = "Option<Priority>")]
    pub priority: Priority,
    /// The team whose keys and pool pay, one the account may use; left out: its personal team.
    #[serde(default)]
    #[ts(optional)]
    pub team_id: Option<i64>,
    /// A GPU of at least this many GB, 1 to 1,024.
    #[serde(default)]
    #[ts(optional)]
    pub gpu_gb: Option<u32>,
    /// Its chat's request, the brief as `text`.
    pub spec: Spec,
}

/// The ticket's title trimmed, and its brief, if they are within their limits.
pub fn check(new: &NewTicket) -> Result<String, String> {
    let title = new.title.trim();
    match title.chars().count() {
        0 => return Err("title must not be blank".into()),
        n if n > MAX_TITLE_CHARS => {
            return Err(format!(
                "title must be at most {MAX_TITLE_CHARS} characters"
            ));
        }
        _ => {}
    }
    if new.gpu_gb.is_some_and(|gb| !(1..=1024).contains(&gb)) {
        return Err("gpu_gb must be 1 to 1024".into());
    }
    if new.spec.text.trim().is_empty() {
        return Err("the brief must not be blank".into());
    }
    if new.spec.text.chars().count() > MAX_BRIEF_CHARS {
        return Err(format!(
            "the brief must be at most {MAX_BRIEF_CHARS} characters"
        ));
    }
    Ok(title.to_owned())
}

const COLUMNS: &str = "t.id, t.team_id, t.title, t.spec, t.priority, t.gpu_gb, t.added_by, t.state, \
                       t.session_id, t.result, t.created_at, t.started_at, t.ended_at, \
                       (s.awaiting_call_id IS NOT NULL OR s.paused IS NOT NULL) AS needs_you";

fn from_row(row: &rusqlite::Row) -> rusqlite::Result<Ticket> {
    let bad = |column: usize, what: String| {
        crate::db::column_error(column, rusqlite::types::Type::Text, what)
    };
    let spec: String = row.get("spec")?;
    let priority: String = row.get("priority")?;
    let state: String = row.get("state")?;
    let state = State::parse(&state).ok_or_else(|| bad(6, format!("state {state:?}")))?;
    Ok(Ticket {
        id: row.get("id")?,
        team_id: row.get("team_id")?,
        title: row.get("title")?,
        spec: serde_json::from_str(&spec).map_err(|err| bad(3, err.to_string()))?,
        priority: Priority::parse(&priority)
            .ok_or_else(|| bad(4, format!("priority {priority:?}")))?,
        gpu_gb: row.get("gpu_gb")?,
        added_by: row.get("added_by")?,
        state,
        needs_you: state == State::Running
            && row.get::<_, Option<bool>>("needs_you")? == Some(true),
        session_id: row.get("session_id")?,
        result: row.get("result")?,
        created_at: row.get("created_at")?,
        started_at: row.get("started_at")?,
        ended_at: row.get("ended_at")?,
    })
}

/// Adds `user`'s ticket in `team`, titled `title` (checked), by agent `by` when one did. `None`
/// when the account has `MAX_WAITING` waiting already.
pub fn insert(
    conn: &Connection,
    user: UserId,
    team: i64,
    (title, new, by): (&str, &NewTicket, Option<i64>),
) -> rusqlite::Result<Option<Ticket>> {
    let waiting: i64 = conn.query_row(
        "SELECT count(*) FROM tickets WHERE user_id = ?1 AND state = 'waiting'",
        [user.0],
        |row| row.get(0),
    )?;
    if waiting >= MAX_WAITING {
        return Ok(None);
    }
    let spec = serde_json::to_string(&new.spec)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(err.into()))?;
    conn.execute(
        "INSERT INTO tickets (user_id, team_id, title, spec, priority, added_by, gpu_gb)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            user.0,
            team,
            title,
            spec,
            new.priority.as_str(),
            by,
            new.gpu_gb
        ],
    )?;
    get(conn, user, conn.last_insert_rowid())
}

/// `user`'s ticket `id`.
pub fn get(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Option<Ticket>> {
    conn.query_row(
        &format!(
            "SELECT {COLUMNS} FROM tickets t LEFT JOIN chat_sessions s ON s.id = t.session_id
             WHERE t.id = ?1 AND t.user_id = ?2"
        ),
        params![id, user.0],
        from_row,
    )
    .optional()
}

/// `user`'s tickets: waiting and running ones first, soonest then oldest; then the rest, newest
/// first, at most 100 of them.
pub fn list(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Ticket>> {
    let mut open = rows(
        conn,
        &format!(
            "SELECT {COLUMNS} FROM tickets t LEFT JOIN chat_sessions s ON s.id = t.session_id
             WHERE t.user_id = ?1 AND t.state IN ('running', 'waiting')
             ORDER BY t.state = 'waiting', {SOONEST}, t.id"
        ),
        user,
    )?;
    open.extend(rows(
        conn,
        &format!(
            "SELECT {COLUMNS} FROM tickets t LEFT JOIN chat_sessions s ON s.id = t.session_id
             WHERE t.user_id = ?1 AND t.state NOT IN ('running', 'waiting')
             ORDER BY t.id DESC LIMIT 100"
        ),
        user,
    )?);
    Ok(open)
}

/// Orders tickets soonest first.
const SOONEST: &str = "CASE t.priority WHEN 'now' THEN 0 WHEN 'soon' THEN 1 ELSE 2 END";

fn rows(conn: &Connection, sql: &str, user: UserId) -> rusqlite::Result<Vec<Ticket>> {
    conn.prepare(sql)?.query_map([user.0], from_row)?.collect()
}

/// Every account's waiting tickets, in the order they are taken: soonest, then oldest. With its
/// account.
pub fn waiting(conn: &Connection) -> rusqlite::Result<Vec<(UserId, Ticket)>> {
    conn.prepare(&format!(
        "SELECT t.user_id, {COLUMNS} FROM tickets t LEFT JOIN chat_sessions s ON s.id = t.session_id
         WHERE t.state = 'waiting' ORDER BY {SOONEST}, t.id"
    ))?
    .query_map([], |row| Ok((UserId(row.get("user_id")?), from_row(row)?)))?
    .collect()
}

/// Every running ticket, with its account.
pub fn running(conn: &Connection) -> rusqlite::Result<Vec<(UserId, Ticket)>> {
    conn.prepare(&format!(
        "SELECT t.user_id, {COLUMNS} FROM tickets t LEFT JOIN chat_sessions s ON s.id = t.session_id
         WHERE t.state = 'running' ORDER BY t.id"
    ))?
    .query_map([], |row| Ok((UserId(row.get("user_id")?), from_row(row)?)))?
    .collect()
}

/// Ticket `id` runs in chat `session`, from now, on `machine` when the queue chose it one for
/// its GPU, which its request then names. False when it no longer waits (dropped meanwhile).
pub fn start(
    conn: &Connection,
    id: i64,
    session: i64,
    machine: Option<i64>,
) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "UPDATE tickets SET state = 'running', session_id = ?2,
                            spec = CASE WHEN ?3 IS NULL THEN spec
                                        ELSE json_set(spec, '$.machine_id', ?3) END,
                            started_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1 AND state = 'waiting'",
        params![id, session, machine],
    )? == 1)
}

/// Every machine, with its account, for the queue to see (`Place`).
pub fn machines(conn: &Connection) -> rusqlite::Result<Vec<(i64, UserId)>> {
    conn.prepare("SELECT id, user_id FROM machines ORDER BY id")?
        .query_map([], |row| Ok((row.get(0)?, UserId(row.get(1)?))))?
        .collect()
}

/// Ticket `id` ended `state` (done or failed), with `result`: its answer, or why.
pub fn end(conn: &Connection, id: i64, state: State, result: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE tickets SET state = ?2, result = ?3,
                            ended_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1 AND state IN ('waiting', 'running')",
        params![id, state.as_str(), result],
    )?;
    Ok(())
}

/// Takes `user`'s waiting ticket `id` off the queue. False when it isn't waiting.
pub fn drop_waiting(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "UPDATE tickets SET state = 'dropped', ended_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         WHERE id = ?1 AND user_id = ?2 AND state = 'waiting'",
        params![id, user.0],
    )? == 1)
}

/// Whether session `session` works for a running ticket: its tree's top is a ticket's chat.
pub fn in_ticket(conn: &Connection, session: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "WITH RECURSIVE up(id, parent_id) AS (
             SELECT id, parent_id FROM chat_sessions WHERE id = ?1
             UNION ALL
             SELECT s.id, s.parent_id FROM chat_sessions s JOIN up ON s.id = up.parent_id
         )
         SELECT EXISTS (SELECT 1 FROM tickets
                        WHERE state = 'running'
                          AND session_id IN (SELECT id FROM up WHERE parent_id IS NULL))",
        [session],
        |row| row.get(0),
    )
}

/// What chat `session`'s ticket ended with: its newest reply shown to the user as the end of the
/// work (`chat_store::mark_to_user`), else `None`.
pub fn answer(conn: &Connection, session: i64) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT text FROM chat_entries
         WHERE session_id = ?1 AND kind = 'assistant' AND to_user = 1
         ORDER BY id DESC LIMIT 1",
        [session],
        |row| row.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// A machine as the queue sees it now.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub id: i64,
    /// Its owner: a ticket that names no machine but needs a GPU takes one of its account's.
    pub user: UserId,
    /// Free for tickets (`Machines::is_free`).
    pub free: bool,
    /// Its largest GPU's memory; 0 without one.
    pub gpu_bytes: u64,
}

/// Bytes in a GB, as a ticket's `gpu_gb` counts them.
const GB: u64 = 1 << 30;

/// The tickets free machines may take now, in order, each with the machine it takes for its GPU
/// when it names none: of `waiting` (in the order taken), each whose machines are all free in
/// `machines` and none taken already, by a running ticket (`busy`) or one before it here. A
/// ticket that needs a GPU takes its machine only when that GPU is big enough, or with no machine
/// named, the first free one of its account's that is. A ticket that needs no machine takes the
/// server's one place, `None`.
pub fn takeable<'a>(
    waiting: &'a [(UserId, Ticket)],
    busy: &[Option<i64>],
    machines: &[Place],
) -> Vec<(&'a (UserId, Ticket), Option<i64>)> {
    let place = |id: i64| machines.iter().find(|place| place.id == id);
    let gpu_fits = |id: i64, gb: Option<u32>| {
        gb.is_none_or(|gb| place(id).is_some_and(|p| p.gpu_bytes >= u64::from(gb) * GB))
    };
    let mut taken: Vec<Option<i64>> = busy.to_vec();
    let mut takes = Vec::new();
    for entry in waiting {
        let (user, ticket) = entry;
        let mut needs = ticket.needs();
        let chosen = match (ticket.gpu_gb, ticket.spec.machine_id) {
            (Some(gb), None) => {
                let found = machines.iter().find(|p| {
                    p.user == *user
                        && p.free
                        && !taken.contains(&Some(p.id))
                        && gpu_fits(p.id, Some(gb))
                });
                match found {
                    Some(found) => Some(found.id),
                    None => continue,
                }
            }
            (gb, Some(machine)) if !gpu_fits(machine, gb) => continue,
            _ => None,
        };
        needs.extend(chosen);
        needs.sort_unstable();
        needs.dedup();
        let places: Vec<Option<i64>> = match needs.is_empty() {
            true => vec![None],
            false => needs.iter().copied().map(Some).collect(),
        };
        let fits = needs
            .iter()
            .all(|&machine| place(machine).is_some_and(|p| p.free))
            && places.iter().all(|place| !taken.contains(place));
        if fits {
            taken.extend(places);
            takes.push((entry, chosen));
        }
    }
    takes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(id: i64, priority: Priority, machine: Option<i64>, model: Option<i64>) -> Ticket {
        Ticket {
            id,
            team_id: 1,
            title: format!("t{id}"),
            spec: Spec {
                text: "go".into(),
                machine_id: machine,
                model_machine_id: model,
                ..Spec::default()
            },
            priority,
            gpu_gb: None,
            added_by: None,
            state: State::Waiting,
            needs_you: false,
            session_id: None,
            result: None,
            created_at: String::new(),
            started_at: None,
            ended_at: None,
        }
    }

    /// A free machine takes the first ticket it fits in the order given; a ticket waits while any
    /// machine it needs is offline or taken, by a running ticket or one taken before it; tickets
    /// that need no machine take the server's one place. A ticket that needs a GPU takes the
    /// first free machine of its account's with one big enough, or waits.
    #[test]
    fn each_free_machine_takes_the_first_ticket_it_fits_and_one_at_a_time() {
        let user = UserId(1);
        let gpu = |mut t: Ticket, gb: u32| {
            t.gpu_gb = Some(gb);
            t
        };
        let waiting = vec![
            (user, ticket(1, Priority::Now, Some(5), None)),
            (user, ticket(2, Priority::Now, Some(5), None)),
            (user, ticket(3, Priority::Soon, Some(2), Some(5))),
            (user, ticket(4, Priority::Soon, Some(4), None)),
            (user, ticket(5, Priority::Soon, None, None)),
            (user, ticket(6, Priority::Whenever, None, None)),
            (user, ticket(7, Priority::Whenever, Some(2), None)),
            (user, gpu(ticket(8, Priority::Whenever, None, None), 16)),
            (user, gpu(ticket(9, Priority::Whenever, None, None), 16)),
            (user, gpu(ticket(10, Priority::Whenever, Some(2), None), 16)),
        ];
        // Machine 4 is offline; 9 runs a ticket; 6 has a 24 GB GPU, 2 none.
        let place = |id: i64, free: bool, gb: u64| Place {
            id,
            user,
            free,
            gpu_bytes: gb * GB,
        };
        let machines = [
            place(2, true, 0),
            place(4, false, 0),
            place(5, true, 0),
            place(6, true, 24),
        ];
        let ids = |taken: Vec<(&(UserId, Ticket), Option<i64>)>| -> Vec<(i64, Option<i64>)> {
            taken.into_iter().map(|((_, t), on)| (t.id, on)).collect()
        };
        assert_eq!(
            ids(takeable(&waiting, &[Some(9)], &machines)),
            [(1, None), (5, None), (7, None), (8, Some(6))]
        );
        // Machine 5 and the server run tickets already, and 6 another GPU job.
        assert_eq!(
            ids(takeable(&waiting, &[Some(5), None, Some(6)], &machines)),
            [(7, None)]
        );
    }

    /// A ticket is added within its account's limit, listed open first and soonest first, taken
    /// off the queue while it waits, and started and ended once.
    #[tokio::test]
    async fn a_ticket_waits_runs_and_ends_once() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let (listed, dropped, again, ended) = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO users (id, name, email, password_hash) VALUES (1, 'a', 'a@x', 'h');
                     INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');
                     INSERT INTO chat_sessions (id, user_id, team_id, title, model)
                         VALUES (9, 1, 1, 'run', 'm');",
                )?;
                let user = UserId(1);
                let new = |title: &str, priority| NewTicket {
                    title: title.into(),
                    priority,
                    team_id: None,
                    gpu_gb: None,
                    spec: Spec {
                        text: "Do it.".into(),
                        ..Spec::default()
                    },
                };
                let add = |t: &NewTicket| insert(conn, user, 1, (&t.title, t, None));
                let later = add(&new("later", Priority::Whenever))?.unwrap();
                let first = add(&new("first", Priority::Now))?.unwrap();
                let gone = add(&new("gone", Priority::Soon))?.unwrap();
                let listed: Vec<String> = list(conn, user)?.into_iter().map(|t| t.title).collect();
                let dropped = drop_waiting(conn, user, gone.id)?;
                let again = drop_waiting(conn, user, gone.id)?;
                assert!(start(conn, first.id, 9, None)?);
                assert!(!start(conn, first.id, 9, None)?, "once");
                end(conn, first.id, State::Done, "Done it.")?;
                end(conn, first.id, State::Failed, "later")?;
                let ended = get(conn, user, first.id)?.unwrap();
                let _ = later;
                Ok((listed, dropped, again, ended))
            })
            .await
            .unwrap();
        assert_eq!(listed, ["first", "gone", "later"]);
        assert_eq!((dropped, again), (true, false));
        assert_eq!(
            (ended.state, ended.result.as_deref(), ended.session_id),
            (State::Done, Some("Done it."), Some(9))
        );
    }

    /// A chat works for a ticket when its tree's top is a running ticket's chat: hires below it
    /// too, and no longer once the ticket ended; another chat never.
    #[tokio::test]
    async fn a_chat_works_for_a_ticket_while_its_tree_runs_one() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let seen = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO users (id, name, email, password_hash) VALUES (1, 'a', 'a@x', 'h');
                     INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');
                     INSERT INTO chat_sessions (id, user_id, team_id, title, model, role,
                                                budget_nanos)
                         VALUES (1, 1, 1, 'ticket', 'm', 'foreman', 1),
                                (3, 1, 1, 'other', 'm', 'foreman', 1);
                     INSERT INTO chat_sessions (id, user_id, team_id, title, model, role,
                                                budget_nanos, parent_id)
                         VALUES (2, 1, 1, 'hire', 'm', 'worker', 1, 1);
                     INSERT INTO tickets (id, user_id, team_id, title, spec, priority, state,
                                          session_id)
                         VALUES (1, 1, 1, 't', '{\"text\":\"x\"}', 'soon', 'running', 1);",
                )?;
                let all = |conn: &Connection| -> rusqlite::Result<Vec<bool>> {
                    [1, 2, 3].iter().map(|&id| in_ticket(conn, id)).collect()
                };
                let running = all(conn)?;
                end(conn, 1, State::Done, "ok")?;
                Ok((running, all(conn)?))
            })
            .await
            .unwrap();
        assert_eq!(seen, (vec![true, true, false], vec![false, false, false]));
    }

    #[test]
    fn a_title_and_a_brief_are_checked() {
        let new = |title: &str, text: &str| NewTicket {
            title: title.into(),
            priority: Priority::Soon,
            team_id: None,
            gpu_gb: None,
            spec: Spec {
                text: text.into(),
                ..Spec::default()
            },
        };
        assert_eq!(check(&new("  Lint  ", "Go.")), Ok("Lint".into()));
        assert!(check(&new(" ", "Go.")).is_err());
        assert!(check(&new(&"t".repeat(81), "Go.")).is_err());
        assert!(check(&new("Lint", " ")).is_err());
    }
}
