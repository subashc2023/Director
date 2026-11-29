//! The summarizer (`plans/summaries.md`): one task for the server that labels long user messages
//! with a free model, one call at a time, and stores each label (`summaries`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use crate::chat::Chat;
use crate::chat_completions::{Call, CallOptions, ChatError, Effort, Message};
use crate::inference::{Ended, Route};
use crate::openrouter::{OpenRouter, OpenRouterError};
use crate::providers::{self, Base};
use crate::summaries::{self, Outcome, SummaryModel, Waiting};
use crate::teams::Team;

/// What the model is told, before the message.
const PROMPT: &str = "You write labels for a chat app's sidebar. Reply with only a label of at \
                      most 8 words saying what the user's message is about, in the message's \
                      language. No quotes, no final period.";

/// Most of a message the model is sent, in characters: its start says what it's about.
const MAX_SENT_CHARS: usize = 4_000;

/// A label is a few words; a model that thinks anyway has room to finish.
const MAX_OUTPUT_TOKENS: u32 = 100;

/// When the summarizer calls and waits. `PACING`, except in tests.
#[derive(Clone, Copy, Debug)]
pub(in crate::chat) struct Pacing {
    /// At least this between two calls: free models allow about 20 a minute.
    pub between: Duration,
    /// After a call that was limited or failed in a way that passes (`ChatError::RateLimited`,
    /// `Unavailable`): the first wait, doubled after each one in a row, up to `max_backoff`.
    pub first_backoff: Duration,
    pub max_backoff: Duration,
    /// After every model failed for a message: when it's tried again.
    pub retry: Duration,
    /// How long a team without the key a model needs is passed over, unless a new message comes.
    pub skip: Duration,
    /// How often a key's free requests left today are read again (OpenRouter's `/key`).
    pub reserve_check: Duration,
    /// The free requests a key keeps for its chats: at this many or fewer, it isn't used.
    /// `None`: no reserve, and `/key` isn't read.
    pub reserve: Option<u32>,
    /// How long one call may take.
    pub call_limit: Duration,
}

pub(in crate::chat) const PACING: Pacing = Pacing {
    between: Duration::from_secs(3),
    first_backoff: Duration::from_secs(60),
    max_backoff: Duration::from_secs(60 * 60),
    retry: Duration::from_secs(10 * 60),
    skip: Duration::from_secs(60 * 60),
    reserve_check: Duration::from_secs(10 * 60),
    reserve: Some(10),
    call_limit: Duration::from_secs(30),
};

/// The longest the summarizer sleeps with nothing to do before it looks again.
const IDLE_CHECK: Duration = Duration::from_secs(60 * 60);

/// What the summarizer calls with, and how often.
pub struct Summarizer {
    models: Vec<SummaryModel>,
    /// Reads each team's free requests left today.
    openrouter: Arc<OpenRouter>,
    pacing: Pacing,
}

impl Summarizer {
    /// `models` from `summaries::parse_models`: never empty.
    pub fn new(models: Vec<SummaryModel>, openrouter: Arc<OpenRouter>) -> Self {
        assert!(!models.is_empty(), "the summarizer needs a model");
        Self {
            models,
            openrouter,
            pacing: PACING,
        }
    }

    #[cfg(test)]
    pub(in crate::chat) fn with_pacing(mut self, pacing: Pacing) -> Self {
        self.pacing = pacing;
        self
    }
}

/// What the summarizer remembers between messages.
#[derive(Default)]
pub(in crate::chat) struct Memory {
    last_call: Option<Instant>,
    /// The wait after the last limited or unavailable call, while they come in a row.
    backoff: Option<Duration>,
    /// Teams passed over until then: they lack the key, or the account no longer may use them.
    skipped: HashMap<i64, Instant>,
    /// Each team's free requests left today, as last read, less the calls made since; when read.
    left: HashMap<i64, (Option<u32>, Instant)>,
}

/// What `Chat::summarize_next` did.
#[derive(Debug, PartialEq)]
pub(in crate::chat) enum Step {
    /// Labeled a message, or stored its failure: the next may follow.
    Stored,
    /// Passed over a team; nothing was stored.
    Skipped,
    /// Nothing is due: sleep this long, or until a message comes.
    Idle(Duration),
    /// A call was limited or failed in a way that passes: wait this long, whatever comes.
    Backoff(Duration),
}

/// How the calls for one message ended.
enum Tried {
    Labeled {
        label: String,
        model: String,
    },
    /// Every model failed in a way that counts; the last one's.
    Failed {
        model: String,
        error: String,
    },
    /// Limited, or failed in a way that passes: nothing counts.
    Pause(Option<Duration>),
    /// The team can't make the calls now.
    Skip,
    /// The team's key has too few free requests left today.
    Low,
}

impl Chat {
    /// Labels long user messages, from startup until the server has shut down: the newest that
    /// is due first, so a new chat's title comes within seconds, and older ones after. Started
    /// only when `DIRECTOR_SUMMARY_MODEL` isn't `off`.
    pub async fn run_summaries(self: Arc<Self>, summarizer: Summarizer) {
        let mut closed = self.closed.subscribe();
        let mut memory = Memory::default();
        loop {
            let step = self
                .summarize_next(&summarizer, &mut memory)
                .await
                .unwrap_or_else(|err| {
                    tracing::error!(error = %err, "couldn't label a long message");
                    Step::Idle(summarizer.pacing.retry)
                });
            match step {
                Step::Stored | Step::Skipped => {}
                Step::Idle(wait) => tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = self.summaries_wake.notified() => memory.skipped.clear(),
                    _ = closed.wait_for(|closed| *closed) => return,
                },
                Step::Backoff(wait) => tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    _ = closed.wait_for(|closed| *closed) => return,
                },
            }
            if *closed.borrow() {
                return;
            }
        }
    }

    /// Tells the summarizer a user message was stored, so it looks now, not at its next check.
    pub(in crate::chat) fn summaries_due(&self) {
        self.summaries_wake.notify_one();
    }

    /// Labels the next message due (`summaries::next_waiting`), or says how long to wait.
    pub(in crate::chat) async fn summarize_next(
        &self,
        summarizer: &Summarizer,
        memory: &mut Memory,
    ) -> rusqlite::Result<Step> {
        let pacing = summarizer.pacing;
        let now = Instant::now();
        memory.skipped.retain(|_, until| *until > now);
        let skip: HashSet<i64> = memory.skipped.keys().copied().collect();
        let waiting = self
            .db
            .call(move |conn| summaries::next_waiting(conn, &skip))
            .await?;
        let Some(waiting) = waiting else {
            let retry = self.db.call(|conn| summaries::next_retry_in(conn)).await?;
            let soonest_skip = memory.skipped.values().min().map(|until| *until - now);
            let wait = [retry.map(seconds), soonest_skip]
                .into_iter()
                .flatten()
                .fold(IDLE_CHECK, Duration::min);
            return Ok(Step::Idle(wait));
        };
        let Some(team) = waiting.team else {
            memory.skipped.insert(waiting.team_id, now + pacing.skip);
            return Ok(Step::Skipped);
        };
        match self.try_models(summarizer, memory, team, &waiting).await {
            Tried::Labeled { label, model } => {
                memory.backoff = None;
                let entry = waiting.entry;
                let retitled = self
                    .db
                    .call(move |conn| {
                        let tx = conn.transaction()?;
                        let outcome = Outcome::Labeled {
                            label: &label,
                            model: &model,
                        };
                        let retitled = summaries::store(&tx, entry, &outcome)?;
                        tx.commit()?;
                        Ok(retitled)
                    })
                    .await?;
                // The sidebar shows the new title now, not at its next look.
                if retitled {
                    self.list_changed();
                }
                Ok(Step::Stored)
            }
            Tried::Failed { model, error } => {
                memory.backoff = None;
                tracing::warn!(session = waiting.session, entry = waiting.entry, %model, %error, "a model couldn't label a message");
                let entry = waiting.entry;
                self.db
                    .call(move |conn| {
                        let outcome = Outcome::Failed {
                            model: &model,
                            error: &error,
                            retry_in: pacing.retry,
                        };
                        let tx = conn.transaction()?;
                        summaries::store(&tx, entry, &outcome)?;
                        tx.commit()
                    })
                    .await?;
                Ok(Step::Stored)
            }
            Tried::Pause(asked) => {
                let wait = memory
                    .backoff
                    .map_or(pacing.first_backoff, |last| last * 2)
                    .min(pacing.max_backoff);
                memory.backoff = Some(wait);
                Ok(Step::Backoff(asked.map_or(wait, |asked| asked.max(wait))))
            }
            Tried::Skip => {
                memory.skipped.insert(waiting.team_id, now + pacing.skip);
                Ok(Step::Skipped)
            }
            // Read again after `reserve_check`; until then, its team waits.
            Tried::Low => {
                memory
                    .skipped
                    .insert(waiting.team_id, now + pacing.reserve_check);
                Ok(Step::Skipped)
            }
        }
    }

    /// Asks each model in turn for `waiting`'s label until one gives it, on `team`'s keys.
    async fn try_models(
        &self,
        summarizer: &Summarizer,
        memory: &mut Memory,
        team: Team,
        waiting: &Waiting,
    ) -> Tried {
        let pacing = summarizer.pacing;
        let text: String = waiting.text.chars().take(MAX_SENT_CHARS).collect();
        let messages = [
            Message::System(PROMPT.to_owned()),
            Message::User(text.into()),
        ];
        let mut failed = None;
        for model in &summarizer.models {
            let route = Route {
                // The owner's model server (`Base::Variable`) is for the owner's teams, but here
                // the server makes the call, as the owner set it up to: the text stays on it.
                team: match model.provider.base {
                    Base::Variable(_) => Team {
                        deployment_keys: true,
                        ..team
                    },
                    _ => team,
                },
                provider: model.provider,
                machine: None,
            };
            if self.inference.ready(&route).is_err() {
                return Tried::Skip;
            }
            if model.provider.id == providers::DEFAULT_PROVIDER
                && let Some(reserve) = pacing.reserve
                && !self
                    .has_free_requests(summarizer, memory, team, reserve)
                    .await
            {
                return Tried::Low;
            }
            if let Some(last) = memory.last_call {
                tokio::time::sleep_until(last + pacing.between).await;
            }
            memory.last_call = Some(Instant::now());
            if let Some((left, _)) = memory.left.get_mut(&team.id) {
                *left = left.map(|left| left.saturating_sub(1));
            }
            let call = Call {
                model: &model.model,
                options: CallOptions {
                    // Ollama's thinking models take `none` only in recent versions.
                    effort: (model.provider.id == providers::DEFAULT_PROVIDER)
                        .then_some(Effort::None),
                    max_output_tokens: Some(MAX_OUTPUT_TOKENS),
                    conversation: None,
                    native_pdfs: false,
                },
                messages: &messages,
                tools: &[],
                on_delta: &|_| {},
            };
            let limit = tokio::time::sleep(pacing.call_limit);
            let error = match self.inference.complete(&route, &call, limit).await {
                Ok(Ended::Replied(reply)) => {
                    match reply.text.as_deref().and_then(summaries::label) {
                        Some(label) => {
                            return Tried::Labeled {
                                label,
                                model: model.name(),
                            };
                        }
                        None => "the reply had no label".to_owned(),
                    }
                }
                Ok(Ended::Stopped { .. }) => ChatError::Timeout(pacing.call_limit).to_string(),
                Err(ChatError::NotConfigured(_)) => return Tried::Skip,
                Err(ChatError::RateLimited { retry_after, .. }) => {
                    return Tried::Pause(retry_after);
                }
                Err(ChatError::Unavailable(_)) => return Tried::Pause(None),
                Err(err) => err.to_string(),
            };
            failed = Some((model.name(), error));
        }
        let (model, error) = failed.expect("there is a model");
        Tried::Failed { model, error }
    }

    /// Whether `team`'s OpenRouter key has more than `reserve` free requests left today, read
    /// at most every `reserve_check`. Yes when it can't be read: the call will say.
    async fn has_free_requests(
        &self,
        summarizer: &Summarizer,
        memory: &mut Memory,
        team: Team,
        reserve: u32,
    ) -> bool {
        let pacing = summarizer.pacing;
        let fresh = |(_, read): &(Option<u32>, Instant)| read.elapsed() < pacing.reserve_check;
        let left = match memory.left.get(&team.id).filter(|known| fresh(known)) {
            Some((left, _)) => *left,
            None => {
                let left = match summarizer.openrouter.key_status(team).await {
                    Ok(status) => {
                        let today = status.free_model_requests_today;
                        Some(today.limit.saturating_sub(today.used))
                    }
                    Err(OpenRouterError::NotConfigured { .. }) => None,
                    Err(err) => {
                        tracing::warn!(team = team.id, error = %err, "couldn't read a key's free requests left");
                        None
                    }
                };
                memory.left.insert(team.id, (left, Instant::now()));
                left
            }
        };
        left.is_none_or(|left| left > reserve)
    }
}

/// `seconds` from now as a wait: none for a time already past.
fn seconds(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds.max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::test_support::{Harness, SESSION, harness, keyless_openrouter, text_reply};
    use crate::chat_completions::fake::Reply;
    use crate::keys::Keys;
    use crate::openrouter::INFERENCE_KEY_VAR;
    use crate::sessions;
    use serde_json::{Value, json};

    const LONG: &str = "Can you help me figure out why the login page keeps redirecting me back \
                        to itself after I sign in with a passkey on Safari?";

    /// Nothing waits between calls, and no key's free requests are read.
    const QUICK: Pacing = Pacing {
        between: Duration::ZERO,
        first_backoff: Duration::from_secs(60),
        max_backoff: Duration::from_secs(60 * 60),
        retry: Duration::ZERO,
        skip: Duration::from_secs(60 * 60),
        reserve_check: Duration::from_secs(10 * 60),
        reserve: None,
        call_limit: Duration::from_secs(10),
    };

    fn summarizer(raw: &str) -> Summarizer {
        let models = summaries::parse_models(raw).unwrap().unwrap();
        Summarizer::new(models, keyless_openrouter()).with_pacing(QUICK)
    }

    /// A user entry in `session` with `text`, sent by agent `from` when it is set; its id.
    fn message(h: &Harness, session: i64, text: &str, from: Option<i64>) -> i64 {
        let text = text.to_owned();
        h.db.call_now(move |conn| {
            conn.query_row(
                "INSERT INTO chat_entries (session_id, kind, text, from_session_id)
                 VALUES (?1, 'user', ?2, ?3) RETURNING id",
                rusqlite::params![session, text, from],
                |row| row.get(0),
            )
        })
        .unwrap()
    }

    /// Each stored row: entry, label, attempts, and whether it is due again.
    fn stored(h: &Harness) -> Vec<(i64, Option<String>, i64, bool)> {
        h.db.call_now(|conn| {
            conn.prepare(
                "SELECT entry_id, summary, attempts, retry_at IS NOT NULL FROM summaries
                 ORDER BY entry_id",
            )?
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect()
        })
        .unwrap()
    }

    fn error_reply(status: u16) -> Reply {
        Reply::json(
            status,
            json!({ "error": { "message": format!("status {status}") } }),
        )
    }

    async fn next(h: &Harness, summarizer: &Summarizer, memory: &mut Memory) -> Step {
        h.chat.summarize_next(summarizer, memory).await.unwrap()
    }

    #[tokio::test]
    async fn a_long_message_is_labeled_once_and_others_are_never_sent() {
        let h = harness(vec![text_reply("\"Login redirect loop on Safari.\"")]).await;
        message(&h, SESSION, "a short one", None);
        let brief = format!("Brief: {LONG}");
        message(&h, SESSION, &brief, Some(SESSION));
        let long = message(&h, SESSION, LONG, None);
        let (summarizer, mut memory) = (summarizer(""), Memory::default());

        assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Stored);
        assert!(matches!(
            next(&h, &summarizer, &mut memory).await,
            Step::Idle(_)
        ));

        assert_eq!(
            stored(&h),
            [(long, Some("Login redirect loop on Safari".into()), 1, false)]
        );
        let seen = h.fake.seen();
        assert_eq!(seen.len(), 1);
        let body = &seen[0].body;
        assert_eq!(body["model"], "nvidia/nemotron-3.5-lightning:free");
        assert_eq!(body["reasoning"], json!({ "effort": "none" }));
        assert_eq!(body["messages"][0]["content"], PROMPT);
        assert_eq!(body["messages"][1]["content"], LONG);
        assert_eq!(body.get("tools"), None);
    }

    #[tokio::test]
    async fn the_newest_message_goes_first_and_a_long_one_is_cut() {
        let h = harness(vec![text_reply("Newer"), text_reply("Older")]).await;
        let long = format!("{LONG} {}", "x".repeat(MAX_SENT_CHARS));
        let older = message(&h, SESSION, &long, None);
        let newer = message(&h, SESSION, LONG, None);
        let (summarizer, mut memory) = (summarizer(""), Memory::default());
        for _ in 0..2 {
            assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Stored);
        }
        assert_eq!(
            stored(&h),
            [
                (older, Some("Older".into()), 1, false),
                (newer, Some("Newer".into()), 1, false)
            ]
        );
        let sent = h.fake.seen()[1].body["messages"][1]["content"].clone();
        assert_eq!(sent.as_str().unwrap().chars().count(), MAX_SENT_CHARS);
    }

    #[tokio::test]
    async fn a_limit_counts_nothing_and_a_refusal_passes_to_the_next_model() {
        let h = harness(vec![
            error_reply(429),
            error_reply(503),
            error_reply(404),
            text_reply("From the second model"),
        ])
        .await;
        let long = message(&h, SESSION, LONG, None);
        let (summarizer, mut memory) = (summarizer(""), Memory::default());

        let first = QUICK.first_backoff;
        assert_eq!(
            next(&h, &summarizer, &mut memory).await,
            Step::Backoff(first)
        );
        assert_eq!(
            next(&h, &summarizer, &mut memory).await,
            Step::Backoff(first * 2)
        );
        assert_eq!(stored(&h), []);
        assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Stored);

        assert_eq!(
            stored(&h),
            [(long, Some("From the second model".into()), 1, false)]
        );
        let models: Vec<Value> = h
            .fake
            .seen()
            .iter()
            .map(|seen| seen.body["model"].clone())
            .collect();
        assert_eq!(
            models,
            [
                "nvidia/nemotron-3.5-lightning:free",
                "nvidia/nemotron-3.5-lightning:free",
                "nvidia/nemotron-3.5-lightning:free",
                "google/gemma-4-26b-a4b-it:free"
            ]
        );
        assert_eq!(memory.backoff, None, "a label ends the backoff");
    }

    #[tokio::test]
    async fn after_three_failures_a_message_keeps_its_first_words() {
        let script = (0..3)
            .flat_map(|_| [error_reply(400), text_reply("")])
            .collect();
        let h = harness(script).await;
        let long = message(&h, SESSION, LONG, None);
        let (summarizer, mut memory) = (summarizer(""), Memory::default());
        for attempts in 1..=3 {
            assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Stored);
            assert_eq!(stored(&h), [(long, None, attempts, attempts < 3)]);
        }
        assert!(matches!(
            next(&h, &summarizer, &mut memory).await,
            Step::Idle(_)
        ));
        assert_eq!(h.fake.seen().len(), 6);
        let error: String = h
            .db
            .call_now(|conn| conn.query_row("SELECT error FROM summaries", [], |row| row.get(0)))
            .unwrap();
        assert_eq!(error, "the reply had no label");
    }

    #[tokio::test]
    async fn a_team_without_the_key_is_passed_over_until_a_message_comes() {
        let mut h = harness(vec![]).await;
        h.chat = Arc::new(Chat::new(
            h.db.clone(),
            crate::chat::test_support::inference_at(
                &h.fake,
                Keys::detached(&[]),
                h.chat.env.machines.clone(),
            ),
            h.chat.env.machines.clone(),
            Arc::new(crate::files::FileStore::scratch()),
            crate::chat::DEFAULT_MAX_TURNS,
            crate::storage::Limits::DEFAULT,
        ));
        message(&h, SESSION, LONG, None);
        let (summarizer, mut memory) = (summarizer(""), Memory::default());

        assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Skipped);
        let Step::Idle(wait) = next(&h, &summarizer, &mut memory).await else {
            panic!("not idle");
        };
        assert!(wait <= QUICK.skip && wait > QUICK.skip - Duration::from_secs(5));
        assert_eq!(stored(&h), []);
        assert_eq!(h.fake.seen().len(), 0);
    }

    #[tokio::test]
    async fn a_key_near_its_daily_free_requests_is_left_for_its_chats() {
        let mut key: Value =
            serde_json::from_str(include_str!("../../../fixtures/openrouter/key.json")).unwrap();
        key["data"]["free_model_daily_requests"] = json!({ "used": 40, "limit": 50 });
        let h = harness(vec![Reply::json(200, key)]).await;
        message(&h, SESSION, LONG, None);
        let openrouter = Arc::new(
            OpenRouter::new(
                h.fake.base.clone(),
                Keys::detached(&[(INFERENCE_KEY_VAR, "sk-test")]),
            )
            .unwrap(),
        );
        let models = summaries::parse_models("").unwrap().unwrap();
        let summarizer = Summarizer::new(models, openrouter).with_pacing(Pacing {
            reserve: Some(10),
            ..QUICK
        });
        let mut memory = Memory::default();

        assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Skipped);
        assert!(matches!(
            next(&h, &summarizer, &mut memory).await,
            Step::Idle(_)
        ));
        // Read once; the key isn't read again for `reserve_check`, even after a new message.
        memory.skipped.clear();
        assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Skipped);
        let paths: Vec<String> = h.fake.seen().iter().map(|seen| seen.path.clone()).collect();
        assert_eq!(paths, ["/key"]);
        assert_eq!(stored(&h), []);
    }

    #[tokio::test]
    async fn the_task_looks_when_a_message_comes_and_ends_with_the_server() {
        let h = harness(vec![text_reply("Woken")]).await;
        let task = tokio::spawn(Arc::clone(&h.chat).run_summaries(summarizer("")));
        // Idle: nothing is due yet.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let long = message(&h, SESSION, LONG, None);
        h.chat.summaries_due();
        tokio::time::timeout(Duration::from_secs(10), async {
            while stored(&h).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("labeled within 10 s");
        assert_eq!(stored(&h), [(long, Some("Woken".into()), 1, false)]);

        h.chat.shutdown().await;
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the task ends")
            .unwrap();
    }

    /// The title and `updated_at` of `session`.
    fn title_of(h: &Harness, session: i64) -> (String, String) {
        h.db.call_now(move |conn| {
            conn.query_row(
                "SELECT title, updated_at FROM chat_sessions WHERE id = ?1",
                [session],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
        .unwrap()
    }

    /// `SESSION` as `Chat::create_as` leaves a chat that starts with `text`: titled by it.
    fn starts_with(h: &Harness, text: &str) {
        let title = sessions::title_from(text);
        h.db.call_now(move |conn| {
            conn.execute("UPDATE chat_sessions SET title = ?1", [title])
                .map(drop)
        })
        .unwrap();
        message(h, SESSION, text, None);
    }

    #[tokio::test]
    async fn the_first_messages_label_becomes_the_title_and_the_list_hears() {
        let h = harness(vec![text_reply("Login redirect loop"), text_reply("Later")]).await;
        starts_with(&h, LONG);
        let (_, updated_at) = title_of(&h, SESSION);
        let (mut changed, _) = h.chat.watch_list();
        changed.mark_unchanged();
        let (summarizer, mut memory) = (summarizer(""), Memory::default());

        assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Stored);
        assert_eq!(
            title_of(&h, SESSION),
            ("Login redirect loop".to_owned(), updated_at.clone())
        );
        assert!(changed.has_changed().unwrap());

        // A later message's label leaves it.
        changed.mark_unchanged();
        message(&h, SESSION, &format!("And also: {LONG}"), None);
        assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Stored);
        assert_eq!(title_of(&h, SESSION).0, "Login redirect loop");
        assert!(!changed.has_changed().unwrap());
    }

    #[tokio::test]
    async fn renamed_scheduled_and_hired_chats_keep_their_titles() {
        let replies = (0..3).map(|_| text_reply("A label")).collect();
        let h = harness(replies).await;
        let user = h.user;
        // Renamed before the label landed.
        starts_with(&h, LONG);
        h.db.call_now(move |conn| sessions::rename(conn, user, SESSION, "Mine"))
            .unwrap();
        // Run by a schedule.
        let scheduled = h.new_session("vendor/model").await;
        // Hired by `SESSION`.
        let hired = h.new_session("vendor/model").await;
        h.db.call_now(move |conn| {
            conn.execute_batch(&format!(
                "INSERT INTO schedules (id, user_id, team_id, name, spec, days, minute,
                                        budget_nanos, enabled)
                 SELECT 1, user_id, team_id, 'Daily', '{{}}', 127, 0, 1, 0
                 FROM chat_sessions WHERE id = {SESSION};
                 UPDATE chat_sessions SET schedule_id = 1 WHERE id = {scheduled};
                 UPDATE chat_sessions SET role = 'worker', budget_nanos = 1,
                                          parent_id = {SESSION} WHERE id = {hired};"
            ))
        })
        .unwrap();
        for session in [scheduled, hired] {
            let title = sessions::title_from(LONG);
            h.db.call_now(move |conn| {
                conn.execute(
                    "UPDATE chat_sessions SET title = ?2 WHERE id = ?1",
                    rusqlite::params![session, title],
                )
                .map(drop)
            })
            .unwrap();
            message(&h, session, LONG, None);
        }
        let (summarizer, mut memory) = (summarizer(""), Memory::default());
        for _ in 0..3 {
            assert_eq!(next(&h, &summarizer, &mut memory).await, Step::Stored);
        }

        assert_eq!(title_of(&h, SESSION).0, "Mine");
        for session in [scheduled, hired] {
            assert_eq!(title_of(&h, session).0, sessions::title_from(LONG));
        }
        assert_eq!(stored(&h).len(), 3, "each is labeled for the rail");
    }
}
