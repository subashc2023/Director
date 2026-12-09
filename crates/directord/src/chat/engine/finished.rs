//! Finished work (`plans/notifications.md`): a chat the user started ended a turn, and nothing in
//! its tree still works or waits. Told to whoever listens (`Chat::watch_finished`), with the
//! reply, as the notifier does.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension as _};
use tokio::sync::broadcast;

use crate::auth::UserId;
use crate::chat::Chat;
use crate::chat_store;
use crate::sessions;

/// How many finished chats wait for a slow listener before the oldest are dropped.
pub(in crate::chat) const FINISHED_BACKLOG: usize = 64;

/// A chat the user started whose work is done, or that told the user something now
/// (`user_tell`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub user: UserId,
    pub session: i64,
    pub title: String,
    /// Its reply, the notice that ended the turn, or what it told the user.
    pub text: String,
}

impl Chat {
    /// Told each time a chat the user started finishes its work.
    pub fn watch_finished(&self) -> broadcast::Receiver<Finished> {
        self.finished.subscribe()
    }

    /// Tells the listeners when `id`, whose turn just ended, is a chat the user started and its
    /// tree is idle: nothing in it runs, has a message queued, waits on an ask, a timer or a job,
    /// or is paused for its budget or its turns. An archived hire, and what's below it, doesn't count.
    pub(super) async fn tell_if_finished(&self, id: i64) -> rusqlite::Result<()> {
        if self.finished.receiver_count() == 0 {
            return Ok(());
        }
        let Some((finished, tree)) = self.db.call(move |conn| idle_tree(conn, id)).await? else {
            return Ok(());
        };
        if tree.iter().any(|&id| self.lock().is_busy(id)) {
            return Ok(());
        }
        // No listener now is fine: nobody is told.
        let _ = self.finished.send(finished);
        Ok(())
    }
}

impl Chat {
    /// Tells the listeners what chat `id` told the user with `user_tell`, as finished work is
    /// told, so the notifier pushes it while they're away.
    pub(in crate::chat) async fn tell_user(&self, id: i64, text: String) -> rusqlite::Result<()> {
        let found: Option<(Option<i64>, String)> = self
            .db
            .call(move |conn| {
                conn.query_row(
                    "SELECT user_id, title FROM chat_sessions WHERE id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
            })
            .await?;
        if let Some((Some(user), title)) = found {
            // No listener now is fine: nobody is told.
            let _ = self.finished.send(Finished {
                user: UserId(user),
                session: id,
                title,
                text,
            });
        }
        Ok(())
    }
}

impl Chat {
    /// Whether chat `id`, one the user started, still works or waits: the opposite of finished
    /// (`tell_if_finished`). False once it's deleted, and once Stop or Archive ended it and its
    /// own turn is over: they leave an ask unanswered and hires' reports queued, which would
    /// otherwise count as waiting.
    pub(in crate::chat) async fn still_going(&self, id: i64) -> rusqlite::Result<bool> {
        let found = self
            .db
            .call(move |conn| {
                let ended: Option<bool> = conn
                    .query_row(
                        "SELECT ifnull(paused, '') = 'stopped' OR archived_at IS NOT NULL
                         FROM chat_sessions WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .optional()?;
                Ok(match ended {
                    None => None,
                    Some(true) => Some((true, None)),
                    Some(false) => Some((false, idle_tree(conn, id)?)),
                })
            })
            .await?;
        Ok(match found {
            None => false,
            Some((true, _)) => self.lock().is_busy(id),
            Some((false, None)) => true,
            Some((false, Some((_, tree)))) => tree.iter().any(|&id| self.lock().is_busy(id)),
        })
    }
}

/// Whether chat `id`'s reply, stored as its turn is about to end, ends the work, so the user is
/// shown it (`chat_store::mark_to_user`): `id` is a chat the user started, and nothing in its
/// tree waits (`idle_tree`) or, but for this turn, runs. `busy`: the chats whose turns start or
/// run now (`Turns::busy`). A message queued for `id` goes on with the turn, so it doesn't end
/// the work.
pub(in crate::chat) fn ends_work(
    conn: &Connection,
    id: i64,
    busy: &HashSet<i64>,
) -> rusqlite::Result<bool> {
    Ok(idle_tree(conn, id)?.is_some_and(|(_, tree)| {
        tree.iter()
            .all(|member| *member == id || !busy.contains(member))
    }))
}

/// `id` as `Finished`, with the ids of its whole tree, when it is a chat the user started and
/// nothing in its tree waits.
fn idle_tree(conn: &Connection, id: i64) -> rusqlite::Result<Option<(Finished, Vec<i64>)>> {
    let found: Option<(Option<i64>, Option<i64>, String)> = conn
        .query_row(
            "SELECT user_id, parent_id, title FROM chat_sessions WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((Some(user), None, title)) = found else {
        return Ok(None);
    };
    let tree: Vec<(i64, bool)> = conn
        .prepare_cached(
            "WITH RECURSIVE tree(id) AS (
                 SELECT ?1
                 UNION ALL
                 SELECT c.id FROM chat_sessions c JOIN tree ON c.parent_id = tree.id
                 WHERE c.archived_at IS NULL
             )
             SELECT s.id, s.awaiting_call_id IS NOT NULL OR ifnull(s.paused, '') IN ('unattended', 'budget')
             FROM tree JOIN chat_sessions s ON s.id = tree.id",
        )?
        .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for &(member, blocked) in &tree {
        // A message queued for it (a hire's report on its way) starts another turn.
        let queued: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM chat_queue WHERE session_id = ?1)",
            [member],
            |row| row.get(0),
        )?;
        if blocked || queued || sessions::waiting(conn, member)? {
            return Ok(None);
        }
    }
    // The turn's last word: its reply, or the notice after it that says how it stopped.
    let last: Option<(String, Option<String>)> = conn
        .query_row(
            &format!(
                "{} SELECT kind, text FROM chat_entries
                 WHERE id IN path AND kind IN ('assistant', 'notice') ORDER BY id DESC LIMIT 1",
                chat_store::PATH
            ),
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let text = last.and_then(|(_, text)| text).unwrap_or_default();
    let finished = Finished {
        user: UserId(user),
        session: id,
        title,
        text,
    };
    Ok(Some((
        finished,
        tree.into_iter().map(|(id, _)| id).collect(),
    )))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::chat::engine::turns::{Start, TurnState};
    use crate::chat::test_support::{
        Harness, SESSION, calls_reply, harness, make_foreman, read_prices_from_the_fake, reply,
        results, text_reply, vendor_model_prices,
    };
    use crate::chat_store::ChatEntry;

    /// Session `id`, a worker of `parent`'s.
    async fn hire(h: &Harness, id: i64, parent: i64) {
        let user = h.user;
        h.db.call(move |conn| {
            let team = crate::sessions::tests::owner(conn, user).team.id;
            conn.execute(
                "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos, parent_id)
                 VALUES (?1, ?2, ?3, 'Worker', 'm', 'worker', 1000, ?4)",
                (id, user.0, team, parent),
            )
        })
        .await
        .unwrap();
    }

    async fn told(finished: &mut broadcast::Receiver<Finished>) -> Option<Finished> {
        tokio::time::timeout(Duration::from_millis(200), finished.recv())
            .await
            .ok()
            .map(|told| told.unwrap())
    }

    #[tokio::test]
    async fn a_chat_you_started_tells_its_reply_when_its_turn_ends_with_nothing_left() {
        let h = harness(vec![text_reply("All done: the build passes.")]).await;
        let mut finished = h.chat.watch_finished();
        h.say("fix the build").await;
        let expected = Finished {
            user: h.user,
            session: SESSION,
            title: "test".into(),
            text: "All done: the build passes.".into(),
        };
        assert_eq!(told(&mut finished).await, Some(expected));
    }

    /// The text of `h`'s newest reply, and whether it's shown to the user as the end of the work.
    async fn newest_reply(h: &Harness) -> (String, bool) {
        let entries = h.transcript().await;
        entries
            .into_iter()
            .rev()
            .find_map(|entry| match entry {
                ChatEntry::Assistant { text, to_user, .. } => {
                    Some((text.unwrap_or_default(), to_user))
                }
                _ => None,
            })
            .expect("a reply")
    }

    /// The Director ends its reply to an agent's message with no text while the tree works, as
    /// it is asked to: no notice. To the user's message, or with nothing left working, an empty
    /// reply is still flagged.
    #[tokio::test]
    async fn an_empty_reply_to_an_agent_while_the_tree_works_is_not_flagged() {
        let empty = || {
            reply(
                serde_json::json!({ "role": "assistant", "content": "" }),
                "stop",
            )
        };
        let h = harness(vec![empty(), empty(), empty()]).await;
        let set = |sql: &'static str| h.db.call(move |conn| conn.execute(sql, []));
        let report = || async {
            h.db.call(|conn| chat_store::queue_from(conn, SESSION, 2, "Report"))
                .await
                .unwrap();
            assert!(h.chat.wake(SESSION).await.unwrap());
            h.chat.wait_idle().await;
        };
        let notices = || async {
            let entries = h.transcript().await;
            entries
                .iter()
                .filter(|entry| matches!(entry, ChatEntry::Notice { .. }))
                .count()
        };

        hire(&h, 2, SESSION).await;
        set("UPDATE chat_sessions SET awaiting_call_id = 'c' WHERE id = 2")
            .await
            .unwrap();
        h.say("fix the build").await;
        assert_eq!(notices().await, 1, "the user's message got no answer");
        report().await;
        assert_eq!(notices().await, 1, "the hire still works");
        set("UPDATE chat_sessions SET awaiting_call_id = NULL WHERE id = 2")
            .await
            .unwrap();
        report().await;
        assert_eq!(notices().await, 2, "the work ended with nothing said");
    }

    #[tokio::test]
    async fn the_reply_that_ends_the_work_is_shown_to_the_user_whatever_started_its_turn() {
        let h = harness(vec![
            text_reply("Hello."),
            text_reply("Hired a worker."),
            text_reply("Waiting on the worker."),
            text_reply("All done: the build passes."),
        ])
        .await;
        let set = |sql: &'static str| h.db.call(move |conn| conn.execute(sql, []));
        let report = || async {
            h.db.call(|conn| chat_store::queue_from(conn, SESSION, 2, "Report"))
                .await
                .unwrap();
            assert!(h.chat.wake(SESSION).await.unwrap());
            h.chat.wait_idle().await;
        };

        h.say("hi").await;
        assert_eq!(
            newest_reply(&h).await,
            ("Hello.".into(), true),
            "nothing works"
        );

        // A hire waits on an ask: neither the reply to the user's message nor the one to a
        // report ends the work.
        hire(&h, 2, SESSION).await;
        set("UPDATE chat_sessions SET awaiting_call_id = 'c' WHERE id = 2")
            .await
            .unwrap();
        h.say("fix the build").await;
        assert_eq!(newest_reply(&h).await, ("Hired a worker.".into(), false));
        report().await;
        assert_eq!(
            newest_reply(&h).await,
            ("Waiting on the worker.".into(), false)
        );

        // Its last report: nothing works or waits now.
        set("UPDATE chat_sessions SET awaiting_call_id = NULL WHERE id = 2")
            .await
            .unwrap();
        report().await;
        let last = ("All done: the build passes.".into(), true);
        assert_eq!(newest_reply(&h).await, last);
    }

    /// What the Director tells the user mid-work reaches the notifier, as finished work does, and
    /// only a chat with the Director is offered the tool.
    #[tokio::test]
    async fn what_the_director_tells_the_user_is_told_to_the_notifier() {
        let tell = serde_json::json!({ "text": "  Which account pays for the domain?\n" });
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("t1", "user_tell", &tell.to_string())]),
            text_reply("Asked."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let mut finished = h.chat.watch_finished();

        let got = results(&h.say("buy the domain").await);
        assert_eq!(
            got,
            [(
                "t1".to_owned(),
                "Sent: the user sees it in this chat, and on their devices while they're away."
                    .to_owned(),
                false
            )]
        );
        let expected = |text: &str| {
            Some(Finished {
                user: h.user,
                session: SESSION,
                title: "test".into(),
                text: text.into(),
            })
        };
        assert_eq!(
            told(&mut finished).await,
            expected("Which account pays for the domain?")
        );
        assert_eq!(told(&mut finished).await, expected("Asked."));

        let managers = crate::tools::offered_specs(&[], true, (true, false, true), true);
        assert!(managers.iter().all(|tool| tool.name != "user_tell"));
    }

    #[tokio::test]
    async fn a_hires_turn_a_turn_while_a_hire_works_or_waits_and_a_compaction_tell_nothing() {
        let h = harness(vec![]).await;
        let mut finished = h.chat.watch_finished();
        hire(&h, 2, SESSION).await;
        hire(&h, 3, 2).await;

        h.chat.tell_if_finished(2).await.unwrap();
        assert_eq!(told(&mut finished).await, None, "a hire's turn");

        // A hire below a hire still starts a turn, then waits on an ask.
        let starting = TurnState::Starting {
            again: false,
            stopped: false,
        };
        h.chat.lock().sessions.insert(3, starting);
        h.chat.tell_if_finished(SESSION).await.unwrap();
        assert_eq!(told(&mut finished).await, None, "a hire works");
        h.chat.lock().sessions.remove(&3);
        let set = |sql: &'static str| h.db.call(move |conn| conn.execute(sql, []));
        set("UPDATE chat_sessions SET awaiting_call_id = 'c' WHERE id = 3")
            .await
            .unwrap();
        h.chat.tell_if_finished(SESSION).await.unwrap();
        assert_eq!(told(&mut finished).await, None, "a hire waits on an ask");

        // Archived, it waits for nothing; neither does a stopped hire.
        set("UPDATE chat_sessions SET archived_at = '2026-01-01' WHERE id = 3")
            .await
            .unwrap();
        set("UPDATE chat_sessions SET paused = 'stopped' WHERE id = 2")
            .await
            .unwrap();
        h.chat.tell_if_finished(SESSION).await.unwrap();
        assert_eq!(
            told(&mut finished).await.map(|told| told.session),
            Some(SESSION)
        );
        set("UPDATE chat_sessions SET paused = 'budget' WHERE id = 2")
            .await
            .unwrap();
        h.chat.tell_if_finished(SESSION).await.unwrap();
        assert_eq!(
            told(&mut finished).await,
            None,
            "a hire paused for its budget"
        );
        set("UPDATE chat_sessions SET paused = NULL WHERE id = 2")
            .await
            .unwrap();

        // A hire's report queued for the chat, before it's woken.
        let report =
            "INSERT INTO chat_queue (session_id, text, from_session_id) VALUES (1, 'Report', 2)";
        set(report).await.unwrap();
        h.chat.tell_if_finished(SESSION).await.unwrap();
        assert_eq!(told(&mut finished).await, None, "a report on its way");
        set("DELETE FROM chat_queue").await.unwrap();

        // A compaction asked for by hand isn't work.
        let held = h.chat.reserve(SESSION).unwrap();
        h.chat.launch(held, SESSION, Start::Compact(None));
        h.chat.wait_idle().await;
        assert_eq!(told(&mut finished).await, None, "a compaction");
    }
}
