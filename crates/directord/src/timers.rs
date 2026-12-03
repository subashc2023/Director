//! Wake timers (`plans/wake-timers.md`): "wake me in N minutes". A chat has at most one; the
//! model sets it with `wake_after` and ends its turn, and once it is due the chat's firing task
//! (`Chat::run_timers`) turns it into a message from the chat itself (`chat_store::queue_from`
//! with the chat's own id), which wakes the chat as a report wakes the agent it's for. So it is
//! never the user's word: it renews no allowance (`budget`), the sentinel never shows it to its
//! reviewer as the user's, and each turn it starts counts against its tree's unattended turns
//! (`sessions::count_unattended`). Stop cancels the timers of the chats it stops
//! (`sessions::stop_tree`); the user's message leaves one as it is.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use ts_rs::TS;

use crate::chat_store;

/// The shortest and longest wait `wake_after` takes, in minutes.
pub const MIN_MINUTES: u32 = 1;
pub const MAX_MINUTES: u32 = 24 * 60;

/// The longest note, in characters; the table's CHECK holds it too (migration 45).
pub const MAX_NOTE_CHARS: usize = 2_000;

/// A chat's timer, as the API shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct Timer {
    /// When it fires: UTC, RFC 3339 with milliseconds, like every timestamp in the API.
    pub due_at: String,
    /// What the chat is told then, as a message from itself.
    pub note: String,
}

/// What `set` did: when the timer fires, and when the one it replaced would have.
#[derive(Debug, PartialEq, Eq)]
pub struct Set {
    pub due_at: String,
    pub replaced: Option<String>,
}

/// Sets session `session`'s timer to fire `minutes` from now with `note`, replacing the one it
/// had. `minutes` and `note` are as `wake_after` checks them (`tools::Tool::parse`). Call it in
/// the transaction that stores the call's result.
pub fn set(conn: &Connection, session: i64, minutes: u32, note: &str) -> rusqlite::Result<Set> {
    let replaced = pending(conn, session)?.map(|timer| timer.due_at);
    let due_at = conn.query_row(
        "INSERT INTO chat_timers (session_id, due_at, note, set_at)
         VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+' || ?2 || ' minutes'), ?3,
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
         ON CONFLICT (session_id) DO UPDATE
         SET due_at = excluded.due_at, note = excluded.note, set_at = excluded.set_at
         RETURNING due_at",
        params![session, minutes, note],
        |row| row.get(0),
    )?;
    Ok(Set { due_at, replaced })
}

/// Ends every `set_result`.
const END_TURN: &str = " End your turn now rather than wait in it: a message, such as a hire's \
                        report, wakes you before the timer does.";

/// What `wake_after` answers once `set` has set a timer `minutes` from now: "Timer set: you'll be
/// woken at 14:05 UTC (in 10 minutes), replacing the one for 13:50 UTC.", and to end the turn: a
/// manager that set one and then waited in the shell held its turn slot from its own workers. For
/// a `hired` chat it adds that its report waits for the timer (`Chat::report`).
pub fn set_result(minutes: u32, set: &Set, hired: bool) -> String {
    let unit = if minutes == 1 { "minute" } else { "minutes" };
    let replacing = match &set.replaced {
        Some(due_at) => format!(", replacing the one for {} UTC", clock(due_at)),
        None => String::new(),
    };
    let waits = if hired {
        " Until then you count as working: your report reaches the agent that hired you only \
         after it fires, so cancel it (minutes 0) if you finish first."
    } else {
        ""
    };
    format!(
        "Timer set: you'll be woken at {} UTC (in {minutes} {unit}){replacing}.{waits}{END_TURN}",
        clock(&set.due_at)
    )
}

/// What `wake_after` with `minutes` 0 answers, by whether there was a timer to cancel.
pub fn cancel_result(cancelled: bool) -> &'static str {
    if cancelled {
        "Timer cancelled."
    } else {
        "There was no timer to cancel."
    }
}

/// What a report to a chat whose timer is still set ends with (`Chat::report`): a timer set to
/// check on a hire is stale once its report is in.
pub fn still_set(timer: &Timer) -> String {
    format!(
        "\n\nYour timer for {} UTC is still set. If it was for this report, cancel it with \
         wake_after 0.",
        clock(&timer.due_at)
    )
}

/// What a hire is told, as a message from itself, when it ends a turn with its report held by its
/// own timer alone (`Chat::held_by_timer`), once a turn: in the swarm eval a manager twice set a
/// 20-minute check-in, finished a minute later, and its report waited 18 minutes for it.
pub fn holds_report(timer: &Timer) -> String {
    format!(
        "Your timer for {} UTC (\"{}\") is still set, so your report waits until it fires. If you \
         are done, cancel it with wake_after 0 and your report goes now; if you mean to check back \
         then, end your turn as it is.",
        clock(&timer.due_at),
        timer.note
    )
}

/// "14:05" of "2026-11-17T14:05:09.123Z".
fn clock(at: &str) -> &str {
    at.get(11..16).unwrap_or(at)
}

/// Cancels session `session`'s timer; false when it had none.
pub fn cancel(conn: &Connection, session: i64) -> rusqlite::Result<bool> {
    let deleted = conn.execute("DELETE FROM chat_timers WHERE session_id = ?1", [session])?;
    Ok(deleted > 0)
}

/// Session `session`'s timer, if it has one.
pub fn pending(conn: &Connection, session: i64) -> rusqlite::Result<Option<Timer>> {
    conn.query_row(
        "SELECT due_at, note FROM chat_timers WHERE session_id = ?1",
        [session],
        |row| {
            Ok(Timer {
                due_at: row.get(0)?,
                note: row.get(1)?,
            })
        },
    )
    .optional()
}

/// Seconds until the soonest timer is due, at most 0 when it is already; `None` with none set.
pub fn next_due_in(conn: &Connection) -> rusqlite::Result<Option<f64>> {
    conn.query_row(
        "SELECT (julianday(due_at) - julianday('now')) * 86400.0
         FROM chat_timers ORDER BY due_at LIMIT 1",
        [],
        |row| row.get(0),
    )
    .optional()
}

/// Fires every timer due now: deletes it and queues its message from its chat to that chat,
/// "Timer set at 13:55 UTC:\n\n{note}", saying how late it is when it is a minute or more (the
/// server was down when it was due). The chats to wake (`Chat::wake`). Call it in a transaction,
/// so each timer is either still set or its message queued.
pub fn fire_due(conn: &Connection) -> rusqlite::Result<Vec<i64>> {
    let due: Vec<(i64, String, String, i64)> = conn
        .prepare(
            "SELECT session_id, note, set_at,
                    CAST((julianday('now') - julianday(due_at)) * 1440 AS INTEGER)
             FROM chat_timers WHERE due_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             ORDER BY due_at",
        )?
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut fired = Vec::with_capacity(due.len());
    for (session, note, set_at, late) in due {
        let late = match late {
            1.. => format!(", {late} min late"),
            _ => String::new(),
        };
        let text = format!("Timer set at {} UTC{late}:\n\n{note}", clock(&set_at));
        chat_store::queue_from(conn, session, session, &text)?;
        cancel(conn, session)?;
        fired.push(session);
    }
    Ok(fired)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::sessions::tests::{insert_user, owner};
    use crate::sessions::{self, QueuedMessage};

    /// A database with one session, whose id is returned.
    fn session(conn: &Connection) -> i64 {
        let user = insert_user(conn, "ann@example.com");
        sessions::create(
            conn,
            owner(conn, user),
            "test",
            "vendor/model",
            &Default::default(),
            "openrouter",
            Default::default(),
        )
        .unwrap()
        .id
    }

    /// Moves session `id`'s timer `seconds` into the past from now.
    fn due_ago(conn: &Connection, id: i64, seconds: i64) {
        conn.execute(
            "UPDATE chat_timers
             SET due_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-' || ?2 || ' seconds')
             WHERE session_id = ?1",
            params![id, seconds],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn a_timer_is_set_replaced_and_cancelled() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let id = session(conn);
            let first = set(conn, id, 10, "Check CI.")?;
            assert_eq!(first.replaced, None);
            let in_ten: f64 = conn.query_row(
                "SELECT (julianday(?1) - julianday('now')) * 1440",
                [&first.due_at],
                |row| row.get(0),
            )?;
            assert!((9.99..=10.001).contains(&in_ten), "{in_ten}");
            let wait = next_due_in(conn)?.unwrap();
            assert!((599.0..=600.01).contains(&wait), "{wait}");

            let second = set(conn, id, 1, "Sooner.")?;
            assert_eq!(second.replaced.as_ref(), Some(&first.due_at));
            assert_eq!(
                pending(conn, id)?,
                Some(Timer {
                    due_at: second.due_at.clone(),
                    note: "Sooner.".into()
                })
            );
            let text = set_result(1, &second, false);
            assert_eq!(
                text,
                format!(
                    "Timer set: you'll be woken at {} UTC (in 1 minute), replacing the one for \
                     {} UTC.{END_TURN}",
                    &second.due_at[11..16],
                    &first.due_at[11..16]
                )
            );

            assert!(set_result(1, &second, true).ends_with(&format!(
                "UTC. Until then you count as working: your report reaches the agent that hired \
                 you only after it fires, so cancel it (minutes 0) if you finish first.{END_TURN}"
            )));

            assert!(cancel(conn, id)?);
            assert!(!cancel(conn, id)?);
            assert_eq!(pending(conn, id)?, None);
            assert_eq!(next_due_in(conn)?, None);
            Ok(())
        })
        .await
        .unwrap();
    }

    /// "14:05" of session `id`'s timer's `set_at`.
    fn set_clock(conn: &Connection, id: i64) -> String {
        conn.query_row(
            "SELECT substr(set_at, 12, 5) FROM chat_timers WHERE session_id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_due_timer_fires_once_as_a_message_from_its_own_chat_and_says_how_late() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let id = session(conn);
            set(conn, id, 5, "Check CI.")?;
            assert_eq!(fire_due(conn)?, Vec::<i64>::new(), "not due yet");

            // Due a second ago: on time.
            due_ago(conn, id, 1);
            let clock = set_clock(conn, id);
            assert_eq!(fire_due(conn)?, [id]);
            assert_eq!(pending(conn, id)?, None);
            assert_eq!(fire_due(conn)?, Vec::<i64>::new(), "it fired once");
            let queued = chat_store::queued(conn, id)?;
            assert_eq!(queued.len(), 1);
            let expected = format!("Timer set at {clock} UTC:\n\nCheck CI.");
            assert_eq!((&queued[0].text, queued[0].from), (&expected, Some(id)));

            // Due 150 seconds ago, as after a restart: 2 minutes late.
            set(conn, id, 5, "Later.")?;
            due_ago(conn, id, 150);
            let clock = set_clock(conn, id);
            assert_eq!(fire_due(conn)?, [id]);
            let QueuedMessage { text, from, .. } = chat_store::queued(conn, id)?.pop().unwrap();
            assert_eq!(
                (text.as_str(), from),
                (
                    format!("Timer set at {clock} UTC, 2 min late:\n\nLater.").as_str(),
                    Some(id)
                )
            );
            Ok(())
        })
        .await
        .unwrap();
    }
}
