//! Memory from past chats (`plans/memory-from-chats.md`): what each chat nobody hired taught,
//! kept as pages under `notes/memory/` in the account's personal wiki once the chat goes quiet.
//! `transcript` is what a run reads, `distil` its calls and their checks; the worker is
//! `Chat::run_memory`. Here: which chat is due, what each run came to, and the pages there are.

pub mod distil;
pub mod import;
pub mod transcript;

use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use ts_rs::TS;

use crate::auth::UserId;
use crate::money::UsdNanos;
use distil::PREFIX;

/// How long a chat is quiet before it's remembered: what it decided is often settled at its end.
pub const QUIET: Duration = Duration::from_secs(30 * 60);
/// Failed runs in a row after which a chat waits for its next entry.
pub const MAX_ATTEMPTS: i64 = 3;
/// Most memory pages an account keeps; a fact for a new page past it waits.
pub const MAX_PAGES: usize = 200;

/// A chat whose run is due.
#[derive(Debug, PartialEq)]
pub struct Due {
    pub session: i64,
    pub user: UserId,
    /// The head its last run read, if any.
    pub through: Option<i64>,
}

/// The chat most recently active of those due, of accounts not in `skip`: a chat nobody hired,
/// not a No memory chat, of an account with memory on, with entries past its last run, quiet
/// for `quiet` (or archived), with no turn running and nothing queued, and not waiting:
/// - for a retry not yet due, or for its next entry after giving up or waiting for its budget;
/// - for Remember past chats, when the user hasn't written in it since memory came.
pub fn next_due(conn: &Connection, quiet: Duration, skip: &[i64]) -> rusqlite::Result<Option<Due>> {
    let skip = serde_json::to_string(skip).expect("ids serialize");
    conn.query_row(
        &format!(
            "SELECT s.id, s.user_id, m.through_id
             FROM chat_sessions s
             JOIN chat_entries h ON h.id = s.head_id
             LEFT JOIN memory_runs m ON m.session_id = s.id
             LEFT JOIN director_settings d ON d.user_id = s.user_id
             WHERE {REMEMBERED} AND s.user_id IS NOT NULL
               AND s.user_id NOT IN (SELECT value FROM json_each(?2))
               AND s.turn IS NULL
               AND NOT EXISTS (SELECT 1 FROM chat_queue q WHERE q.session_id = s.id)
               AND COALESCE(d.memory, 1) = 1
               AND s.head_id > COALESCE(m.through_id, 0)
               AND (s.archived_at IS NOT NULL
                    OR h.created_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1))
               AND (m.session_id IS NULL
                    OR m.retry_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                    OR (m.retry_at IS NULL AND (m.error IS NULL OR h.created_at > m.updated_at)))
               AND NOT ({PAST})
             ORDER BY h.created_at DESC, s.id DESC LIMIT 1"
        ),
        params![format!("-{} seconds", quiet.as_secs()), skip],
        |row| {
            Ok(Due {
                session: row.get(0)?,
                user: UserId(row.get(1)?),
                through: row.get(2)?,
            })
        },
    )
    .optional()
}

/// What a run came to.
#[derive(Debug)]
pub enum Outcome {
    /// It read up to `head`, kept what it found, and starts there next time.
    Done { head: i64 },
    /// It failed; tried again after `retry_in`, or after `MAX_ATTEMPTS` in a row, with the
    /// chat's next entry.
    Failed { error: String, retry_in: Duration },
    /// It can't run until the chat's next entry: its budget is spent, say.
    Waits { why: String },
}

/// Stores `outcome` as chat `session`'s run.
pub fn store(conn: &Connection, session: i64, outcome: &Outcome) -> rusqlite::Result<()> {
    const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
    match outcome {
        Outcome::Done { head } => conn.execute(
            &format!(
                "INSERT INTO memory_runs (session_id, through_id, updated_at) VALUES (?1, ?2, {NOW})
                 ON CONFLICT (session_id) DO UPDATE
                 SET through_id = ?2, attempts = 0, error = NULL, retry_at = NULL,
                     updated_at = {NOW}"
            ),
            params![session, head],
        )?,
        Outcome::Failed { error, retry_in } => conn.execute(
            &format!(
                "INSERT INTO memory_runs (session_id, attempts, error, retry_at, updated_at)
                 VALUES (?1, 1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?3), {NOW})
                 ON CONFLICT (session_id) DO UPDATE
                 SET attempts = attempts + 1, error = ?2,
                     retry_at = CASE WHEN attempts + 1 >= ?4 THEN NULL ELSE excluded.retry_at END,
                     updated_at = {NOW}"
            ),
            params![
                session,
                error,
                format!("+{} seconds", retry_in.as_secs()),
                MAX_ATTEMPTS
            ],
        )?,
        Outcome::Waits { why } => conn.execute(
            &format!(
                "INSERT INTO memory_runs (session_id, error, updated_at) VALUES (?1, ?2, {NOW})
                 ON CONFLICT (session_id) DO UPDATE
                 SET error = ?2, retry_at = NULL, updated_at = {NOW}"
            ),
            params![session, why],
        )?,
    };
    Ok(())
}

/// Team `team`'s memory pages (the account's personal team), the most recently changed first:
/// each one's path under `PREFIX` and its first line.
pub fn pages(conn: &Connection, team: i64) -> rusqlite::Result<Vec<(String, String)>> {
    conn.prepare_cached(
        "SELECT substr(path, length(?2) + 1),
                substr(text, 1, instr(text || char(10), char(10)) - 1)
         FROM wiki_pages
         WHERE team_id = ?1 AND text IS NOT NULL AND substr(path, 1, length(?2)) = ?2
         ORDER BY updated_at DESC, path",
    )?
    .query_map(params![team, PREFIX], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

/// A chat nobody hired that isn't a No memory chat nor an import (`import`), as SQL on
/// `chat_sessions s`: what memory reads.
const REMEMBERED: &str = "s.parent_id IS NULL AND s.role IS NOT NULL
     AND (SELECT count(*) FROM json_each(s.hidden_toolsets)
          WHERE value IN ('history', 'notes', 'wiki')) < 3
     AND NOT EXISTS (SELECT 1 FROM memory_imports i WHERE i.session_id = s.id)";

/// Whether chat `s` waits for Remember past chats, as SQL with `d` its account's settings: memory
/// came after it, and the user hasn't written in it since.
const PAST: &str = "d.memory_from IS NOT NULL
     AND NOT EXISTS (SELECT 1 FROM chat_entries u
                     WHERE u.session_id = s.id AND u.kind = 'user'
                       AND u.from_session_id IS NULL AND u.created_at >= d.memory_from)";

/// Memory as Settings shows it for one account.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct MemoryStatus {
    /// Whether its chats are read (`director::memory_on`).
    pub on: bool,
    /// Its personal team, whose wiki holds the pages.
    pub team: i64,
    /// The fast tier's model, which memory runs on; `null` when it can't run, and `problem` says
    /// why.
    pub model: Option<String>,
    pub problem: Option<String>,
    /// How many memory pages it keeps, of at most `max_pages`.
    pub pages: u32,
    pub max_pages: u32,
    /// Chats from before memory that wait for Remember past chats.
    pub past: u32,
    /// What memory's calls cost this month (UTC).
    pub month_cost: UsdNanos,
    /// Why the newest run failed or waits, if it did.
    pub error: Option<String>,
}

/// `user`'s memory as the database has it, their personal team `team` holding the pages; the
/// fast tier's part (`model`, `problem`) is left for the caller.
pub fn status(conn: &Connection, user: UserId, team: i64) -> rusqlite::Result<MemoryStatus> {
    let past: u32 = conn.query_row(
        &format!(
            "SELECT count(*) FROM chat_sessions s
             JOIN director_settings d ON d.user_id = s.user_id
             LEFT JOIN memory_runs m ON m.session_id = s.id
             WHERE s.user_id = ?1 AND s.head_id IS NOT NULL AND m.through_id IS NULL
               AND {REMEMBERED} AND {PAST}"
        ),
        [user.0],
        |row| row.get(0),
    )?;
    let cost: i64 = conn.query_row(
        "SELECT COALESCE(SUM(t.cost_nanos), 0) FROM tool_spend t
         JOIN chat_sessions s ON s.id = t.session_id
         WHERE s.user_id = ?1 AND t.call_id LIKE 'memory-%'
           AND t.created_at >= strftime('%Y-%m-01T00:00:00Z', 'now')",
        [user.0],
        |row| row.get(0),
    )?;
    let error = conn
        .query_row(
            "SELECT m.error FROM memory_runs m JOIN chat_sessions s ON s.id = m.session_id
             WHERE s.user_id = ?1 ORDER BY m.updated_at DESC, m.session_id DESC LIMIT 1",
            [user.0],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(MemoryStatus {
        on: crate::director::memory_on(conn, user)?,
        team,
        model: None,
        problem: None,
        pages: u32::try_from(pages(conn, team)?.len()).unwrap_or(u32::MAX),
        max_pages: MAX_PAGES as u32,
        past,
        month_cost: UsdNanos::from_nanos(cost).unwrap_or(UsdNanos::ZERO),
        error,
    })
}

/// Lets `user`'s chats from before memory be read (Remember past chats).
pub fn remember_past(conn: &Connection, user: UserId) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE director_settings SET memory_from = NULL WHERE user_id = ?1",
        [user.0],
    )?;
    Ok(())
}

/// Moves each of `user`'s chats read for memory past what it holds now, as memory comes back on,
/// so nothing said while it was off is read. Chats that wait for Remember past chats keep
/// waiting, whole.
pub fn skip_to_now(conn: &Connection, user: UserId) -> rusqlite::Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO memory_runs (session_id, through_id, updated_at)
             SELECT s.id, s.head_id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             FROM chat_sessions s LEFT JOIN director_settings d ON d.user_id = s.user_id
             WHERE s.user_id = ?1 AND s.head_id IS NOT NULL AND {REMEMBERED}
               AND NOT ({PAST})
             ON CONFLICT (session_id) DO UPDATE
             SET through_id = excluded.through_id, attempts = 0, error = NULL, retry_at = NULL,
                 updated_at = excluded.updated_at"
        ),
        [user.0],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    /// Account 1, in team 1.
    fn account(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'h');
             INSERT INTO orgs (id, name) VALUES (1, 'o');
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');",
        )
        .unwrap();
    }

    /// A chat nobody hired of account 1, quiet since `day`, with `user_said` the user's message
    /// on it (else a timer's), and the head its newest entry.
    fn chat(conn: &Connection, id: i64, day: &str, user_said: bool) {
        conn.execute(
            "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos)
             VALUES (?1, 1, 1, 'c', 'a/b', 'foreman', 1000)",
            [id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO chat_entries (session_id, kind, text, from_session_id, created_at)
             VALUES (?1, 'user', 'Hi.', ?2, ?3)",
            params![
                id,
                (!user_said).then_some(id),
                format!("{day}T10:00:00.000Z")
            ],
        )
        .unwrap();
    }

    fn due(conn: &Connection, quiet: Duration) -> Option<i64> {
        next_due(conn, quiet, &[]).unwrap().map(|due| due.session)
    }

    #[test]
    fn a_quiet_chat_nobody_hired_is_due_newest_first_once_until_it_moves_on() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            account(conn);
            chat(conn, 1, "2026-11-01", true);
            chat(conn, 2, "2026-11-02", true);
            assert_eq!(due(conn, QUIET), Some(2));
            assert_eq!(
                next_due(conn, QUIET, &[1]).unwrap(),
                None,
                "its account is skipped"
            );
            store(conn, 2, &Outcome::Done { head: 2 })?;
            assert_eq!(due(conn, QUIET), Some(1));
            store(conn, 1, &Outcome::Done { head: 1 })?;
            assert_eq!(due(conn, QUIET), None);
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, parent_id) VALUES (1, 'user', 'More.', 1)",
                [],
            )?;
            assert_eq!(due(conn, QUIET), None, "not quiet yet");
            assert_eq!(due(conn, Duration::ZERO), Some(1));
            conn.execute("UPDATE chat_sessions SET archived_at = 'now' WHERE id = 1", [])?;
            assert_eq!(due(conn, QUIET), Some(1), "archived, it's due at once");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn hires_no_memory_chats_busy_ones_and_accounts_with_memory_off_arent_due() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            account(conn);
            chat(conn, 1, "2026-11-01", true);
            conn.execute(
                "UPDATE chat_sessions SET hidden_toolsets = '[\"history\",\"notes\",\"wiki\"]'",
                [],
            )?;
            assert_eq!(due(conn, QUIET), None, "a No memory chat");
            conn.execute(
                "UPDATE chat_sessions SET hidden_toolsets = '[\"wiki\"]'",
                [],
            )?;
            assert_eq!(due(conn, QUIET), Some(1));
            conn.execute("UPDATE chat_sessions SET turn = 'messages'", [])?;
            assert_eq!(due(conn, QUIET), None, "a turn runs");
            conn.execute("UPDATE chat_sessions SET turn = NULL", [])?;
            conn.execute(
                "INSERT INTO chat_queue (session_id, text) VALUES (1, 'q')",
                [],
            )?;
            assert_eq!(due(conn, QUIET), None, "a message waits");
            conn.execute("DELETE FROM chat_queue", [])?;
            conn.execute(
                "INSERT INTO director_settings (user_id, memory) VALUES (1, 0)",
                [],
            )?;
            assert_eq!(due(conn, QUIET), None, "memory is off");
            conn.execute("UPDATE director_settings SET memory = 1", [])?;
            assert_eq!(due(conn, QUIET), Some(1));
            conn.execute_batch(
                "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos,
                                            parent_id)
                 VALUES (2, 1, 1, 'h', 'a/b', 'worker', 10, 1);
                 INSERT INTO chat_entries (session_id, kind, text, created_at)
                 VALUES (2, 'user', 'Brief.', '2026-11-05T10:00:00.000Z');",
            )?;
            assert_eq!(due(conn, QUIET), Some(1), "never the hire");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn the_status_counts_pages_past_chats_this_months_cost_and_the_newest_problem() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            account(conn);
            conn.execute(
                "INSERT INTO director_settings (user_id, memory_from)
                 VALUES (1, '2026-11-15T00:00:00.000Z')",
                [],
            )?;
            chat(conn, 1, "2026-11-01", true);
            chat(conn, 2, "2026-11-02", true);
            chat(conn, 3, "2026-11-20", true);
            conn.execute_batch(
                "INSERT INTO wiki_pages (team_id, path, text, revision, updated_at) VALUES
                   (1, 'notes/memory/a', '# A', 1, '2026-11-02'),
                   (1, 'notes/user', 'U', 1, '2026-11-02');
                 INSERT INTO tool_spend (session_id, call_id, provider, calls, cost_nanos)
                 VALUES (3, 'memory-3', 'openrouter', 2, 1500), (3, 'call_1', 'openrouter', 1, 9000);
                 INSERT INTO tool_spend (session_id, call_id, provider, calls, cost_nanos, created_at)
                 VALUES (3, 'memory-2', 'openrouter', 1, 700, '2020-01-01T00:00:00.000Z');",
            )?;
            let refused = Outcome::Failed {
                error: "the model refused".into(),
                retry_in: Duration::from_secs(600),
            };
            store(conn, 3, &refused)?;
            assert_eq!(
                status(conn, UserId(1), 1)?,
                MemoryStatus {
                    on: true,
                    team: 1,
                    model: None,
                    problem: None,
                    pages: 1,
                    max_pages: MAX_PAGES as u32,
                    past: 2,
                    month_cost: UsdNanos::from_nanos(1500).unwrap(),
                    error: Some("the model refused".into()),
                }
            );
            conn.execute(
                "UPDATE memory_runs SET updated_at = '2000-01-01T00:00:00.000Z'",
                [],
            )?;
            store(conn, 1, &Outcome::Done { head: 1 })?;
            let now = status(conn, UserId(1), 1)?;
            assert_eq!((now.past, now.error), (1, None), "the newest run went well");
            remember_past(conn, UserId(1))?;
            assert_eq!(status(conn, UserId(1), 1)?.past, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn memory_back_on_skips_what_was_said_while_off_but_past_chats_still_wait() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            account(conn);
            conn.execute(
                "INSERT INTO director_settings (user_id, memory_from)
                 VALUES (1, '2026-11-15T00:00:00.000Z')",
                [],
            )?;
            chat(conn, 1, "2026-11-01", true);
            chat(conn, 2, "2026-11-20", true);
            chat(conn, 3, "2026-11-21", true);
            store(conn, 3, &Outcome::Done { head: 3 })?;
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, parent_id, created_at)
                 VALUES (3, 'user', 'Said while off.', 3, '2026-11-22T00:00:00.000Z')",
                [],
            )?;
            skip_to_now(conn, UserId(1))?;
            let through: Vec<(i64, Option<i64>)> = conn
                .prepare(
                    "SELECT s.id, m.through_id FROM chat_sessions s
                     LEFT JOIN memory_runs m ON m.session_id = s.id ORDER BY s.id",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(through, [(1, None), (2, Some(2)), (3, Some(4))]);
            assert_eq!(due(conn, Duration::ZERO), None);
            remember_past(conn, UserId(1))?;
            assert_eq!(due(conn, Duration::ZERO), Some(1), "read whole when asked");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn an_older_chat_waits_for_remember_past_chats_or_the_users_next_word() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            account(conn);
            conn.execute(
                "INSERT INTO director_settings (user_id, memory_from)
                 VALUES (1, '2026-11-15T00:00:00.000Z')",
                [],
            )?;
            chat(conn, 1, "2026-11-01", true);
            chat(conn, 2, "2026-11-20", false);
            assert_eq!(due(conn, QUIET), None, "older, and only a timer since");
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, parent_id, created_at)
                 VALUES (1, 'user', 'Again.', 1, '2026-11-16T00:00:00.000Z')",
                [],
            )?;
            assert_eq!(due(conn, QUIET), Some(1), "the user wrote since");
            conn.execute("UPDATE director_settings SET memory_from = NULL", [])?;
            assert_eq!(due(conn, QUIET), Some(2), "Remember past chats");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_failed_run_retries_then_waits_for_the_chats_next_entry() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            account(conn);
            chat(conn, 1, "2026-11-01", true);
            let failed = Outcome::Failed {
                error: "no JSON".into(),
                retry_in: Duration::from_secs(600),
            };
            store(conn, 1, &failed)?;
            assert_eq!(due(conn, QUIET), None, "not yet");
            conn.execute(
                "UPDATE memory_runs SET retry_at = '2000-01-01T00:00:00.000Z'",
                [],
            )?;
            assert_eq!(due(conn, QUIET), Some(1));
            store(conn, 1, &failed)?;
            store(conn, 1, &failed)?;
            let run: (i64, Option<String>, Option<String>) = conn.query_row(
                "SELECT attempts, error, retry_at FROM memory_runs",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(run, (3, Some("no JSON".into()), None));
            assert_eq!(due(conn, QUIET), None, "given up");
            // Given up two hours ago; the user wrote an hour ago.
            conn.execute(
                "UPDATE memory_runs
                 SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours')",
                [],
            )?;
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, parent_id, created_at)
                 VALUES (1, 'user', 'More.', 1,
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour'))",
                [],
            )?;
            assert_eq!(due(conn, QUIET), Some(1), "a new entry");
            let why = "the allowance is spent".into();
            store(conn, 1, &Outcome::Waits { why })?;
            assert_eq!(due(conn, QUIET), None, "waits for the next entry");
            store(conn, 1, &Outcome::Done { head: 2 })?;
            let run: (i64, Option<i64>, Option<String>) = conn.query_row(
                "SELECT attempts, through_id, error FROM memory_runs",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(run, (0, Some(2), None));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn pages_are_listed_newest_first_by_their_first_line() {
        let db = Db::open_in_memory().unwrap();
        let listed = db
            .call_now(|conn| {
                conn.execute_batch(
                    "INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');
                     INSERT INTO wiki_pages (team_id, path, text, revision, updated_at) VALUES
                       (1, 'notes/memory/people/ana', '# Ana: who reviews' || char(10) || '- UI.', 1, '2026-11-02'),
                       (1, 'notes/memory/projects/director', '# Director: the server', 1, '2026-11-03'),
                       (1, 'notes/memory', 'The digest.', 1, '2026-11-04'),
                       (1, 'how/release', '# Release', 1, '2026-11-05');",
                )?;
                pages(conn, 1)
            })
            .unwrap();
        assert_eq!(
            listed,
            [
                (
                    "projects/director".to_owned(),
                    "# Director: the server".to_owned()
                ),
                ("people/ana".to_owned(), "# Ana: who reviews".to_owned()),
            ]
        );
    }
}
