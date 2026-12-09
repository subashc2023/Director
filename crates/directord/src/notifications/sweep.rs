//! Blocked work (`plans/notifications.md`, What sends a notification): for each account with a
//! device, what waits for it, sent once while it's away. What was sent for a chat is kept in
//! `chat_sessions.notified`, and cleared once that's decided or lifted, so the next one sends.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::Notifier;
use super::send::Urgency;
use crate::auth::UserId;
use crate::push::Message;
use crate::schedules::{self, Failure};

/// The sweep runs this often whatever happens, which is what finds you leaving.
const EVERY: Duration = Duration::from_secs(30);
/// And at most this often when chats change.
const GAP: Duration = Duration::from_secs(5);
/// After a start, open tabs say they're here before anything is sent.
pub(super) const STARTUP_WAIT: Duration = Duration::from_secs(35);

/// What waits for an account: how many things, as the app's Needs you counts them, and those
/// worth sending (asks, and Budget and Unattended pauses).
#[derive(Debug, Default)]
pub struct Waiting {
    pub count: i64,
    pub news: Vec<News>,
}

#[derive(Debug, PartialEq)]
pub struct News {
    pub session: i64,
    /// `ask:<call id>` or `paused:<kind>`.
    pub key: String,
    pub title: String,
    pub body: String,
    pub urgency: Urgency,
}

/// What waits for `user`, as `needs-you.ts` counts it: each ask they hold (`agents::held_asks`),
/// and each paused agent the board lists (one that hired someone or was hired, or a schedule's
/// or a ticket's run) with no ask waiting in it, outside an archived tree.
pub fn waiting(conn: &Connection, user: UserId) -> rusqlite::Result<Waiting> {
    let asks = crate::agents::held_asks(conn, user)?;
    let mut waiting = Waiting::default();
    for ask in asks {
        waiting.count += 1;
        waiting.news.push(News {
            session: ask.session,
            key: format!("ask:{}", ask.call_id),
            title: ask.title,
            body: format!("Waits for your OK: {}", ask.tool),
            urgency: Urgency::High,
        });
    }
    let paused: Vec<(i64, String, String)> = conn
        .prepare_cached(
            "SELECT id, title, paused FROM chat_sessions s
             WHERE user_id = ?1 AND paused IS NOT NULL AND role IS NOT NULL
               AND awaiting_call_id IS NULL
               AND (parent_id IS NOT NULL OR schedule_id IS NOT NULL
                    OR EXISTS (SELECT 1 FROM tickets t WHERE t.session_id = s.id)
                    OR EXISTS (SELECT 1 FROM chat_sessions c WHERE c.parent_id = s.id))
             ORDER BY id",
        )?
        .query_map([user.0], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (session, title, paused) in paused {
        if crate::sessions::archived_in_chain(conn, session)? {
            continue;
        }
        waiting.count += 1;
        let body = match paused.as_str() {
            "budget" => "Waiting for money in the team's pool".to_owned(),
            "unattended" => "Paused: ran its turns on its own".to_owned(),
            // Stopped by you or an agent: not news.
            _ => continue,
        };
        waiting.news.push(News {
            session,
            key: format!("paused:{paused}"),
            title,
            body,
            urgency: Urgency::Normal,
        });
    }
    Ok(waiting)
}

impl Notifier {
    /// Sweeps every 30 seconds, and after chats change at most every 5, until the server stops.
    pub async fn run_sweeps(
        self: Arc<Self>,
        mut changed: watch::Receiver<()>,
        mut closed: watch::Receiver<bool>,
    ) {
        let mut wait = STARTUP_WAIT;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = closed.wait_for(|closed| *closed) => return,
            }
            if let Err(err) = self.sweep(Instant::now()).await {
                tracing::warn!(%err, "the notifications sweep failed");
            }
            tokio::select! {
                _ = tokio::time::sleep(EVERY - GAP) => {}
                Ok(()) = changed.changed() => {}
                _ = closed.wait_for(|closed| *closed) => return,
            }
            wait = GAP;
        }
    }

    /// One sweep at `now`, over each account with a device, or with email on where mail is set
    /// up. Accounts are swept at once, so one whose push service is slow holds up no other.
    pub async fn sweep(self: &Arc<Self>, now: Instant) -> rusqlite::Result<()> {
        let mails = self.mailer.is_some();
        let users: Vec<i64> = self
            .db
            .call(move |conn| {
                conn.prepare_cached(
                    "SELECT l.user_id FROM push_subscriptions s
                     JOIN logins l ON l.id = s.login_id
                     WHERE l.expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                     UNION SELECT id FROM users WHERE notify_email AND ?1",
                )?
                .query_map([mails], |row| row.get(0))?
                .collect()
            })
            .await?;
        let mut sweeps = JoinSet::new();
        for user in users {
            let user = UserId(user);
            let away = !self.presence.here(user, now);
            sweeps.spawn(Arc::clone(self).sweep_user(user, away, now));
        }
        finish(sweeps).await;
        Ok(())
    }

    /// Clears what was sent for chats whose wait ended, and while `away`, sends what wasn't.
    async fn sweep_user(
        self: Arc<Self>,
        user: UserId,
        away: bool,
        now: Instant,
    ) -> rusqlite::Result<()> {
        let (waiting, sent, failures) = self
            .db
            .call(move |conn| {
                let waiting = waiting(conn, user)?;
                let failures = schedules::untold_failures(conn, user)?;
                let sent: HashMap<i64, String> = conn
                    .prepare_cached(
                        "SELECT id, notified FROM chat_sessions
                         WHERE user_id = ?1 AND notified IS NOT NULL",
                    )?
                    .query_map([user.0], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let current: HashMap<i64, &str> = waiting
                    .news
                    .iter()
                    .map(|news| (news.session, news.key.as_str()))
                    .collect();
                for (session, key) in &sent {
                    if current.get(session) != Some(&key.as_str()) {
                        conn.execute(
                            "UPDATE chat_sessions SET notified = NULL WHERE id = ?1",
                            [session],
                        )?;
                    }
                }
                Ok((waiting, sent, failures))
            })
            .await?;
        if !away {
            return Ok(());
        }
        let mut sends = JoinSet::new();
        for failure in failures {
            let me = Arc::clone(&self);
            let count = waiting.count;
            sends.spawn(async move { me.send_failure(user, failure, count, now).await });
        }
        for news in waiting.news {
            if sent.get(&news.session) != Some(&news.key) {
                let me = Arc::clone(&self);
                sends.spawn(async move { me.send_news(user, news, waiting.count, now).await });
            }
        }
        finish(sends).await;
        Ok(())
    }

    /// Sends `news`, and keeps that it went. A push that failed for a passing reason (a
    /// timeout, a 429, a 5xx) on every device goes again at the next sweep.
    async fn send_news(
        &self,
        user: UserId,
        news: News,
        count: i64,
        now: Instant,
    ) -> rusqlite::Result<()> {
        let message = Message {
            title: news.title,
            body: news.body,
            url: format!("/chat/{}", news.session),
            count: Some(count),
        };
        let topic = format!("chat-{}", news.session);
        let sent = self
            .notify(user, &topic, &message, news.urgency, now)
            .await?;
        if sent.delivered == 0 && sent.failed > 0 {
            return Ok(());
        }
        let (session, key) = (news.session, news.key);
        self.db
            .call(move |conn| {
                conn.execute(
                    "UPDATE chat_sessions SET notified = ?2 WHERE id = ?1",
                    (session, key),
                )
            })
            .await?;
        Ok(())
    }
}

impl Notifier {
    /// A schedule's run that couldn't start, once, linking to the Agents page where schedules
    /// are. Kept as told unless the push failed for a passing reason on every device.
    async fn send_failure(
        &self,
        user: UserId,
        failure: Failure,
        count: i64,
        now: Instant,
    ) -> rusqlite::Result<()> {
        let mut body = format!("Didn't run: {}", failure.reason);
        if failure.switched_off {
            body.push_str(". Off after 3 failures");
        }
        let message = Message {
            title: failure.name,
            body,
            url: "/agents".to_owned(),
            count: Some(count),
        };
        let topic = format!("schedule-{}", failure.id);
        let sent = self
            .notify(user, &topic, &message, Urgency::Normal, now)
            .await?;
        if sent.delivered == 0 && sent.failed > 0 {
            return Ok(());
        }
        let (id, at) = (failure.id, failure.at);
        self.db
            .call(move |conn| schedules::told(conn, id, &at))
            .await
    }
}

/// Waits for every task in `tasks`, logging any that failed.
async fn finish(mut tasks: JoinSet<rusqlite::Result<()>>) {
    while let Some(done) = tasks.join_next().await {
        match done {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::warn!(%err, "a notification wasn't sent"),
            Err(err) => tracing::error!(%err, "a notification's task failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::agreement::PrivateKey;
    use rusqlite::params;
    use serde_json::Value;

    use super::super::send::tests::{Got, push_service, setup};
    use super::*;
    use crate::agents::{self, Ask};
    use crate::chat_completions::{Completion, FinishReason, ToolCall};
    use crate::db::Db;

    /// Session `id` of `user`'s, hired by `parent` (a chat with the Director when `None`).
    fn insert_agent(conn: &Connection, id: i64, user: UserId, parent: Option<i64>, role: &str) {
        let team = crate::sessions::tests::owner(conn, user).team.id;
        conn.execute(
            "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos, parent_id)
             VALUES (?1, ?2, ?3, ?4, 'm', ?5, 1000, ?6)",
            params![id, user.0, team, format!("Agent {id}"), role, parent],
        )
        .unwrap();
    }

    /// Session `asker` waits for the user's OK on a `files_write` call named `call`.
    fn ask(conn: &Connection, asker: i64, call: &str) -> rusqlite::Result<()> {
        let call = ToolCall {
            id: call.into(),
            name: "files_write".into(),
            arguments: "{}".into(),
        };
        let reply = Completion {
            text: None,
            thinking: None,
            tool_calls: vec![call.clone()],
            native: None,
            model: "m".into(),
            cost: None,
            prompt_tokens: None,
            completion_tokens: None,
            cached_tokens: None,
            cache_write_tokens: None,
            finish_reason: FinishReason::Stop,
            call_ms: None,
        };
        crate::chat_store::insert_assistant(conn, asker, None, "openrouter", None, &reply)?;
        assert_eq!(
            agents::wait(conn, asker, &call, Ask::Protected)?,
            agents::Holder::User
        );
        Ok(())
    }

    /// Ada, with a device at a stand-in push service, a chat with the Director (1) and the
    /// worker it hired (2).
    async fn team() -> (Db, UserId, Got, PrivateKey, Arc<Notifier>) {
        let (base, got) = push_service().await;
        let (db, ada, _, key) = setup(&base, &["phone"]).await;
        db.call(move |conn| {
            insert_agent(conn, 1, ada, None, "foreman");
            insert_agent(conn, 2, ada, Some(1), "worker");
            Ok(())
        })
        .await
        .unwrap();
        let notifier = Arc::new(Notifier::for_test(db.clone()));
        (db, ada, got, key, notifier)
    }

    /// What the stand-in push service got since last asked, opened.
    fn opened(got: &Got, key: &PrivateKey) -> Vec<(String, String, Value)> {
        got.lock()
            .unwrap()
            .drain(..)
            .map(|(_, headers, body)| {
                let plain = crate::push::decrypt(key, &[5u8; 16], &body).unwrap();
                let header = |name: &str| headers[name].to_str().unwrap().to_owned();
                (
                    header("urgency"),
                    header("topic"),
                    serde_json::from_slice(&plain).unwrap(),
                )
            })
            .collect()
    }

    async fn notified(db: &Db, session: i64) -> Option<String> {
        db.call(move |conn| {
            conn.query_row(
                "SELECT notified FROM chat_sessions WHERE id = ?1",
                [session],
                |row| row.get(0),
            )
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn an_ask_sends_once_while_away_nothing_while_here_and_then_when_you_leave() {
        let (db, ada, got, key, notifier) = team().await;
        db.call(|conn| ask(conn, 2, "a")).await.unwrap();
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        notifier.presence.beat(ada, "laptop", true, start);
        notifier.sweep(at(1)).await.unwrap();
        assert!(opened(&got, &key).is_empty(), "nothing while you're here");

        // You leave: it reaches you once the grace is over, and only once.
        notifier.presence.beat(ada, "laptop", false, at(2));
        notifier.sweep(at(10)).await.unwrap();
        assert!(opened(&got, &key).is_empty());
        notifier.sweep(at(40)).await.unwrap();
        let expected = serde_json::json!({
            "title": "Agent 2", "body": "Waits for your OK: files_write", "url": "/chat/2", "count": 1
        });
        assert_eq!(
            opened(&got, &key),
            [("high".into(), "chat-2".into(), expected)]
        );
        assert_eq!(notified(&db, 2).await.as_deref(), Some("ask:a"));
        notifier.sweep(at(70)).await.unwrap();
        assert!(opened(&got, &key).is_empty(), "sent once");

        // Decided: cleared, even while you're here; the next ask sends again once you're away.
        db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET awaiting_call_id = NULL WHERE id = 2",
                [],
            )
        })
        .await
        .unwrap();
        notifier.presence.beat(ada, "laptop", true, at(80));
        notifier.sweep(at(81)).await.unwrap();
        assert_eq!(notified(&db, 2).await, None);
        db.call(|conn| ask(conn, 2, "b")).await.unwrap();
        notifier.sweep(at(82)).await.unwrap();
        assert!(opened(&got, &key).is_empty());
        notifier.sweep(at(200)).await.unwrap();
        let sent = opened(&got, &key);
        assert_eq!(sent.len(), 1);
        assert_eq!(notified(&db, 2).await.as_deref(), Some("ask:b"));
    }

    #[tokio::test]
    async fn a_scheduled_runs_pause_and_a_run_that_didnt_start_are_each_sent_once() {
        let (db, ada, got, key, notifier) = team().await;
        db.call(move |conn| {
            // A run that hired nobody, paused at its budget.
            insert_agent(conn, 3, ada, None, "foreman");
            let fields = schedules::Fields {
                name: "Wiki lint".into(),
                team: crate::sessions::tests::owner(conn, ada).team.id,
                days: schedules::EVERY_DAY,
                minute: 120,
                enabled: true,
                spec: schedules::Spec {
                    text: "go".into(),
                    ..Default::default()
                },
            };
            let id = schedules::insert(conn, ada, &fields)?.unwrap().id;
            conn.execute(
                "UPDATE chat_sessions SET schedule_id = ?1, paused = 'budget' WHERE id = 3",
                [id],
            )?;
            schedules::record(conn, id, schedules::Outcome::Failed, Some("no key"))?;
            Ok(())
        })
        .await
        .unwrap();
        notifier.sweep(Instant::now()).await.unwrap();
        let mut sent = opened(&got, &key);
        sent.sort_by(|a, b| a.1.cmp(&b.1));
        let paused = serde_json::json!({
            "title": "Agent 3", "body": "Waiting for money in the team's pool", "url": "/chat/3", "count": 1
        });
        let failed = serde_json::json!({
            "title": "Wiki lint", "body": "Didn't run: no key", "url": "/agents", "count": 1
        });
        assert_eq!(
            sent,
            [
                ("normal".into(), "chat-3".into(), paused),
                ("normal".into(), "schedule-1".into(), failed)
            ]
        );
        notifier.sweep(Instant::now()).await.unwrap();
        assert!(opened(&got, &key).is_empty(), "each once");
    }

    /// A ticket's chat that hired nobody, paused for money, is sent as a scheduled run's is: nobody
    /// watched it start. The same chat without its ticket is just a chat, and sends nothing.
    #[tokio::test]
    async fn a_tickets_chat_paused_for_money_is_sent() {
        let (db, ada, got, key, notifier) = team().await;
        db.call(move |conn| {
            insert_agent(conn, 3, ada, None, "foreman");
            conn.execute(
                "UPDATE chat_sessions SET paused = 'budget' WHERE id = 3",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        notifier.sweep(Instant::now()).await.unwrap();
        assert!(opened(&got, &key).is_empty(), "just a chat");

        db.call(move |conn| {
            conn.execute(
                "INSERT INTO tickets (user_id, team_id, title, spec, priority, state, session_id)
                 VALUES (?1, ?2, 'Lint', '{}', 'now', 'running', 3)",
                params![ada.0, crate::sessions::tests::owner(conn, ada).team.id],
            )
        })
        .await
        .unwrap();
        notifier.sweep(Instant::now()).await.unwrap();
        let paused = serde_json::json!({
            "title": "Agent 3", "body": "Waiting for money in the team's pool", "url": "/chat/3", "count": 1
        });
        assert_eq!(
            opened(&got, &key),
            [("normal".into(), "chat-3".into(), paused)]
        );
    }

    #[tokio::test]
    async fn an_ask_whose_push_failed_for_a_passing_reason_goes_again_at_the_next_sweep() {
        let (base, got) = push_service().await;
        let (db, ada, _, _) = setup(&base, &["busy"]).await;
        db.call(move |conn| {
            insert_agent(conn, 1, ada, None, "foreman");
            insert_agent(conn, 2, ada, Some(1), "worker");
            ask(conn, 2, "a")
        })
        .await
        .unwrap();
        let notifier = Arc::new(Notifier::for_test(db.clone()));
        notifier.sweep(Instant::now()).await.unwrap();
        assert_eq!(notified(&db, 2).await, None, "a 429 isn't sent");
        notifier.sweep(Instant::now()).await.unwrap();
        assert_eq!(got.lock().unwrap().len(), 2, "tried again");
    }

    #[tokio::test]
    async fn an_ask_an_agent_holds_and_a_stopped_agent_send_nothing_budget_and_unattended_do() {
        let (db, ada, got, key, notifier) = team().await;
        let waiting = db
            .call(move |conn| {
                ask(conn, 2, "a")?;
                conn.execute(
                    "UPDATE chat_sessions SET awaiting_with = 1 WHERE id = 2",
                    [],
                )?;
                for (id, paused) in [(3, "stopped"), (4, "budget"), (5, "unattended")] {
                    insert_agent(conn, id, ada, Some(1), "worker");
                    conn.execute(
                        "UPDATE chat_sessions SET paused = ?2 WHERE id = ?1",
                        params![id, paused],
                    )?;
                }
                // A chat with the Director that hired no one is just a chat.
                insert_agent(conn, 6, ada, None, "foreman");
                conn.execute(
                    "UPDATE chat_sessions SET paused = 'unattended' WHERE id = 6",
                    [],
                )?;
                waiting(conn, ada)
            })
            .await
            .unwrap();
        assert_eq!(waiting.count, 3, "{waiting:?}");
        assert_eq!(
            waiting
                .news
                .iter()
                .map(|news| news.session)
                .collect::<Vec<_>>(),
            [4, 5]
        );

        notifier.sweep(Instant::now()).await.unwrap();
        let mut sent: Vec<(String, String, String)> = opened(&got, &key)
            .into_iter()
            .map(|(urgency, topic, message)| {
                (urgency, topic, message["body"].as_str().unwrap().to_owned())
            })
            .collect();
        // The pushes go at once, so they arrive in any order.
        sent.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(
            sent,
            [
                (
                    "normal".into(),
                    "chat-4".into(),
                    "Waiting for money in the team's pool".into()
                ),
                (
                    "normal".into(),
                    "chat-5".into(),
                    "Paused: ran its turns on its own".into()
                ),
            ]
        );
        // Lifted, then paused again: sent again.
        db.call(|conn| conn.execute("UPDATE chat_sessions SET paused = NULL WHERE id = 4", []))
            .await
            .unwrap();
        notifier.sweep(Instant::now()).await.unwrap();
        assert_eq!(notified(&db, 4).await, None);
        db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET paused = 'budget' WHERE id = 4",
                [],
            )
        })
        .await
        .unwrap();
        notifier.sweep(Instant::now()).await.unwrap();
        assert_eq!(opened(&got, &key).len(), 1);
    }
}
