//! Delivering a notification: by push to each device, and by email when the account asked
//! (`plans/notifications.md`, Email); and finished work, told at a turn's end.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, watch};

use super::Notifier;
use super::send::{Sent, Urgency};
use crate::auth::UserId;
use crate::chat::Finished;
use crate::poison::exit_on_poison;
use crate::push::{self, Message};

/// Finished work shows this much of the reply.
const FINISHED_CHARS: usize = 80;
/// A chat is emailed about at most once in this long.
const EMAIL_GAP: Duration = Duration::from_secs(60 * 60);
const SUBJECT_CHARS: usize = 120;

impl Notifier {
    /// `message`, about `topic` (`chat-<id>` or `schedule-<id>`), to each of `user`'s devices,
    /// and by email when they asked.
    pub(super) async fn notify(
        &self,
        user: UserId,
        topic: &str,
        message: &Message,
        urgency: Urgency,
        now: Instant,
    ) -> rusqlite::Result<Sent> {
        let sent = self.push(user, None, message, urgency, topic).await?;
        self.email(user, topic, message, now).await?;
        Ok(sent)
    }

    /// `message` by email, when this server sends mail, the account turned email on, and its
    /// topic wasn't emailed about in the last hour. A failure is logged (`Mailer::send`).
    async fn email(
        &self,
        user: UserId,
        topic: &str,
        message: &Message,
        now: Instant,
    ) -> rusqlite::Result<()> {
        let Some(mailer) = &self.mailer else {
            return Ok(());
        };
        let (on, to): (bool, String) = self
            .db
            .call(move |conn| {
                conn.query_row(
                    "SELECT notify_email, email FROM users WHERE id = ?1",
                    [user.0],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await?;
        if !on {
            return Ok(());
        }
        {
            let mut emailed = self
                .emailed
                .lock()
                .unwrap_or_else(|_| exit_on_poison("the emailed chats"));
            emailed.retain(|_, at| now.saturating_duration_since(*at) < EMAIL_GAP);
            if emailed.contains_key(topic) {
                return Ok(());
            }
            emailed.insert(topic.to_owned(), now);
        }
        let subject = push::cut(
            &format!("{}: {}", message.title, message.body),
            SUBJECT_CHARS,
        );
        let body = format!(
            "{}\n\n{}\n\nTurn these emails off in Director's settings, under Notifications.\n",
            message.body,
            mailer.link(&message.url)
        );
        let _ = mailer.send(&to, &subject, body).await;
        Ok(())
    }

    /// Tells each finished chat (`Chat::watch_finished`) until the server stops, each in its
    /// own task, so a slow push service holds up no other. One that finishes just after a start
    /// waits as the sweep does, for open tabs to say they're here.
    pub async fn run_finished(
        self: Arc<Self>,
        mut finished: broadcast::Receiver<Finished>,
        mut closed: watch::Receiver<bool>,
    ) {
        let started = Instant::now();
        loop {
            let told = tokio::select! {
                told = finished.recv() => told,
                _ = closed.wait_for(|closed| *closed) => return,
            };
            match told {
                Ok(finished) => {
                    let me = Arc::clone(&self);
                    tokio::spawn(async move {
                        let wait = super::sweep::STARTUP_WAIT.saturating_sub(started.elapsed());
                        tokio::time::sleep(wait).await;
                        if let Err(err) = me.tell_finished(finished, Instant::now()).await {
                            tracing::warn!(%err, "couldn't send a finished chat's notification");
                        }
                    });
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "finished chats went untold");
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// A chat's finished work, with the reply's first words, while its owner is away and has
    /// finished work on. Sent only now: it doesn't wait for them, so it isn't swept.
    pub async fn tell_finished(&self, finished: Finished, now: Instant) -> rusqlite::Result<()> {
        let user = finished.user;
        if self.presence.here(user, now) {
            return Ok(());
        }
        let (on, waiting) = self
            .db
            .call(move |conn| {
                let on: bool = conn.query_row(
                    "SELECT notify_finished FROM users WHERE id = ?1",
                    [user.0],
                    |row| row.get(0),
                )?;
                Ok((on, super::sweep::waiting(conn, user)?.count))
            })
            .await?;
        if !on {
            return Ok(());
        }
        let text = finished
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let body = match text.is_empty() {
            true => "Finished".to_owned(),
            false => push::cut(&text, FINISHED_CHARS),
        };
        let message = Message {
            title: finished.title,
            body,
            url: format!("/chat/{}", finished.session),
            count: Some(waiting),
        };
        let topic = format!("chat-{}", finished.session);
        self.notify(user, &topic, &message, Urgency::Normal, now)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::super::send::tests::{push_service, setup};
    use super::*;
    use crate::db::Db;
    use crate::mail::Mailer;

    fn finished(session: i64, text: &str) -> Finished {
        Finished {
            user: UserId(1),
            session,
            title: "Fix the build".into(),
            text: text.into(),
        }
    }

    async fn set(db: &Db, sql: &'static str) {
        db.call(move |conn| conn.execute(sql, [])).await.unwrap();
    }

    #[tokio::test]
    async fn finished_work_sends_the_replys_first_words_while_away_and_nothing_when_off_or_here() {
        let (base, got) = push_service().await;
        let (db, ada, _, key) = setup(&base, &["phone"]).await;
        assert_eq!(ada, UserId(1));
        let notifier = Notifier::for_test(db.clone());
        let reply = "The build passes again.\n\nI changed the lockfile, then ran every test twice to be sure nothing else broke.";
        notifier
            .tell_finished(finished(7, reply), Instant::now())
            .await
            .unwrap();
        let sent: Vec<Value> = got
            .lock()
            .unwrap()
            .drain(..)
            .map(|(_, _, body)| {
                serde_json::from_slice(&push::decrypt(&key, &[5u8; 16], &body).unwrap()).unwrap()
            })
            .collect();
        let body =
            "The build passes again. I changed the lockfile, then ran every test twice to be…";
        assert_eq!(body.chars().count(), FINISHED_CHARS);
        assert_eq!(
            sent,
            [
                serde_json::json!({ "title": "Fix the build", "body": body, "url": "/chat/7", "count": 0 })
            ]
        );

        // Here, or with finished work off: nothing.
        notifier.presence.beat(ada, "laptop", true, Instant::now());
        notifier
            .tell_finished(finished(7, "Done."), Instant::now())
            .await
            .unwrap();
        notifier.presence.beat(ada, "laptop", false, Instant::now());
        set(&db, "UPDATE users SET notify_finished = 0").await;
        let later = Instant::now() + Duration::from_secs(60);
        notifier
            .tell_finished(finished(7, "Done."), later)
            .await
            .unwrap();
        assert!(got.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn email_goes_at_most_once_per_chat_an_hour_and_not_when_off() {
        let (base, _got) = push_service().await;
        let (db, _, _, _) = setup(&base, &["phone"]).await;
        let (mailer, stub) = Mailer::stub("https://director.example.com");
        let mut notifier = Notifier::for_test(db.clone());
        notifier.mailer = Some(mailer);
        let start = Instant::now();
        notifier
            .tell_finished(finished(7, "Done."), start)
            .await
            .unwrap();
        assert!(stub.messages().await.is_empty(), "off by default");

        set(&db, "UPDATE users SET notify_email = 1").await;
        notifier
            .tell_finished(finished(7, "Done."), start)
            .await
            .unwrap();
        let sent = stub.messages().await;
        let [(envelope, raw)] = &sent[..] else {
            panic!("{} emails", sent.len())
        };
        assert_eq!(envelope.to()[0].to_string(), "ada@example.com");
        assert!(raw.contains("Subject: Fix the build: Done."), "{raw}");
        assert!(raw.contains("https://director.example.com/chat/7"), "{raw}");

        // Not again for that chat within the hour; another chat's goes.
        let at = |minutes: u64| start + Duration::from_secs(minutes * 60);
        notifier
            .tell_finished(finished(7, "Done again."), at(59))
            .await
            .unwrap();
        notifier
            .tell_finished(finished(8, "Done."), at(59))
            .await
            .unwrap();
        assert_eq!(stub.messages().await.len(), 2);
        notifier
            .tell_finished(finished(7, "Done again."), at(61))
            .await
            .unwrap();
        assert_eq!(stub.messages().await.len(), 3);
    }
}
