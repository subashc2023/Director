//! Imports of Claude Code's and Codex's transcripts from a machine (`plans/memory-from-chats.md`,
//! Phase 2). Each is a chat of its own, which the user starts: its spend, budget, Stop and notices
//! are a chat's. The worker reads each transcript with something new (`Chat::import_next`) and
//! remembers it as a chat is; `memory_transcripts` holds how far each was read.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::UserId;
use crate::money::UsdNanos;

/// A machine's Claude Code and Codex sessions, as Settings lists them for an import.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct MachineSessions {
    pub machine: i64,
    pub name: String,
    /// The sessions that ran in its shared folders, and of them those with something not read.
    pub sessions: u32,
    pub new: u32,
    /// About what reading the new ones costs on the fast tier; `null` when that can't be told.
    pub estimate: Option<UsdNanos>,
    /// The import going from it: its chat.
    pub import: Option<i64>,
    /// Why its sessions can't be listed now: offline, locked, or an older program.
    pub problem: Option<String>,
}

/// An import the user starts (`POST /api/memory/imports`).
#[derive(Debug, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct NewImport {
    pub machine: i64,
    /// The import chat's budget: what it may spend in all.
    pub budget: UsdNanos,
}

/// The title of an import's chat.
pub fn title(machine: &str) -> String {
    format!("Memory from {machine}")
}

/// `user`'s machines, by name: each one's id and name.
pub fn machines(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<(i64, String)>> {
    conn.prepare_cached("SELECT id, name FROM machines WHERE user_id = ?1 ORDER BY name, id")?
        .query_map([user.0], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";

/// An import going.
#[derive(Debug, PartialEq)]
pub struct Import {
    pub session: i64,
    pub user: UserId,
    pub machine: i64,
}

/// The import to run next, the oldest first, of accounts not in `skip`: going, not waiting for a
/// retry, and its chat neither archived, stopped nor in a turn.
pub fn next(conn: &Connection, skip: &[i64]) -> rusqlite::Result<Option<Import>> {
    let skip = serde_json::to_string(skip).expect("ids serialize");
    conn.query_row(
        &format!(
            "SELECT i.session_id, s.user_id, i.machine_id
             FROM memory_imports i JOIN chat_sessions s ON s.id = i.session_id
             WHERE i.ended_at IS NULL AND s.user_id IS NOT NULL
               AND s.user_id NOT IN (SELECT value FROM json_each(?1))
               AND s.archived_at IS NULL AND s.paused IS NULL AND s.turn IS NULL
               AND (i.retry_at IS NULL OR i.retry_at <= {NOW})
             ORDER BY i.created_at, i.session_id LIMIT 1"
        ),
        [skip],
        |row| {
            Ok(Import {
                session: row.get(0)?,
                user: UserId(row.get(1)?),
                machine: row.get(2)?,
            })
        },
    )
    .optional()
}

/// Makes chat `session`, just created, an import from `machine`.
pub fn start(conn: &Connection, session: i64, machine: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO memory_imports (session_id, machine_id) VALUES (?1, ?2)",
        params![session, machine],
    )?;
    Ok(())
}

/// The import from `machine` still going, if there is one: its chat.
pub fn going(conn: &Connection, machine: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT session_id FROM memory_imports WHERE machine_id = ?1 AND ended_at IS NULL",
        [machine],
        |row| row.get(0),
    )
    .optional()
}

/// How far transcript `path` on `machine` was read: the line to read from, and the file's last
/// change once it was read to its end. `None`: not at all.
pub fn read_to(
    conn: &Connection,
    machine: i64,
    path: &str,
) -> rusqlite::Result<Option<(u64, Option<u64>)>> {
    conn.query_row(
        "SELECT next_line, modified FROM memory_transcripts WHERE machine_id = ?1 AND path = ?2",
        params![machine, path],
        |row| {
            let (next, modified): (i64, Option<i64>) = (row.get(0)?, row.get(1)?);
            Ok((next.unsigned_abs(), modified.map(i64::unsigned_abs)))
        },
    )
    .optional()
}

/// Transcript `path` on `machine` was read to line `next`; `finished`, to its end, as it was when
/// it last changed then.
pub fn store_read(
    conn: &Connection,
    machine: i64,
    path: &str,
    next: u64,
    finished: Option<u64>,
) -> rusqlite::Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO memory_transcripts (machine_id, path, next_line, modified, updated_at)
             VALUES (?1, ?2, ?3, ?4, {NOW})
             ON CONFLICT (machine_id, path) DO UPDATE
             SET next_line = ?3, modified = ?4, updated_at = {NOW}"
        ),
        params![machine, path, sql_int(next), finished.map(sql_int)],
    )?;
    Ok(())
}

/// `n` as SQLite keeps it.
fn sql_int(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Whether transcript `path` on `machine`, last changed at `modified`, has something not read:
/// and from which line.
pub fn unread_from(
    conn: &Connection,
    machine: i64,
    path: &str,
    modified: u64,
) -> rusqlite::Result<Option<u64>> {
    Ok(match read_to(conn, machine, path)? {
        None => Some(0),
        Some((_, Some(read))) if read >= modified => None,
        Some((next, _)) => Some(next),
    })
}

/// Import `session` waits `retry_in` seconds, for `why`. Whether that's news: the last wait was
/// for something else.
pub fn wait(conn: &Connection, session: i64, why: &str, retry_in: u64) -> rusqlite::Result<bool> {
    let before: Option<Option<String>> = conn
        .query_row(
            "SELECT error FROM memory_imports WHERE session_id = ?1",
            [session],
            |row| row.get(0),
        )
        .optional()?;
    conn.execute(
        "UPDATE memory_imports
         SET error = ?2, retry_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?3)
         WHERE session_id = ?1",
        params![session, why, format!("+{retry_in} seconds")],
    )?;
    Ok(before.is_some_and(|before| before.as_deref() != Some(why)))
}

/// Import `session` runs again with nothing to wait for.
pub fn clear(conn: &Connection, session: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE memory_imports SET error = NULL, retry_at = NULL WHERE session_id = ?1",
        [session],
    )?;
    Ok(())
}

/// Import `session` read every transcript.
pub fn end(conn: &Connection, session: i64) -> rusqlite::Result<()> {
    conn.execute(
        &format!(
            "UPDATE memory_imports SET ended_at = {NOW}, error = NULL, retry_at = NULL
             WHERE session_id = ?1"
        ),
        [session],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    /// Account 1 with machine 1, and its chats 1 and 2 in team 1.
    fn account(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'h');
             INSERT INTO orgs (id, name) VALUES (1, 'o');
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');
             INSERT INTO machines (id, user_id, name, os, token_hash) VALUES (1, 1, 'm', 'linux', 'h');
             INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos)
             VALUES (1, 1, 1, 'Memory from m', 'a/b', 'foreman', 10),
                    (2, 1, 1, 'Memory from m', 'a/b', 'foreman', 10);",
        )
        .unwrap();
    }

    #[test]
    fn an_import_runs_until_it_ends_and_not_while_stopped_busy_or_waiting() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            account(conn);
            let next = |conn: &Connection| next(conn, &[]).unwrap().map(|import| import.session);
            assert_eq!(next(conn), None);
            start(conn, 1, 1)?;
            assert_eq!(
                super::next(conn, &[]).unwrap(),
                Some(Import {
                    session: 1,
                    user: UserId(1),
                    machine: 1
                })
            );
            assert_eq!(going(conn, 1)?, Some(1));
            assert_eq!(super::next(conn, &[1])?, None, "its account is skipped");
            for (set, unset) in [
                ("paused = 'stopped'", "paused = NULL"),
                ("turn = 'messages'", "turn = NULL"),
                ("archived_at = 'now'", "archived_at = NULL"),
            ] {
                conn.execute(&format!("UPDATE chat_sessions SET {set}"), [])?;
                assert_eq!(next(conn), None, "{set}");
                conn.execute(&format!("UPDATE chat_sessions SET {unset}"), [])?;
            }
            assert!(wait(conn, 1, "the machine is offline", 600)?, "news");
            assert!(!wait(conn, 1, "the machine is offline", 600)?, "the same");
            assert_eq!(next(conn), None, "waiting");
            assert!(wait(conn, 1, "locked", 0)?);
            assert_eq!(next(conn), Some(1), "due again");
            clear(conn, 1)?;
            end(conn, 1)?;
            assert_eq!((next(conn), going(conn, 1)?), (None, None));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_transcript_is_read_again_only_from_where_it_was_left_or_once_it_changed() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            account(conn);
            assert_eq!(unread_from(conn, 1, "/a.jsonl", 100)?, Some(0));
            store_read(conn, 1, "/a.jsonl", 40, None)?;
            assert_eq!(
                unread_from(conn, 1, "/a.jsonl", 100)?,
                Some(40),
                "not to its end"
            );
            store_read(conn, 1, "/a.jsonl", 90, Some(100))?;
            assert_eq!(read_to(conn, 1, "/a.jsonl")?, Some((90, Some(100))));
            assert_eq!(unread_from(conn, 1, "/a.jsonl", 100)?, None);
            assert_eq!(
                unread_from(conn, 1, "/a.jsonl", 160)?,
                Some(90),
                "it changed"
            );
            Ok(())
        })
        .unwrap();
    }
}
