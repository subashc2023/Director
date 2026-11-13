//! The Director's chat: one persistent conversation with the Director agent.
//!
//! `POST /api/chat` stores the user's message and starts a turn on a background task, then
//! answers at once. The turn is a loop: send the conversation to the model, store its reply,
//! run the tool calls it asked for, repeat until it answers in plain text or a limit is hit.
//! Every step is appended to SQLite as it happens (`chat_store`), so clients just poll and a
//! restart loses nothing but the call in flight. A turn is never resumed after a crash: that
//! would spend money with nobody watching.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use ts_rs::TS;

use crate::chat_completions::{ChatCompletions, FinishReason, Message, ToolCall};
use crate::chat_store::{self, ChatEntry, HISTORY_CHAR_BUDGET};
use crate::db::Db;
use crate::http::{ApiError, ApiErrorBody};
use crate::money::UsdNanos;
use crate::openrouter::OpenRouter;
use crate::tools::{self, Outcome, Tool};

/// Model calls in one turn, however the turn goes.
const MAX_MODEL_CALLS: usize = 10;
/// Tool calls run from one model reply; the rest get a "not run" result.
const MAX_TOOL_CALLS_PER_REPLY: usize = 16;
/// Longest user message, in characters. The web UI's textarea `maxLength` mirrors it.
pub const MAX_USER_CHARS: usize = 20_000;
/// How long `shutdown` lets a running turn reach its next checkpoint before aborting it.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// The Director's standing instructions. Today's date is appended each turn.
const SYSTEM_PROMPT: &str = "\
You are the Director: the chief of staff of a business's AI workforce. You talk with the \
business's owner and act through your tools.

Your tools:
- list_projects: lists all projects.
- create_project: creates a project with a name.
- get_budget: reads the OpenRouter credit balance and this key's spend, limit and budget.

Rules:
- Never say you did something unless a tool result in this conversation shows it. If a tool \
returns an error, say so.
- Keep replies short and plain.";

fn system_prompt(date: &str) -> String {
    format!("{SYSTEM_PROMPT}\n\nToday's date (UTC) is {date}.")
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct ChatState {
    /// Entries after the requested id, oldest first (see `GET /api/chat`).
    pub entries: Vec<ChatEntry>,
    /// Whether a turn is running. Read before the entries, so `false` means the entries are
    /// complete.
    pub running: bool,
    /// The model the Director thinks with.
    pub model: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
pub struct NewChatMessage {
    /// 1 to 20,000 characters, not blank. Stored as written.
    pub text: String,
}

/// The Director's conversation: at most one turn runs at a time.
pub struct Chat {
    db: Db,
    completions: Arc<ChatCompletions>,
    /// For the `get_budget` tool.
    openrouter: Arc<OpenRouter>,
    turn: Mutex<TurnState>,
}

enum TurnState {
    Idle,
    /// A start is storing its user message. Held so a second start can't slip in.
    Starting,
    Running {
        task: JoinHandle<()>,
        stop: Arc<AtomicBool>,
    },
}

impl TurnState {
    fn is_busy(&self) -> bool {
        match self {
            TurnState::Idle => false,
            TurnState::Starting => true,
            TurnState::Running { task, .. } => !task.is_finished(),
        }
    }
}

/// Why `start_turn` refused. Nothing was stored, except for `Db`, which may have been.
pub enum SendError {
    Blank,
    TooLong,
    /// The model endpoint has no API key.
    NotConfigured,
    /// A turn is already running.
    Busy,
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for SendError {
    fn from(err: rusqlite::Error) -> Self {
        SendError::Db(err)
    }
}

impl IntoResponse for SendError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            SendError::Blank => (StatusCode::BAD_REQUEST, "text must not be blank".to_owned()),
            SendError::TooLong => (
                StatusCode::BAD_REQUEST,
                format!("text must be at most {MAX_USER_CHARS} characters"),
            ),
            SendError::NotConfigured => (
                StatusCode::SERVICE_UNAVAILABLE,
                "OPENROUTER_API_KEY is not set, so the Director can't think. Set it and restart directord."
                    .to_owned(),
            ),
            SendError::Busy => (
                StatusCode::CONFLICT,
                "the Director is still working on the previous message".to_owned(),
            ),
            SendError::Db(err) => return ApiError::from(err).into_response(),
        };
        (status, Json(ApiErrorBody { error: message })).into_response()
    }
}

impl Chat {
    pub fn new(db: Db, completions: Arc<ChatCompletions>, openrouter: Arc<OpenRouter>) -> Self {
        Self {
            db,
            completions,
            openrouter,
            turn: Mutex::new(TurnState::Idle),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TurnState> {
        // Nothing runs while holding the lock that could panic.
        self.turn.lock().expect("chat turn lock poisoned")
    }

    /// Entries after `after` (see `chat_store::entries`), whether a turn is running, and the model.
    pub async fn state(&self, after: Option<i64>) -> rusqlite::Result<ChatState> {
        let running = self.lock().is_busy();
        let entries = self
            .db
            .call(move |conn| chat_store::entries(conn, after))
            .await?;
        Ok(ChatState {
            entries,
            running,
            model: self.completions.model().to_owned(),
        })
    }

    /// Stores `text` as the user's message and starts a turn on it; returns the stored entry
    /// without waiting for the turn. An interrupted earlier turn is repaired first.
    pub async fn start_turn(&self, text: String) -> Result<ChatEntry, SendError> {
        if text.trim().is_empty() {
            return Err(SendError::Blank);
        }
        if text.chars().count() > MAX_USER_CHARS {
            return Err(SendError::TooLong);
        }
        if !self.completions.has_key() {
            return Err(SendError::NotConfigured);
        }

        {
            let mut turn = self.lock();
            if turn.is_busy() {
                return Err(SendError::Busy);
            }
            *turn = TurnState::Starting;
        }
        // If this future is dropped while storing (the client went away), `Starting` must not
        // outlive it.
        let mut reservation = Reservation(self, true);

        let entry = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                chat_store::repair(&tx)?;
                let entry = chat_store::insert_user(&tx, &text)?;
                tx.commit()?;
                Ok(entry)
            })
            .await?;

        // Spawning and recording the task happen under one lock hold, with no await between.
        let stop = Arc::new(AtomicBool::new(false));
        let mut turn = self.lock();
        let task = tokio::spawn(run_turn(
            self.db.clone(),
            Arc::clone(&self.completions),
            Arc::clone(&self.openrouter),
            Arc::clone(&stop),
        ));
        *turn = TurnState::Running { task, stop };
        reservation.1 = false;
        Ok(entry)
    }

    /// Asks the running turn to stop at its next checkpoint: before its next model call or tool
    /// call. A model call already sent is not abandoned (it is already paid for). Does nothing
    /// when no turn is running.
    pub fn stop(&self) {
        if let TurnState::Running { task, stop } = &*self.lock()
            && !task.is_finished()
        {
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// Stops the running turn and waits up to `SHUTDOWN_GRACE` for it to reach a checkpoint,
    /// then aborts it. An aborted turn is repaired by the next `start_turn`.
    pub async fn shutdown(&self) {
        let running = match std::mem::replace(&mut *self.lock(), TurnState::Idle) {
            TurnState::Running { task, stop } => Some((task, stop)),
            _ => None,
        };
        if let Some((mut task, stop)) = running {
            stop.store(true, Ordering::SeqCst);
            if tokio::time::timeout(SHUTDOWN_GRACE, &mut task)
                .await
                .is_err()
            {
                tracing::warn!("the running chat turn didn't stop in time; aborting it");
                task.abort();
            }
        }
    }

    /// Waits for the running turn, if any, to finish on its own. Polls, so that `stop` keeps
    /// working while a test waits.
    #[cfg(test)]
    pub async fn wait_for_turn(&self) {
        while self.lock().is_busy() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

/// Resets the turn state to `Idle` on drop unless disarmed (`.1 == false`).
struct Reservation<'a>(&'a Chat, bool);

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.1 {
            *self.0.lock() = TurnState::Idle;
        }
    }
}

/// What a turn cost, for the log.
struct TurnStats {
    model_calls: u32,
    /// Sum of the calls that reported a cost.
    cost: UsdNanos,
    unpriced_calls: u32,
}

/// The turn task. Its outcome is in the transcript; the only thing left to do with a database
/// failure is to log it.
async fn run_turn(
    db: Db,
    completions: Arc<ChatCompletions>,
    openrouter: Arc<OpenRouter>,
    stop: Arc<AtomicBool>,
) {
    let mut stats = TurnStats {
        model_calls: 0,
        cost: UsdNanos::ZERO,
        unpriced_calls: 0,
    };
    if let Err(err) = drive_turn(&db, &completions, &openrouter, &stop, &mut stats).await {
        tracing::error!(error = %err, "chat turn aborted by a database error");
        if let Err(err) = notice(&db, "The turn stopped because of a database error.").await {
            tracing::error!(error = %err, "couldn't record the database error either");
        }
    }
    tracing::info!(
        model_calls = stats.model_calls,
        cost_nanodollars = stats.cost.nanos(),
        unpriced_calls = stats.unpriced_calls,
        "chat turn finished"
    );
}

async fn drive_turn(
    db: &Db,
    completions: &ChatCompletions,
    openrouter: &OpenRouter,
    stop: &AtomicBool,
    stats: &mut TurnStats,
) -> rusqlite::Result<()> {
    let specs = tools::specs();
    for _ in 0..MAX_MODEL_CALLS {
        if stop.load(Ordering::SeqCst) {
            return notice(db, "Stopped.").await;
        }

        let (date, history) = db
            .call(|conn| chat_store::history(conn, HISTORY_CHAR_BUDGET))
            .await?;
        let mut messages = vec![Message::System(system_prompt(&date))];
        messages.extend(history);
        let reply = match completions.complete(&messages, &specs).await {
            Ok(reply) => reply,
            Err(err) => {
                tracing::warn!(error = %err, "model call failed");
                return notice(db, format!("The model call failed: {err}")).await;
            }
        };

        stats.model_calls += 1;
        match reply.cost {
            Some(cost) => {
                // Cannot overflow: each cost is at most $9M and a turn has at most 10 calls.
                stats.cost = stats.cost.checked_add(cost).unwrap_or(stats.cost);
            }
            None => stats.unpriced_calls += 1,
        }
        let stored = reply.clone();
        db.call(move |conn| chat_store::insert_assistant(conn, &stored))
            .await?;

        if reply.finish_reason == FinishReason::Length {
            notice(
                db,
                "The model's reply hit the token limit and may be cut off.",
            )
            .await?;
        }
        if reply.tool_calls.is_empty() {
            if reply.text.is_none() {
                notice(
                    db,
                    format!(
                        "The model sent an empty reply (finish reason: {:?}).",
                        reply.finish_reason
                    ),
                )
                .await?;
            }
            return Ok(());
        }

        for (index, call) in reply.tool_calls.iter().enumerate() {
            if stop.load(Ordering::SeqCst) {
                skip(db, call, "not run: stopped by the user").await?;
            } else if index >= MAX_TOOL_CALLS_PER_REPLY {
                let why =
                    format!("not run: at most {MAX_TOOL_CALLS_PER_REPLY} tool calls per reply");
                skip(db, call, &why).await?;
            } else {
                run_tool(db, openrouter, call).await?;
            }
        }
    }
    notice(
        db,
        format!("Stopped after {MAX_MODEL_CALLS} model calls without a final answer."),
    )
    .await
}

/// Runs one tool call and stores its result. A database tool's effects and its result row
/// commit in one transaction: after a crash such a call either has its result or never ran.
/// `get_budget` only reads OpenRouter, so it runs first and its result is stored after.
async fn run_tool(db: &Db, openrouter: &OpenRouter, call: &ToolCall) -> rusqlite::Result<()> {
    let tool = match Tool::parse(&call.name, &call.arguments) {
        Ok(Tool::Db(tool)) => tool,
        Ok(Tool::GetBudget) => {
            let outcome = tools::get_budget(openrouter).await;
            return store_result(db, call, outcome).await;
        }
        Err(message) => return store_result(db, call, Outcome::error(message)).await,
    };
    let call = call.clone();
    db.call(move |conn| {
        let tx = conn.transaction()?;
        let outcome = tool.run(&tx)?;
        chat_store::insert_tool_result(&tx, &call, &outcome)?;
        tx.commit()
    })
    .await
}

/// Gives `call` an error result without running it.
async fn skip(db: &Db, call: &ToolCall, reason: &str) -> rusqlite::Result<()> {
    store_result(db, call, Outcome::error(reason)).await
}

async fn store_result(db: &Db, call: &ToolCall, outcome: Outcome) -> rusqlite::Result<()> {
    let call = call.clone();
    db.call(move |conn| chat_store::insert_tool_result(conn, &call, &outcome))
        .await
}

async fn notice(db: &Db, text: impl Into<String>) -> rusqlite::Result<()> {
    let text = text.into();
    db.call(move |conn| chat_store::insert_notice(conn, &text))
        .await
}

pub fn routes() -> Router<Arc<Chat>> {
    Router::new()
        .route("/chat", get(show).post(send))
        .route("/chat/stop", post(stop))
}

#[derive(Deserialize)]
struct After {
    after: Option<i64>,
}

/// Entries with `id > after`, oldest first, at most 500; without `after`, the newest 500.
async fn show(
    State(chat): State<Arc<Chat>>,
    Query(query): Query<After>,
) -> Result<Json<ChatState>, ApiError> {
    Ok(Json(chat.state(query.after).await?))
}

/// 202 with the stored user entry; the turn runs on. Takes JSON only, which is what keeps a
/// web page on another origin from starting a paid turn with a form post.
async fn send(
    State(chat): State<Arc<Chat>>,
    Json(input): Json<NewChatMessage>,
) -> Result<(StatusCode, Json<ChatEntry>), SendError> {
    let entry = chat.start_turn(input.text).await?;
    Ok((StatusCode::ACCEPTED, Json(entry)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopRequest {}

async fn stop(State(chat): State<Arc<Chat>>, Json(_): Json<StopRequest>) -> StatusCode {
    chat.stop();
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tokio::sync::Notify;
    use tower::ServiceExt;

    use super::*;
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::projects;
    use crate::secret::Secret;

    struct Harness {
        chat: Arc<Chat>,
        db: Db,
        fake: FakeEndpoint,
    }

    async fn harness(script: Vec<Reply>) -> Harness {
        let fake = FakeEndpoint::start(script).await;
        let completions = ChatCompletions::new(
            fake.base.clone(),
            Some(Secret::for_test("sk-test")),
            "vendor/model".into(),
        );
        let db = Db::open_in_memory().unwrap();
        let chat = Arc::new(Chat::new(
            db.clone(),
            Arc::new(completions),
            keyless_openrouter(),
        ));
        Harness { chat, db, fake }
    }

    /// An OpenRouter client with no keys: its account calls fail with `NotConfigured` before
    /// touching the network.
    fn keyless_openrouter() -> Arc<OpenRouter> {
        Arc::new(OpenRouter::new("http://127.0.0.1:9/api/v1".parse().unwrap(), None, None).unwrap())
    }

    impl Harness {
        /// Sends one user message, waits for the turn to end, and returns the whole transcript.
        async fn say(&self, text: &str) -> Vec<ChatEntry> {
            self.chat
                .start_turn(text.into())
                .await
                .ok()
                .expect("turn starts");
            self.chat.wait_for_turn().await;
            self.transcript().await
        }

        async fn transcript(&self) -> Vec<ChatEntry> {
            self.db
                .call(|conn| chat_store::entries(conn, None))
                .await
                .unwrap()
        }

        /// The `messages` of request number `n` (0-based) the fake received.
        fn request_messages(&self, n: usize) -> Vec<Value> {
            self.fake.seen()[n].body["messages"]
                .as_array()
                .unwrap()
                .clone()
        }
    }

    fn text_reply(text: &str) -> Reply {
        reply(json!({ "role": "assistant", "content": text }), "stop")
    }

    fn calls_reply(calls: &[(&str, &str, &str)]) -> Reply {
        let calls: Vec<Value> = calls
            .iter()
            .map(|(id, name, arguments)| {
                json!({ "id": id, "type": "function", "function": { "name": name, "arguments": arguments } })
            })
            .collect();
        reply(
            json!({
                "role": "assistant",
                "content": null,
                "reasoning_details": [{ "type": "reasoning.text", "text": "thinking" }],
                "tool_calls": calls,
            }),
            "tool_calls",
        )
    }

    fn reply(message: Value, finish: &str) -> Reply {
        Reply::json(
            200,
            json!({
                "model": "vendor/model-answered",
                "choices": [{ "index": 0, "finish_reason": finish, "message": message }],
                "usage": { "prompt_tokens": 100, "completion_tokens": 20, "cost": 0.000_012_5 },
            }),
        )
    }

    fn kinds(entries: &[ChatEntry]) -> Vec<&'static str> {
        entries
            .iter()
            .map(|entry| match entry {
                ChatEntry::User { .. } => "user",
                ChatEntry::Assistant { .. } => "assistant",
                ChatEntry::ToolResult { .. } => "tool_result",
                ChatEntry::Notice { .. } => "notice",
            })
            .collect()
    }

    fn notice_text(entry: &ChatEntry) -> &str {
        match entry {
            ChatEntry::Notice { text, .. } => text,
            other => panic!("expected a notice, got {other:?}"),
        }
    }

    /// Every tool call of every assistant entry has a result right after the group.
    fn assert_valid(entries: &[ChatEntry]) {
        for (i, entry) in entries.iter().enumerate() {
            if let ChatEntry::Assistant { tool_calls, .. } = entry {
                for call in tool_calls {
                    let answered = entries[i + 1..].iter().any(|later| {
                        matches!(later, ChatEntry::ToolResult { tool_call_id, .. } if *tool_call_id == call.id)
                    });
                    assert!(answered, "tool call {} has no result", call.id);
                }
            }
        }
    }

    #[tokio::test]
    async fn get_budget_reads_openrouter_and_its_result_reaches_the_model() {
        let h = harness(vec![
            calls_reply(&[("b1", "get_budget", "{}")]),
            text_reply("No OpenRouter keys are set."),
        ])
        .await;
        let entries = h.say("what have we spent?").await;

        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "assistant"]
        );
        let ChatEntry::ToolResult {
            tool_name,
            output,
            is_error,
            ..
        } = &entries[2]
        else {
            panic!("expected a tool result, got {:?}", entries[2]);
        };
        assert_eq!(tool_name, "get_budget");
        // Both sections failed, each naming the variable to set, so the call is an error.
        assert!(is_error);
        assert!(output.contains("OPENROUTER_MANAGEMENT_KEY"), "{output}");
        assert!(output.contains("OPENROUTER_API_KEY"), "{output}");
        let sent = h.request_messages(1);
        assert_eq!(sent.last().unwrap()["role"], "tool");
        assert_eq!(sent.last().unwrap()["content"], output.as_str());
    }

    #[tokio::test]
    async fn a_plain_answer_is_stored_with_model_cost_and_tokens() {
        let h = harness(vec![text_reply("Hello!")]).await;
        let entries = h.say("hi").await;

        assert_eq!(kinds(&entries), ["user", "assistant"]);
        let ChatEntry::Assistant {
            text,
            model,
            cost,
            prompt_tokens,
            completion_tokens,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("Hello!"));
        assert_eq!(model, "vendor/model-answered");
        assert_eq!(cost.map(UsdNanos::nanos), Some(12_500));
        assert_eq!((*prompt_tokens, *completion_tokens), (Some(100), Some(20)));

        let request = &h.fake.seen()[0].body;
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert!(
            messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("Today's date (UTC) is 20")
        );
        assert_eq!(messages[1], json!({ "role": "user", "content": "hi" }));
        let tool_names: Vec<&str> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            tool_names,
            ["list_projects", "create_project", "get_budget"]
        );
    }

    #[tokio::test]
    async fn create_project_call_runs_stores_its_result_and_the_model_answers() {
        let h = harness(vec![
            calls_reply(&[
                ("c1", "create_project", r#"{"name":"E2E check"}"#),
                ("c2", "list_projects", "{}"),
            ]),
            text_reply("Created it."),
        ])
        .await;
        let entries = h.say("make a project").await;

        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "assistant"
            ]
        );
        assert_valid(&entries);
        let projects = h.db.call(|conn| projects::all(conn)).await.unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "E2E check");
        let ChatEntry::ToolResult {
            tool_call_id,
            tool_name,
            output,
            is_error,
            ..
        } = &entries[2]
        else {
            panic!()
        };
        assert_eq!(
            (tool_call_id.as_str(), tool_name.as_str(), *is_error),
            ("c1", "create_project", false)
        );
        assert!(output.contains("E2E check"));
        // Calls run in order, so the listing sees the project the first call created.
        let ChatEntry::ToolResult { output, .. } = &entries[3] else {
            panic!()
        };
        assert!(output.contains("E2E check"));

        // The second request carries the first reply (tool calls and reasoning, passed back
        // unchanged) and both results.
        let second = h.request_messages(1);
        assert_eq!(second[2]["role"], "assistant");
        assert_eq!(second[2]["tool_calls"][0]["id"], "c1");
        assert_eq!(second[2]["reasoning_details"][0]["text"], "thinking");
        assert_eq!(second[3]["role"], "tool");
        assert_eq!(second[3]["tool_call_id"], "c1");
        assert_eq!(second[4]["tool_call_id"], "c2");
    }

    #[tokio::test]
    async fn bad_arguments_and_unknown_tools_become_error_results_and_the_loop_goes_on() {
        let h = harness(vec![
            calls_reply(&[
                ("a", "create_project", "{"),
                ("b", "frobnicate", "{}"),
                ("c", "create_project", r#"{"name":"  "}"#),
            ]),
            text_reply("Sorry, that failed."),
        ])
        .await;
        let entries = h.say("go").await;

        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "tool_result",
                "assistant"
            ]
        );
        for result in &entries[2..5] {
            let ChatEntry::ToolResult { is_error, .. } = result else {
                panic!()
            };
            assert!(is_error);
        }
        assert!(
            h.db.call(|conn| projects::all(conn))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            h.fake.seen().len(),
            2,
            "the model saw the errors and got to answer"
        );
    }

    #[tokio::test]
    async fn the_tenth_model_call_is_the_last_and_a_notice_says_so() {
        let script = (0..11)
            .map(|i| calls_reply(&[(&format!("c{i}"), "list_projects", "{}")]))
            .collect();
        let h = harness(script).await;
        let entries = h.say("loop forever").await;

        assert_eq!(h.fake.seen().len(), MAX_MODEL_CALLS);
        assert_eq!(entries.len(), 1 + 2 * MAX_MODEL_CALLS + 1);
        assert!(notice_text(entries.last().unwrap()).contains("10 model calls"));
        assert_valid(&entries);
    }

    #[tokio::test]
    async fn more_tool_calls_than_the_cap_get_not_run_results() {
        let calls: Vec<(String, &str, &str)> = (0..MAX_TOOL_CALLS_PER_REPLY + 1)
            .map(|i| (format!("c{i}"), "list_projects", "{}"))
            .collect();
        let refs: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, n, a)| (id.as_str(), *n, *a))
            .collect();
        let h = harness(vec![calls_reply(&refs), text_reply("ok")]).await;
        let entries = h.say("many").await;

        let errors: Vec<bool> = entries
            .iter()
            .filter_map(|e| match e {
                ChatEntry::ToolResult { is_error, .. } => Some(*is_error),
                _ => None,
            })
            .collect();
        assert_eq!(errors.len(), MAX_TOOL_CALLS_PER_REPLY + 1);
        assert_eq!(errors.iter().filter(|e| **e).count(), 1);
        assert!(*errors.last().unwrap());
        assert_valid(&entries);
    }

    #[tokio::test]
    async fn stop_during_a_model_call_leaves_not_run_results_and_the_next_message_works() {
        let slot: Arc<OnceLock<Arc<Chat>>> = Arc::new(OnceLock::new());
        let hook_slot = Arc::clone(&slot);
        let h = harness(vec![
            calls_reply(&[
                ("a", "create_project", r#"{"name":"never"}"#),
                ("b", "list_projects", "{}"),
            ])
            .on_request(move || hook_slot.get().unwrap().stop()),
            text_reply("back again"),
        ])
        .await;
        slot.set(Arc::clone(&h.chat)).ok().unwrap();

        let entries = h.say("start something").await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "tool_result", "notice"]
        );
        for result in &entries[2..4] {
            let ChatEntry::ToolResult {
                output, is_error, ..
            } = result
            else {
                panic!()
            };
            assert!(*is_error && output.contains("stopped"), "{output}");
        }
        assert_eq!(notice_text(&entries[4]), "Stopped.");
        assert_eq!(h.fake.seen().len(), 1, "no model call after the stop");
        assert!(
            h.db.call(|conn| projects::all(conn))
                .await
                .unwrap()
                .is_empty()
        );

        let entries = h.say("hello again").await;
        assert_eq!(kinds(&entries)[5..], ["user", "assistant"]);
        assert_valid(&entries);
    }

    #[tokio::test]
    async fn shutdown_stops_the_turn_at_its_next_checkpoint_instead_of_abandoning_a_paid_reply() {
        let gate = Arc::new(Notify::new());
        let arrived = Arc::new(Notify::new());
        let signal = Arc::clone(&arrived);
        let h = harness(vec![
            calls_reply(&[("a", "create_project", r#"{"name":"never"}"#)])
                .on_request(move || signal.notify_one())
                .wait_for(Arc::clone(&gate)),
        ])
        .await;
        h.chat.start_turn("go".into()).await.ok().unwrap();
        arrived.notified().await;
        // The model call is in flight. `shutdown` sets the stop flag in its first poll; only
        // then is the reply released.
        tokio::join!(h.chat.shutdown(), async { gate.notify_one() });

        let entries = h.transcript().await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "notice"]
        );
        assert!(
            h.db.call(|conn| projects::all(conn))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!h.chat.lock().is_busy());
    }

    #[tokio::test]
    async fn a_model_error_writes_a_notice_and_the_transcript_stays_valid() {
        let h = harness(vec![
            Reply::json(
                402,
                json!({ "error": { "code": 402, "message": "Insufficient credits" } }),
            ),
            text_reply("fine now"),
        ])
        .await;
        let entries = h.say("hi").await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let text = notice_text(&entries[1]);
        assert!(
            text.contains("out of credits") && text.contains("Insufficient credits"),
            "{text}"
        );

        let entries = h.say("again").await;
        assert_eq!(kinds(&entries), ["user", "notice", "user", "assistant"]);
        // The failed turn's user message is still part of the conversation the model sees.
        let messages = h.request_messages(1);
        assert_eq!(messages[1]["content"], "hi");
        assert_eq!(messages[2]["content"], "again");
    }

    #[tokio::test]
    async fn an_empty_reply_is_recorded_with_its_cost_and_flagged() {
        let h = harness(vec![reply(
            json!({ "role": "assistant", "content": "" }),
            "length",
        )])
        .await;
        let entries = h.say("hi").await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice", "notice"]);
        let ChatEntry::Assistant {
            text,
            tool_calls,
            cost,
            ..
        } = &entries[1]
        else {
            panic!()
        };
        assert!(text.is_none() && tool_calls.is_empty());
        assert_eq!(cost.map(UsdNanos::nanos), Some(12_500));
        assert!(notice_text(&entries[2]).contains("token limit"));
        assert!(notice_text(&entries[3]).contains("empty reply"));
    }

    #[tokio::test]
    async fn start_repairs_a_dangling_tool_call_before_storing_the_new_message() {
        let h = harness(vec![text_reply("recovered")]).await;
        h.db.call(|conn| {
            chat_store::insert_user(conn, "old")?;
            chat_store::insert_assistant(
                conn,
                &crate::chat_completions::Completion {
                    text: None,
                    tool_calls: vec![ToolCall {
                        id: "x".into(),
                        name: "create_project".into(),
                        arguments: "{}".into(),
                    }],
                    reasoning_details: None,
                    model: "m".into(),
                    cost: None,
                    prompt_tokens: None,
                    completion_tokens: None,
                    finish_reason: FinishReason::ToolCalls,
                },
            )
        })
        .await
        .unwrap();

        let entries = h.say("new").await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "notice",
                "user",
                "assistant"
            ]
        );
        assert_valid(&entries);
        // The request the API got is valid too: the dangling call is followed by its result.
        let messages = h.request_messages(0);
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["tool_call_id"], "x");
        assert_eq!(messages[4]["content"], "new");
    }

    #[tokio::test]
    async fn a_tool_effect_and_its_result_commit_together_or_not_at_all() {
        let h = harness(vec![calls_reply(&[(
            "a",
            "create_project",
            r#"{"name":"Ghost"}"#,
        )])])
        .await;
        // Make storing the tool result fail, as a full disk would.
        h.db.call(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER no_results BEFORE INSERT ON chat_entries
                     WHEN NEW.kind = 'tool_result'
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
        })
        .await
        .unwrap();
        let entries = h.say("make Ghost").await;

        assert!(
            h.db.call(|conn| projects::all(conn))
                .await
                .unwrap()
                .is_empty(),
            "the effect must roll back"
        );
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        assert!(notice_text(&entries[2]).contains("database error"));
    }

    // Routes.

    async fn call(
        app: &Router,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(json) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn app(h: &Harness) -> Router {
        routes().with_state(Arc::clone(&h.chat))
    }

    #[tokio::test]
    async fn blank_and_oversized_messages_are_400_and_store_nothing() {
        let h = harness(vec![]).await;
        let app = app(&h);
        for text in ["", "  \n\t", &"x".repeat(MAX_USER_CHARS + 1)] {
            let (status, body) =
                call(&app, Method::POST, "/chat", Some(json!({ "text": text }))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(body["error"].is_string());
        }
        // The limit counts characters: 20,000 four-byte characters are fine.
        let (status, _) = call(
            &app,
            Method::POST,
            "/chat",
            Some(json!({ "text": "🦀".repeat(MAX_USER_CHARS) })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.chat.wait_for_turn().await;
        // The three rejected messages stored nothing: the accepted one and the notice for the
        // fake endpoint's empty script are all there is.
        assert_eq!(kinds(&h.transcript().await), ["user", "notice"]);
    }

    #[tokio::test]
    async fn without_a_key_send_is_503_and_nothing_is_stored() {
        let fake = FakeEndpoint::start(vec![]).await;
        let db = Db::open_in_memory().unwrap();
        let chat = Arc::new(Chat::new(
            db.clone(),
            Arc::new(ChatCompletions::new(fake.base.clone(), None, "m".into())),
            keyless_openrouter(),
        ));
        let app = routes().with_state(chat);
        let (status, body) = call(&app, Method::POST, "/chat", Some(json!({ "text": "hi" }))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("OPENROUTER_API_KEY")
        );
        assert!(
            db.call(|conn| chat_store::entries(conn, None))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(fake.seen().is_empty());
    }

    #[tokio::test]
    async fn a_second_message_while_a_turn_runs_is_409_and_polling_shows_running() {
        let gate = Arc::new(Notify::new());
        let h = harness(vec![text_reply("done").wait_for(Arc::clone(&gate))]).await;
        let app = app(&h);

        let (status, body) = call(
            &app,
            Method::POST,
            "/chat",
            Some(json!({ "text": "first" })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body["kind"], "user");
        assert_eq!(body["text"], "first");

        let (status, _) = call(
            &app,
            Method::POST,
            "/chat",
            Some(json!({ "text": "second" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (_, state) = call(&app, Method::GET, "/chat", None).await;
        assert_eq!(state["running"], true);
        assert_eq!(state["model"], "vendor/model");
        assert_eq!(
            state["entries"].as_array().unwrap().len(),
            1,
            "the 409 stored nothing"
        );

        gate.notify_one();
        h.chat.wait_for_turn().await;
        let (_, state) = call(&app, Method::GET, "/chat", None).await;
        assert_eq!(state["running"], false);
        let entries = state["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        // The wire shape the UI relies on.
        assert_eq!(entries[1]["kind"], "assistant");
        assert_eq!(entries[1]["cost"], 12_500);
        assert_eq!(entries[1]["tool_calls"], json!([]));
    }

    #[tokio::test]
    async fn after_pages_the_transcript_and_stop_when_idle_is_204() {
        let h = harness(vec![text_reply("one"), text_reply("two")]).await;
        let app = app(&h);
        h.say("a").await;
        h.say("b").await;

        let (_, all) = call(&app, Method::GET, "/chat", None).await;
        let entries = all["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 4);
        let last_of_first_turn = entries[1]["id"].as_i64().unwrap();
        let (_, rest) = call(
            &app,
            Method::GET,
            &format!("/chat?after={last_of_first_turn}"),
            None,
        )
        .await;
        let kinds: Vec<&str> = rest["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["user", "assistant"]);
        let (status, _) = call(&app, Method::GET, "/chat?after=nope", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = call(&app, Method::POST, "/chat/stop", Some(json!({}))).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn posts_need_a_json_content_type() {
        let h = harness(vec![]).await;
        let request = Request::builder()
            .method(Method::POST)
            .uri("/chat")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("text=hi"))
            .unwrap();
        let response = app(&h).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert!(h.transcript().await.is_empty());
    }
}
