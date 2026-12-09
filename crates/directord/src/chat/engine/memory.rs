//! The memory worker (`plans/memory-from-chats.md`): one task for the server that remembers each
//! chat nobody hired once it has gone quiet (`memory::next_due`), one chat at a time, on its
//! account's fast tier and its team's keys. A run holds its worst case against the chat's
//! budget, reads the chat past its last run, asks for the facts worth keeping (extract), merges
//! them into their pages (merge), and records what it spent as the chat's paid work.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use director_machine::transcripts::TranscriptFile;
use tokio::time::Instant;

use crate::budget;
use crate::chat::{Chat, NOT_IN_TEAM};
use crate::chat_completions::{Call, CallOptions, ChatError, Effort, Message};
use crate::compaction;
use crate::inference::{Ended, Route};
use crate::memory::distil::{self, Fact, PREFIX};
use crate::memory::transcript::{self, Transcript};
use crate::memory::{self, MAX_PAGES, Outcome};
use crate::money::UsdNanos;
use crate::notes::{MAX_NOTE_CHARS, Note};
use crate::pool::keys as key_balances;
use crate::sessions;
use crate::teams;
use crate::wiki::{self, Author, Refused};

mod import;

/// Reply limits: an extract's dozen facts in JSON, and a whole page.
const EXTRACT_OUTPUT_TOKENS: u32 = 2_000;
const MERGE_OUTPUT_TOKENS: u32 = 2_500;
/// What an extract call is sent beside its part, at most, in characters: the pages' list and two
/// notes. For the hold.
const EXTRACT_EXTRA_CHARS: usize = 8_000 + 2 * MAX_NOTE_CHARS;
/// What a merge call is sent at most, in characters: the page and a dozen facts.
const MERGE_CHARS: usize = 4_000 + MAX_NOTE_CHARS + distil::MAX_FACTS * 520;

/// When the worker looks and waits. `PACING`, except in tests.
#[derive(Clone, Copy, Debug)]
struct Pacing {
    /// How long a chat is quiet before it's due (`memory::QUIET`).
    quiet: Duration,
    /// With nothing due, how long until it looks again: a chat goes quiet without a word.
    idle: Duration,
    /// After a run failed: when its chat is tried again.
    retry: Duration,
    /// After a call that was limited or failed in a way that passes: the first wait, doubled
    /// after each one in a row, up to `max_backoff`.
    first_backoff: Duration,
    max_backoff: Duration,
    /// How long an account whose fast tier can't be called is passed over, unless told.
    skip: Duration,
    /// How long one call may take.
    call_limit: Duration,
}

const PACING: Pacing = Pacing {
    quiet: memory::QUIET,
    idle: Duration::from_secs(5 * 60),
    retry: Duration::from_secs(10 * 60),
    first_backoff: Duration::from_secs(60),
    max_backoff: Duration::from_secs(60 * 60),
    skip: Duration::from_secs(60 * 60),
    call_limit: Duration::from_secs(5 * 60),
};

/// What the worker remembers between runs.
#[derive(Default)]
struct State {
    /// The wait after the last limited or unavailable call, while they come in a row.
    backoff: Option<Duration>,
    /// Accounts passed over until then: their fast tier can't be called.
    skipped: HashMap<i64, Instant>,
    /// Each import's transcripts still to look at, the oldest first, as its machine listed them.
    listed: HashMap<i64, VecDeque<TranscriptFile>>,
}

/// What `Chat::remember_next` did.
#[derive(Debug, PartialEq)]
enum Step {
    /// Ran a chat, or stored why it couldn't: the next may follow.
    Stored,
    /// Passed over an account, or a chat a turn took meanwhile; nothing was stored.
    Skipped,
    /// Nothing is due: sleep this long, or until told.
    Idle(Duration),
    /// A call was limited or failed in a way that passes: wait this long.
    Backoff(Duration),
}

/// What a run's calls spent, for its `tool_spend` row.
#[derive(Default)]
struct Spent {
    calls: u32,
    unpriced: u32,
    cost: UsdNanos,
    prompt_tokens: u64,
    completion_tokens: u64,
}

/// Why a call gave no reply to use.
enum Failed {
    /// Limited, or the provider is down for now: wait, at least as long as it asked.
    Pause(Option<Duration>),
    /// Anything else: the run fails.
    Error(String),
}

/// Where a run's calls go, its chat and the page store.
struct Run {
    session: i64,
    route: Route,
    model: String,
    /// The account's personal team, whose wiki holds the pages.
    personal: i64,
    effort: Option<Effort>,
}

impl Chat {
    /// Wakes the memory worker to look for a chat that is due now: Remember past chats.
    pub(in crate::chat) fn memory_due(&self) {
        self.memory_wake.notify_one();
    }

    /// Remembers chats as they go quiet, from startup until the server has shut down.
    pub async fn run_memory(self: Arc<Self>) {
        let mut closed = self.closed.subscribe();
        let mut state = State::default();
        loop {
            let step = self
                .remember_next(PACING, &mut state)
                .await
                .unwrap_or_else(|err| {
                    tracing::error!(error = %err, "couldn't remember a chat");
                    Step::Idle(PACING.retry)
                });
            match step {
                Step::Stored | Step::Skipped => {}
                Step::Idle(wait) => tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = self.memory_wake.notified() => {
                        state.skipped.clear();
                        state.listed.clear();
                    }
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

    /// Runs the chat most recently due, or says how long to wait.
    async fn remember_next(&self, pacing: Pacing, state: &mut State) -> rusqlite::Result<Step> {
        let now = Instant::now();
        state.skipped.retain(|_, until| *until > now);
        let skip: Vec<i64> = state.skipped.keys().copied().collect();
        let due = self
            .db
            .call(move |conn| memory::next_due(conn, pacing.quiet, &skip))
            .await?;
        let Some(due) = due else {
            return self.import_next(pacing, state).await;
        };
        let session = due.session;
        let settings = self
            .db
            .call(move |conn| sessions::settings(conn, session))
            .await?;
        let Some(team) = settings.team else {
            let why = NOT_IN_TEAM.to_owned();
            self.store_run(session, Outcome::Waits { why }).await?;
            return Ok(Step::Stored);
        };
        let (route, model) = match self.fast_route(due.user, team).await? {
            Ok(fast) => fast,
            Err(why) => {
                tracing::info!(user = due.user.0, %why, "memory passes over an account");
                state.skipped.insert(due.user.0, now + pacing.skip);
                return Ok(Step::Skipped);
            }
        };
        let through = due.through;
        let read = self
            .db
            .read(move |conn| transcript::read(conn, session, through))
            .await?;
        let Some(read) = read else {
            return Ok(Step::Skipped);
        };
        if read.parts.is_empty() {
            self.store_run(session, Outcome::Done { head: read.head })
                .await?;
            return Ok(Step::Stored);
        }
        let user = due.user;
        let personal = self
            .db
            .call(move |conn| Ok(teams::personal(conn, user)?.map(|team| team.id)))
            .await?;
        let Some(personal) = personal else {
            let why = "the account has no personal team".to_owned();
            self.store_run(session, Outcome::Waits { why }).await?;
            return Ok(Step::Stored);
        };
        if settings.role.is_some() && settings.team.is_some() {
            match self.hold_run(session, (&route, &model), &read).await? {
                Held::Yes => {}
                Held::Busy => return Ok(Step::Skipped),
                Held::No(why) => {
                    self.store_run(session, Outcome::Waits { why }).await?;
                    return Ok(Step::Stored);
                }
            }
        }
        let effort = self.inference.lowest_effort(&route, &model).await;
        let run = Run {
            session,
            route,
            model,
            personal,
            effort,
        };
        let mut spent = Spent::default();
        let result = self.run(&run, &read, pacing, &mut spent).await?;
        let (outcome, step) = match result {
            Ok(()) => {
                state.backoff = None;
                (Outcome::Done { head: read.head }, Step::Stored)
            }
            Err(Failed::Error(error)) => {
                state.backoff = None;
                tracing::warn!(session, %error, "a memory run failed");
                let failed = Outcome::Failed {
                    error,
                    retry_in: pacing.retry,
                };
                (failed, Step::Stored)
            }
            Err(Failed::Pause(asked)) => {
                let wait = state
                    .backoff
                    .map_or(pacing.first_backoff, |last| last * 2)
                    .min(pacing.max_backoff);
                state.backoff = Some(wait);
                let asked = asked.map_or(wait, |asked| asked.min(pacing.max_backoff));
                let why = "the fast tier's provider asked to wait".to_owned();
                (Outcome::Waits { why }, Step::Backoff(wait.max(asked)))
            }
        };
        let call_id = format!("memory-{}", read.head);
        self.end_run(&run, call_id, &spent, move |conn| {
            memory::store(conn, session, &outcome)
        })
        .await?;
        Ok(step)
    }

    /// The calls of a run: an extract for each part, then a merge for each page its facts touch,
    /// each written as a revision by the chat. `Err` when a call fails or an extract's reply
    /// isn't what was asked for; a merged page that fails its checks is left as it was.
    async fn run(
        &self,
        run: &Run,
        read: &Transcript,
        pacing: Pacing,
        spent: &mut Spent,
    ) -> rusqlite::Result<Result<(), Failed>> {
        let personal = run.personal;
        let (pages, notes) = self
            .db
            .read(move |conn| {
                let notes = [Note::User, Note::Environment]
                    .into_iter()
                    .map(|note| {
                        let text = wiki::read(conn, personal, &note.path())?;
                        Ok((note.name(), text.map(|page| page.text).unwrap_or_default()))
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((memory::pages(conn, personal)?, notes))
            })
            .await?;
        let notes: Vec<(&str, &str)> = notes.iter().map(|(n, t)| (*n, t.as_str())).collect();
        let mut facts = Vec::new();
        for part in &read.parts {
            let messages = distil::extract_messages(&read.title, part, &pages, &notes);
            let reply = match self
                .ask(run, &messages, EXTRACT_OUTPUT_TOKENS, pacing, spent)
                .await
            {
                Ok(reply) => reply,
                Err(failed) => return Ok(Err(failed)),
            };
            match distil::parse_facts(&reply, last_day(part)) {
                Ok(found) => facts.extend(found),
                Err(why) => return Ok(Err(Failed::Error(why))),
            }
        }
        let (by_page, dropped) = distil::by_page(facts);
        if dropped > 0 {
            tracing::info!(
                session = run.session,
                dropped,
                "a memory run left facts for later"
            );
        }
        let mut count = pages.len();
        for (page, facts) in by_page {
            match self
                .merge(run, &page, &facts, &mut count, pacing, spent)
                .await?
            {
                Ok(()) => {}
                Err(failed) => return Ok(Err(failed)),
            }
        }
        Ok(Ok(()))
    }

    /// Merges `facts` into page `page` (under `PREFIX`) and writes it, read again and merged once
    /// more when it changed meanwhile. A new page past `MAX_PAGES` (`count` there are) waits.
    async fn merge(
        &self,
        run: &Run,
        page: &str,
        facts: &[Fact],
        count: &mut usize,
        pacing: Pacing,
        spent: &mut Spent,
    ) -> rusqlite::Result<Result<(), Failed>> {
        let (session, personal) = (run.session, run.personal);
        let path = format!("{PREFIX}{page}");
        for _ in 0..2 {
            let read_path = path.clone();
            let now = self
                .db
                .read(move |conn| wiki::read(conn, personal, &read_path))
                .await?;
            if now.is_none() && *count >= MAX_PAGES {
                tracing::info!(session, %path, "memory is full: a new page waits");
                return Ok(Ok(()));
            }
            let text = now.as_ref().map(|page| page.text.as_str());
            let messages = distil::merge_messages(page, text, facts);
            let reply = match self
                .ask(run, &messages, MERGE_OUTPUT_TOKENS, pacing, spent)
                .await
            {
                Ok(reply) => reply,
                Err(failed) => return Ok(Err(failed)),
            };
            let merged = match distil::check_page(text, &reply) {
                Ok(merged) => merged,
                Err(why) => {
                    tracing::warn!(session, %path, %why, "a memory page was refused");
                    return Ok(Ok(()));
                }
            };
            let from = now.as_ref().map_or(0, |page| page.revision);
            let limits = self.storage;
            let write_path = path.clone();
            let written = self
                .db
                .call(move |conn| {
                    let tx = conn.transaction()?;
                    if !chat_exists(&tx, session)? {
                        return Ok(None);
                    }
                    let author = Author::Agent(session);
                    let written = wiki::write(
                        &tx,
                        limits,
                        personal,
                        &write_path,
                        Some(&merged),
                        author,
                        Some(from),
                    )?;
                    tx.commit()?;
                    Ok(Some(written))
                })
                .await?;
            match written {
                None => return Ok(Ok(())),
                Some(Ok(_)) => {
                    if now.is_none() {
                        *count += 1;
                    }
                    return Ok(Ok(()));
                }
                Some(Err(Refused::Stale { .. })) => continue,
                Some(Err(Refused::Invalid(why))) => {
                    tracing::warn!(session, %path, %why, "a memory page couldn't be written");
                    return Ok(Ok(()));
                }
            }
        }
        tracing::warn!(session, %path, "a memory page kept changing: it waits");
        Ok(Ok(()))
    }

    /// One call of a run, with no tools, at the model's weakest thinking level: its reply's text,
    /// counted in `spent` whatever came of it.
    async fn ask(
        &self,
        run: &Run,
        messages: &[Message],
        max_output_tokens: u32,
        pacing: Pacing,
        spent: &mut Spent,
    ) -> Result<String, Failed> {
        let call = Call {
            model: &run.model,
            options: CallOptions {
                effort: run.effort,
                max_output_tokens: Some(max_output_tokens),
                conversation: None,
                native_pdfs: false,
            },
            messages,
            tools: &[],
            on_delta: &|_| {},
        };
        let limit = tokio::time::sleep(pacing.call_limit);
        match self.inference.complete(&run.route, &call, limit).await {
            Ok(Ended::Replied(reply)) => {
                spent.count(reply.cost);
                spent.prompt_tokens += u64::from(reply.prompt_tokens.unwrap_or(0));
                spent.completion_tokens += u64::from(reply.completion_tokens.unwrap_or(0));
                match reply.text {
                    Some(text) if !text.trim().is_empty() => Ok(text),
                    _ => Err(Failed::Error("the reply was empty".to_owned())),
                }
            }
            Ok(Ended::Stopped { cost }) => {
                spent.count(cost);
                Err(Failed::Error(
                    ChatError::Timeout(pacing.call_limit).to_string(),
                ))
            }
            Err(ChatError::RateLimited { retry_after, .. }) => Err(Failed::Pause(retry_after)),
            Err(ChatError::Unavailable(_)) => Err(Failed::Pause(None)),
            Err(err) => {
                if let ChatError::PaymentRequired(_) = err {
                    key_balances::refused_for_credit(
                        &self.db,
                        run.route.team.id,
                        run.route.provider.id,
                    )
                    .await;
                }
                Err(Failed::Error(err.to_string()))
            }
        }
    }

    /// Holds the most a run on `read` can cost against chat `session`'s budget
    /// (`budget::reserve`): each part's extract and `MAX_PAGES_A_RUN` pages merged twice.
    async fn hold_run(
        &self,
        session: i64,
        (route, model): (&Route, &str),
        read: &Transcript,
    ) -> rusqlite::Result<Held> {
        let parts = u32::try_from(read.parts.len()).unwrap_or(u32::MAX);
        let merges = u32::try_from(2 * distil::MAX_PAGES_A_RUN).unwrap_or(u32::MAX);
        let extract_prompts = read.parts.iter().fold(0u32, |sum, part| {
            sum.saturating_add(compaction::tokens(part.len() + EXTRACT_EXTRA_CHARS))
        });
        let prompt_tokens =
            extract_prompts.saturating_add(merges.saturating_mul(compaction::tokens(MERGE_CHARS)));
        let output_tokens = parts
            .saturating_mul(EXTRACT_OUTPUT_TOKENS)
            .saturating_add(merges.saturating_mul(MERGE_OUTPUT_TOKENS));
        let worst = match self
            .inference
            .worst_case(route, model, prompt_tokens, output_tokens)
            .await
        {
            Ok(worst) => worst,
            Err(why) => {
                return Ok(Held::No(format!(
                    "what a call to the fast tier, {model}, could cost isn't known: {why}"
                )));
            }
        };
        self.db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let turn: Option<String> = tx.query_row(
                    "SELECT turn FROM chat_sessions WHERE id = ?1",
                    [session],
                    |row| row.get(0),
                )?;
                if turn.is_some() {
                    return Ok(Held::Busy);
                }
                let held = budget::reserve(&tx, session, worst)?;
                tx.commit()?;
                Ok(match held {
                    Ok(()) => Held::Yes,
                    Err(short) => Held::No(format!(
                        "remembering it could cost up to ${worst}, and {}",
                        short.why()
                    )),
                })
            })
            .await
    }

    /// Ends a run: records what it spent as the chat's paid work (`tool_spend`, as call
    /// `call_id`), lets go of its hold unless a turn has started meanwhile, and stores what it
    /// came to (`store`). Nothing, for a chat deleted meanwhile.
    async fn end_run<F>(
        &self,
        run: &Run,
        call_id: String,
        spent: &Spent,
        store: F,
    ) -> rusqlite::Result<()>
    where
        F: FnOnce(&rusqlite::Connection) -> rusqlite::Result<()> + Send + 'static,
    {
        let (session, team) = (run.session, run.route.team.id);
        let provider = run.route.provider.id;
        let machine = run.route.machine.as_ref().map(|machine| machine.id);
        let model = run.model.clone();
        let (calls, unpriced, cost) = (spent.calls, spent.unpriced, spent.cost);
        let tokens = (spent.prompt_tokens, spent.completion_tokens);
        self.db
            .call(move |conn| {
                let tx = conn.transaction()?;
                if !chat_exists(&tx, session)? {
                    return Ok(());
                }
                if calls > 0 {
                    let spend = budget::ToolSpend {
                        call_id: &call_id,
                        team: Some(team),
                        provider,
                        model: Some(&model),
                        machine,
                        calls,
                        unpriced_calls: unpriced,
                        cost,
                        prompt_tokens: Some(tokens.0),
                        completion_tokens: Some(tokens.1),
                    };
                    budget::record_tool_spend(&tx, session, &spend)?;
                }
                tx.execute(
                    "UPDATE chat_sessions SET reserved_nanos = 0 WHERE id = ?1 AND turn IS NULL",
                    [session],
                )?;
                store(&tx)?;
                tx.commit()
            })
            .await
    }

    /// Stores `outcome` as chat `session`'s run, for a run that made no call.
    async fn store_run(&self, session: i64, outcome: Outcome) -> rusqlite::Result<()> {
        self.db
            .call(move |conn| memory::store(conn, session, &outcome))
            .await
    }
}

/// Whether a run's hold was taken.
enum Held {
    Yes,
    /// A turn started meanwhile: the chat isn't quiet.
    Busy,
    /// Why not: the budget is short, or the model's price isn't known.
    No(String),
}

impl Spent {
    fn count(&mut self, cost: Option<UsdNanos>) {
        self.calls += 1;
        match cost {
            // Past $9 billion, the sum stops.
            Some(cost) => self.cost = self.cost.checked_add(cost).unwrap_or(self.cost),
            None => self.unpriced += 1,
        }
    }
}

/// Whether chat `session` is still there.
fn chat_exists(conn: &rusqlite::Connection, session: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM chat_sessions WHERE id = ?1)",
        [session],
        |row| row.get(0),
    )
}

/// The last day a part names (`## YYYY-MM-DD`, which starts every part): a fact's day when its
/// reply gives none.
fn last_day(part: &str) -> &str {
    part.lines()
        .rev()
        .find_map(|line| line.strip_prefix("## "))
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use rusqlite::params;
    use serde_json::{Value, json};

    use super::*;
    use axum::http::{Method, StatusCode};

    use crate::chat::test_support::{
        Harness, SESSION, app, call, gated, make_foreman, priced_harness, prices_of, text_reply,
    };

    /// No waiting: a chat is due as soon as it has something new.
    const QUICK: Pacing = Pacing {
        quiet: Duration::ZERO,
        idle: Duration::from_secs(60),
        retry: Duration::from_secs(600),
        first_backoff: Duration::from_secs(60),
        max_backoff: Duration::from_secs(3600),
        skip: Duration::from_secs(3600),
        call_limit: Duration::from_secs(10),
    };

    const FACTS: &str = r#"{"facts": [{"page": "projects/director", "fact": "Releases wait for main's CI to pass.", "date": "2026-12-02"}]}"#;
    const PAGE: &str =
        "# Director: the agent server\n- Releases wait for main's CI to pass. (2026-12-02)";

    /// `SESSION` as a chat with the Director with $1 an allowance, its account's fast tier
    /// `vendor/fast`, after a turn whose reply was the script's first.
    async fn chatted(script: Vec<crate::chat_completions::fake::Reply>) -> Harness {
        let h = priced_harness(prices_of(&["vendor/model", "vendor/fast"]), script).await;
        make_foreman(&h, SESSION, 1_000_000_000).await;
        let user = h.user;
        h.db.call(move |conn| {
            let tiers = json!({ "fast": { "provider": "openrouter", "model": "vendor/fast" } });
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                params![user.0, tiers.to_string()],
            )
            .map(drop)
        })
        .await
        .unwrap();
        h.say("Releases wait for main's CI to pass.").await;
        h
    }

    async fn remember(h: &Harness) -> Step {
        h.chat
            .remember_next(QUICK, &mut State::default())
            .await
            .unwrap()
    }

    /// The bodies of the requests made to the fast tier.
    fn fast_calls(h: &Harness) -> Vec<Value> {
        h.fake
            .seen()
            .iter()
            .filter(|seen| seen.body["model"] == "vendor/fast")
            .map(|seen| seen.body.clone())
            .collect()
    }

    fn user_text(body: &Value) -> String {
        body["messages"][1]["content"].as_str().unwrap().to_owned()
    }

    /// After a run: memory page `page`'s text and its revisions' chats; the run's watermark and
    /// error; and the memory spend's calls, provider and model.
    struct After {
        text: Option<String>,
        authors: Vec<Option<i64>>,
        run: (Option<i64>, Option<String>),
        spend: Vec<(i64, String, String)>,
    }

    fn after(h: &Harness, page: &str) -> After {
        let path = format!("{PREFIX}{page}");
        h.db.call_now(move |conn| {
            let text = conn
                .query_row(
                    "SELECT text FROM wiki_pages WHERE path = ?1",
                    [&path],
                    |row| row.get(0),
                )
                .ok();
            let authors = conn
                .prepare(
                    "SELECT r.session_id FROM wiki_revisions r JOIN wiki_pages p ON p.id = r.page_id
                     WHERE p.path = ?1 ORDER BY r.revision",
                )?
                .query_map([&path], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let run = conn
                .query_row("SELECT through_id, error FROM memory_runs", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .unwrap_or((None, None));
            let spend = conn
                .prepare(
                    "SELECT calls, provider, model FROM tool_spend WHERE call_id LIKE 'memory-%'",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(After {
                text,
                authors,
                run,
                spend,
            })
        })
        .unwrap()
    }

    fn head(h: &Harness) -> i64 {
        h.db.call_now(|conn| {
            conn.query_row(
                "SELECT head_id FROM chat_sessions WHERE id = ?1",
                [SESSION],
                |row| row.get(0),
            )
        })
        .unwrap()
    }

    #[tokio::test]
    async fn a_quiet_chat_is_remembered_on_the_fast_tier_as_its_paid_work() {
        let h = chatted(vec![
            text_reply("Noted."),
            text_reply(FACTS),
            text_reply(PAGE),
        ])
        .await;
        assert_eq!(remember(&h).await, Step::Stored);

        let After {
            text,
            authors,
            run,
            spend,
        } = after(&h, "projects/director");
        assert_eq!(text.as_deref(), Some(PAGE));
        assert_eq!(
            authors,
            [Some(SESSION)],
            "the change names the chat it came from"
        );
        assert_eq!(run, (Some(head(&h)), None));
        assert_eq!(
            spend,
            [(2, "openrouter".to_owned(), "vendor/fast".to_owned())]
        );
        let calls = fast_calls(&h);
        assert_eq!(calls.len(), 2);
        let extract = user_text(&calls[0]);
        assert!(
            extract.starts_with("Memory pages so far:\nnone yet\n"),
            "{extract}"
        );
        assert!(
            extract.contains(
                "\nUser: Releases wait for main's CI to pass.\nAssistant: Noted.\n</chat>"
            ),
            "{extract}"
        );
        assert!(calls[0].get("tools").is_none(), "no tools");
        assert_eq!(
            user_text(&calls[1]),
            "The page notes/memory/projects/director is new.\n\nNew facts:\n- Releases wait for \
             main's CI to pass. (2026-12-02)\n"
        );
        let held: i64 =
            h.db.call_now(|conn| {
                conn.query_row(
                    "SELECT reserved_nanos FROM chat_sessions WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(held, 0, "the hold is let go");
        assert_eq!(remember(&h).await, Step::Idle(QUICK.idle), "nothing new");
    }

    #[tokio::test]
    async fn a_chat_with_nothing_new_said_moves_on_without_a_call() {
        let h = chatted(vec![text_reply("Noted."), text_reply(r#"{"facts": []}"#)]).await;
        assert_eq!(remember(&h).await, Step::Stored);
        let After {
            text, run, spend, ..
        } = after(&h, "projects/director");
        assert_eq!((text, run.0), (None, Some(head(&h))), "nothing kept");
        assert_eq!(
            spend,
            [(1, "openrouter".to_owned(), "vendor/fast".to_owned())]
        );

        // Only the chat's own timer since: read, but not sent.
        h.db.call_now(|conn| {
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, from_session_id, parent_id)
                 VALUES (?1, 'user', 'Look again.', ?1, (SELECT head_id FROM chat_sessions WHERE id = ?1))",
                [SESSION],
            )
            .map(drop)
        })
        .unwrap();
        assert_eq!(remember(&h).await, Step::Stored);
        assert_eq!(after(&h, "x").run.0, Some(head(&h)));
        assert_eq!(fast_calls(&h).len(), 1);
    }

    /// Settings shows the fast tier memory runs on, or why it can't; Remember past chats lets
    /// the older chats be read, and wakes the worker.
    #[tokio::test]
    async fn settings_show_the_fast_tier_and_remember_past_chats() {
        let h = chatted(vec![text_reply("Noted.")]).await;
        let app = app(&h);
        let (status, body) = call(&app, Method::GET, "/memory", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["on"], &body["model"], &body["problem"], &body["past"]),
            (&json!(true), &json!("vendor/fast"), &Value::Null, &json!(0))
        );
        let user = h.user;
        h.db.call_now(move |conn| {
            conn.execute(
                "INSERT INTO director_settings (user_id, memory_from)
                 VALUES (?1, '2100-01-01T00:00:00.000Z')
                 ON CONFLICT (user_id) DO UPDATE SET memory_from = excluded.memory_from",
                [user.0],
            )
            .map(drop)
        })
        .unwrap();
        let (_, body) = call(&app, Method::GET, "/memory", None).await;
        assert_eq!(body["past"], 1, "older than memory");
        let (status, body) = call(&app, Method::POST, "/memory/past", None).await;
        assert_eq!((status, &body["past"]), (StatusCode::OK, &json!(0)));
        let woken = tokio::time::timeout(Duration::from_secs(5), h.chat.memory_wake.notified());
        assert!(woken.await.is_ok(), "the worker is woken");

        h.db.call_now(|conn| conn.execute("DELETE FROM model_tiers", []).map(drop))
            .unwrap();
        let (_, body) = call(&app, Method::GET, "/memory", None).await;
        assert_eq!(
            (&body["model"], &body["problem"]),
            (&Value::Null, &json!("no fast tier is set"))
        );
    }

    #[tokio::test]
    async fn an_account_without_a_fast_tier_is_passed_over() {
        let h = chatted(vec![text_reply("Noted.")]).await;
        h.db.call_now(|conn| conn.execute("DELETE FROM model_tiers", []).map(drop))
            .unwrap();
        let mut state = State::default();
        let step = h.chat.remember_next(QUICK, &mut state).await.unwrap();
        assert_eq!(step, Step::Skipped);
        let step = h.chat.remember_next(QUICK, &mut state).await.unwrap();
        assert_eq!(step, Step::Idle(QUICK.idle), "its chats wait");
        assert_eq!(after(&h, "x").run, (None, None), "nothing stored");
        assert!(fast_calls(&h).is_empty());
    }

    #[tokio::test]
    async fn an_extract_that_isnt_json_fails_the_run_and_is_paid_for() {
        let h = chatted(vec![text_reply("Noted."), text_reply("I'd rather not.")]).await;
        assert_eq!(remember(&h).await, Step::Stored);
        let After { run, spend, .. } = after(&h, "x");
        assert_eq!(run, (None, Some("the reply held no JSON".to_owned())));
        assert_eq!(spend.len(), 1, "its call is counted");
        assert_eq!(
            remember(&h).await,
            Step::Idle(QUICK.idle),
            "tried again later"
        );
    }

    #[tokio::test]
    async fn a_page_changed_meanwhile_is_merged_again_from_its_new_text() {
        let merged = "# Director: the agent server\n- Ana reviews it. (2026-12-01)\n- Releases wait for main's CI to pass. (2026-12-02)";
        let g = gated(vec![text_reply(PAGE)]);
        let mut script = vec![text_reply("Noted."), text_reply(FACTS)];
        script.extend(g.replies);
        script.push(text_reply(merged));
        let h = chatted(script).await;
        let chat = Arc::clone(&h.chat);
        let run = tokio::spawn(async move {
            chat.remember_next(QUICK, &mut State::default())
                .await
                .unwrap()
        });
        g.arrived.wait(0).await;
        let (user, limits) = (h.user, h.chat.storage);
        h.db.call(move |conn| {
            let personal = teams::personal(conn, user)?.unwrap().id;
            let path = format!("{PREFIX}projects/director");
            let text = "# Director: the agent server\n- Ana reviews it. (2026-12-01)";
            wiki::write(
                conn,
                limits,
                personal,
                &path,
                Some(text),
                Author::Person(user),
                Some(0),
            )?
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
        g.gates[0].notify_one();
        assert_eq!(run.await.unwrap(), Step::Stored);

        let After {
            text,
            authors,
            spend,
            ..
        } = after(&h, "projects/director");
        assert_eq!(text.as_deref(), Some(merged));
        assert_eq!(
            authors,
            [None, Some(SESSION)],
            "the person's, then the chat's"
        );
        assert_eq!(spend[0].0, 3, "the extract and both merges");
        let again = user_text(&fast_calls(&h)[2]);
        assert!(
            again.contains(
                "<page>\n# Director: the agent server\n- Ana reviews it. (2026-12-01)\n</page>"
            ),
            "{again}"
        );
    }
}
