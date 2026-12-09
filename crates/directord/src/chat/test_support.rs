//! The chat tests' harness, fakes and helpers, shared by the `mod tests` of the chat modules.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::{Extension, Router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::Instant;
use tower::ServiceExt;

use crate::auth::UserId;
use crate::budget::AgentSpend;
use crate::chat::api::messages::{Decision, SendReply};
use crate::chat::api::routes::routes;
use crate::chat::engine::turns::TurnState;
use crate::chat::owned::Mine;
use crate::chat::{Chat, TURN_LIMITS, TurnLimits, TurnSlots};
use crate::chat_completions::fake::{FakeEndpoint, Reply};
use crate::chat_completions::{CallOptions, FinishReason, ToolCall};
use crate::chat_store::{self, ChatEntry};
use crate::db::Db;
use crate::inference::Inference;
use crate::keys::Keys;
use crate::machines::{self, Machines};
use crate::money::UsdNanos;
use crate::openrouter::{INFERENCE_KEY_VAR, OpenRouter};
use crate::pricing::PriceBook;
use crate::sentinel;
use crate::sessions::tests::{insert_user, owner};
use crate::sessions::{self, Paused, QueuedMessage};
use crate::teams::{self, Team};
use crate::web::{self, Web};

/// The id of the session `harness` creates for its user.
pub(super) const SESSION: i64 = 1;

/// The arguments of a `history_search` call, which answers `tools::NOTHING_COMPACTED` before a
/// compaction: a tool any chat may call, which needs no folder and changes nothing.
pub(super) const SEARCH: &str = r#"{"pattern":"x"}"#;

/// The notice after the user's Stop cut a call whose provider reports costs.
pub(super) const STOPPED_UNPRICED: &str =
    "Stopped while the model was replying; the call's cost wasn't reported.";

pub(super) struct Harness {
    pub(super) chat: Arc<Chat>,
    pub(super) db: Db,
    pub(super) fake: FakeEndpoint,
    /// Owns `SESSION`, whose model is `vendor/model`, the daemon's default.
    pub(super) user: UserId,
    /// `data/` is the daemon's data directory, and `ws/` a folder for chats.
    pub(super) files: tempfile::TempDir,
}

/// Retries don't wait, so a test whose fake runs out of replies (a 500) doesn't sit through
/// them.
pub(super) async fn harness(script: Vec<Reply>) -> Harness {
    harness_limited(script, retrying_after(Duration::ZERO)).await
}

/// `harness`, with turns limited by `limits`.
pub(super) async fn harness_limited(script: Vec<Reply>, limits: TurnLimits) -> Harness {
    harness_with(script, limits, TurnSlots::DEFAULT.server).await
}

/// `harness_limited`, with `max_turns` server-wide turn slots.
pub(super) async fn harness_with(
    script: Vec<Reply>,
    limits: TurnLimits,
    max_turns: usize,
) -> Harness {
    harness_at(script, limits, max_turns, false, false).await
}

/// `harness`, with the sentinel's reviews off (`Chat::with_review_off`).
pub(super) async fn harness_review_off(script: Vec<Reply>) -> Harness {
    harness_at(
        script,
        retrying_after(Duration::ZERO),
        TurnSlots::DEFAULT.server,
        false,
        true,
    )
    .await
}

/// `harness`, with its database in a file, as a server's is: `Db::read` then runs on read
/// connections, which a database in memory doesn't have.
pub(super) async fn harness_on_file(script: Vec<Reply>) -> Harness {
    harness_at(
        script,
        retrying_after(Duration::ZERO),
        TurnSlots::DEFAULT.server,
        true,
        false,
    )
    .await
}

async fn harness_at(
    script: Vec<Reply>,
    limits: TurnLimits,
    max_turns: usize,
    on_file: bool,
    review_off: bool,
) -> Harness {
    let fake = FakeEndpoint::start(script).await;
    let keys = Keys::detached(&[
        (INFERENCE_KEY_VAR, "sk-test"),
        (crate::anthropic::KEY_VAR, "sk-ant-test"),
    ]);
    let files = tempfile::tempdir().unwrap();
    for dir in ["data", "ws"] {
        std::fs::create_dir(files.path().join(dir)).unwrap();
    }
    let db = match on_file {
        true => Db::open(&files.path().join("director.db")).unwrap(),
        false => Db::open_in_memory().unwrap(),
    };
    let data_dir = dunce::canonicalize(files.path().join("data")).unwrap();
    let scratch = files.path().join(director_machine::scratch::ROOT);
    let machines =
        Arc::new(Machines::new(db.clone(), Some(data_dir.into())).with_scratch_in(scratch));
    let chat = Chat::new(
        db.clone(),
        inference_at(&fake, keys, Arc::clone(&machines)),
        machines,
        Arc::new(crate::files::FileStore::scratch()),
        TurnSlots {
            server: max_turns,
            ..TurnSlots::DEFAULT
        },
        crate::storage::Limits::DEFAULT,
    )
    .with_limits(limits)
    .with_web(Web::allowing_loopback(web::FETCH_TIMEOUT));
    let chat = Arc::new(if review_off {
        chat.with_review_off()
    } else {
        chat
    });
    let user = db
        .call(|conn| {
            let user = insert_user(conn, "ann@example.com");
            let session = sessions::create(
                conn,
                owner(conn, user),
                "test",
                "vendor/model",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?;
            assert_eq!(session.id, SESSION);
            Ok(user)
        })
        .await
        .unwrap();
    Harness {
        chat,
        db,
        fake,
        user,
        files,
    }
}

/// `harness`, with its user's chats limited to `chats` bytes: the user is the server's second
/// account, since its owner (`UserId(1)`) is never limited, so its team saves its own OpenRouter
/// key (only the owner's teams use the deployment's).
pub(super) async fn harness_with_storage(script: Vec<Reply>, chats: u64) -> Harness {
    let fake = FakeEndpoint::start(script).await;
    let db = Db::open_in_memory().unwrap();
    let keys = Arc::new(Keys::for_test(
        db.clone(),
        &[(INFERENCE_KEY_VAR, "sk-test")],
    ));
    let files = tempfile::tempdir().unwrap();
    for dir in ["data", "ws"] {
        std::fs::create_dir(files.path().join(dir)).unwrap();
    }
    let machines = Arc::new(Machines::new(db.clone(), None));
    let storage = crate::storage::Limits {
        chats,
        ..crate::storage::Limits::DEFAULT
    };
    let chat = Arc::new(
        Chat::new(
            db.clone(),
            inference_at(&fake, Arc::clone(&keys), Arc::clone(&machines)),
            machines,
            Arc::new(crate::files::FileStore::scratch()),
            TurnSlots::DEFAULT,
            storage,
        )
        .with_limits(retrying_after(Duration::ZERO)),
    );
    let user = db
        .call(|conn| {
            insert_user(conn, "owner@example.com");
            let user = insert_user(conn, "ann@example.com");
            let session = sessions::create(
                conn,
                owner(conn, user),
                "test",
                "vendor/model",
                &Default::default(),
                "openrouter",
                CallOptions::default(),
            )?;
            assert_eq!(session.id, SESSION);
            Ok(user)
        })
        .await
        .unwrap();
    keys.save(team_of(&db, user), INFERENCE_KEY_VAR, "sk-test")
        .await
        .unwrap();
    Harness {
        chat,
        db,
        fake,
        user,
        files,
    }
}

impl Harness {
    /// Fills the user's account with `bytes` more of stored chat, in a chat of its own, which
    /// deleting frees again; returns that chat.
    pub(super) fn fill_storage(&self, bytes: usize) -> i64 {
        let user = self.user;
        self.db
            .call_now(|conn| {
                let team = teams::personal(conn, user)?.unwrap().id;
                let id: i64 = conn.query_row(
                    "INSERT INTO chat_sessions (user_id, team_id, title, model, role, budget_nanos)
                     VALUES (?1, ?2, 'Filler', 'vendor/model', 'foreman', 1) RETURNING id",
                    rusqlite::params![user.0, team],
                    |row| row.get(0),
                )?;
                conn.execute(
                    "INSERT INTO chat_entries (session_id, kind, text) VALUES (?1, 'notice', ?2)",
                    rusqlite::params![id, "x".repeat(bytes)],
                )?;
                Ok(id)
            })
            .unwrap()
    }
}

/// An OpenRouter client with no keys: its account calls fail with `NotConfigured` before
/// touching the network, and its public catalog is at an address nothing listens on.
pub(super) fn keyless_openrouter() -> Arc<OpenRouter> {
    Arc::new(
        OpenRouter::new(
            "http://127.0.0.1:9/api/v1".parse().unwrap(),
            Keys::detached(&[]),
        )
        .unwrap(),
    )
}

/// Every provider at `fake`, with `keys`, and machines' models through `machines`. Prices
/// can't be read (see `keyless_openrouter`), so calls to providers that don't report costs are
/// unpriced.
pub(super) fn inference_at(
    fake: &FakeEndpoint,
    keys: Arc<Keys>,
    machines: Arc<Machines>,
) -> Arc<Inference> {
    Arc::new(Inference::new(
        keys,
        PriceBook::new(keyless_openrouter()),
        "vendor/model".into(),
        machines,
        |_| Some(fake.base.clone()),
    ))
}

impl Harness {
    /// Another session of the same user, on `model`.
    pub(super) async fn new_session(&self, model: &'static str) -> i64 {
        let user = self.user;
        self.db
            .call(move |conn| {
                sessions::create(
                    conn,
                    owner(conn, user),
                    "another",
                    model,
                    &Default::default(),
                    "openrouter",
                    CallOptions::default(),
                )
            })
            .await
            .unwrap()
            .id
    }

    /// Sends one user message to `SESSION`, waits for the turn to end, and returns the whole
    /// transcript.
    pub(super) async fn say(&self, text: &str) -> Vec<ChatEntry> {
        self.say_in(SESSION, text).await
    }

    pub(super) async fn say_in(&self, session: i64, text: &str) -> Vec<ChatEntry> {
        self.chat
            .send(self.user, session, text.into(), None)
            .await
            .expect("turn starts");
        self.chat.wait_for_turn(session).await;
        self.transcript_of(session).await
    }

    /// Waits until `session`'s call in flight has streamed `text`, at most 10 s.
    pub(super) async fn streamed(&self, session: i64, text: &str) {
        let arrived = || match self.chat.lock().sessions.get(&session) {
            Some(TurnState::Running { live, .. }) => live.borrow().text == text,
            _ => false,
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            while !arrived() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{text:?} didn't stream within 10 s"));
    }

    /// Waits for `session`'s turn to end, failing the test after 5 s instead of hanging: a
    /// stopped call that isn't cut waits for a reply these tests hold back.
    pub(super) async fn ended(&self, session: i64) {
        tokio::time::timeout(Duration::from_secs(5), self.chat.wait_for_turn(session))
            .await
            .expect("the turn ends without waiting for its reply");
    }

    /// The user's chat `session`, checked as a route checks it.
    pub(super) async fn mine(&self, session: i64) -> Mine {
        self.chat.owned(self.user, session).await.unwrap()
    }

    pub(super) async fn transcript(&self) -> Vec<ChatEntry> {
        self.transcript_of(SESSION).await
    }

    /// The transcript without its system and context entries, which the tests of the context
    /// read with `full_transcript_of`.
    pub(super) async fn transcript_of(&self, session: i64) -> Vec<ChatEntry> {
        let mut entries = self.full_transcript_of(session).await;
        entries.retain(|e| !matches!(e, ChatEntry::System { .. } | ChatEntry::Context { .. }));
        entries
    }

    pub(super) async fn full_transcript_of(&self, session: i64) -> Vec<ChatEntry> {
        self.db
            .call(move |conn| chat_store::entries(conn, session, chat_store::Page::Newest))
            .await
            .unwrap()
    }

    /// The system prompt of `SESSION`'s branch on screen.
    pub(super) async fn system_prompt(&self) -> Option<String> {
        self.db
            .call(|conn| chat_store::frozen(conn, SESSION))
            .await
            .unwrap()
            .map(|frozen| frozen.system)
    }

    /// The `messages` of request number `n` (0-based) the fake received.
    pub(super) fn request_messages(&self, n: usize) -> Vec<Value> {
        self.fake.seen()[n].body["messages"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// The names in the `tools` of request `n`; `None` when the request has no `tools` field.
    pub(super) fn request_tools(&self, n: usize) -> Option<Vec<String>> {
        self.fake.seen()[n].body.get("tools").map(|tools| {
            tools
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
                .collect()
        })
    }
}

/// Replies that each announce their arrival at the fake endpoint and then wait to be
/// released, so a test decides when every model call returns.
pub(super) struct Gated {
    pub(super) replies: Vec<Reply>,
    pub(super) gates: Vec<Arc<Notify>>,
    pub(super) arrived: Arrivals,
}

/// Notified when each gated reply's request comes.
pub(super) struct Arrivals(pub(super) Vec<Arc<Notify>>);

impl Arrivals {
    /// Waits for reply `i`'s request, at most 10 s, so a request that never comes fails the
    /// test instead of hanging the run.
    pub(super) async fn wait(&self, i: usize) {
        tokio::time::timeout(Duration::from_secs(10), self.0[i].notified())
            .await
            .unwrap_or_else(|_| panic!("reply {i}'s request didn't come within 10 s"));
    }
}

pub(super) fn gated(replies: Vec<Reply>) -> Gated {
    let mut gated = Gated {
        replies: Vec::new(),
        gates: Vec::new(),
        arrived: Arrivals(Vec::new()),
    };
    for reply in replies {
        let gate = Arc::new(Notify::new());
        let arrived = Arc::new(Notify::new());
        let signal = Arc::clone(&arrived);
        gated.replies.push(
            reply
                .on_request(move || signal.notify_one())
                .wait_for(Arc::clone(&gate)),
        );
        gated.gates.push(gate);
        gated.arrived.0.push(arrived);
    }
    gated
}

pub(super) fn text_reply(text: &str) -> Reply {
    reply(json!({ "role": "assistant", "content": text }), "stop")
}

pub(super) fn calls_reply(calls: &[(&str, &str, &str)]) -> Reply {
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

pub(super) fn reply(message: Value, finish: &str) -> Reply {
    Reply::json(
        200,
        json!({
            "model": "vendor/model-answered",
            "choices": [{ "index": 0, "finish_reason": finish, "message": message }],
            "usage": { "prompt_tokens": 100, "completion_tokens": 20, "cost": 0.000_012_5 },
        }),
    )
}

/// The sentinel's reviewer judging a call `verdict` (`allow`, `deny`, `ask_user`) at `risk`.
pub(super) fn review_reply(verdict: &str, risk: &str) -> Reply {
    let judgment = json!({
        "verdict": verdict,
        "risk": risk,
        "summary": "Runs the command in the chat's folder.",
        "reason": format!("The reviewer's reason for {verdict}."),
    });
    Reply::json(
        200,
        json!({
            "model": sentinel::REVIEW_MODEL,
            "choices": [{ "index": 0, "finish_reason": "stop",
                          "message": { "role": "assistant", "content": judgment.to_string() } }],
            "usage": { "prompt_tokens": 900, "completion_tokens": 60, "cost": 0.000_25 },
        }),
    )
}

/// The sentinel's cheap stage rating a call `p` likely to be risky, as OpenRouter's
/// Decisions API answers.
pub(super) fn screen_reply(p: f64) -> Reply {
    Reply::json(
        200,
        json!({
            "answers": { "risky": { "type": "noul", "noul": p } },
            "usage": { "cost": 0.000_02 },
        }),
    )
}

/// The cheap stage rating a call risky enough for the reviewer.
pub(super) fn flagged() -> Reply {
    screen_reply(0.9)
}

/// A plain answer that reports `prompt` and `completion` tokens.
pub(super) fn text_reply_with_tokens(text: &str, prompt: u32, completion: u32) -> Reply {
    Reply::json(
        200,
        json!({
            "model": "vendor/model-answered",
            "choices": [{ "index": 0, "finish_reason": "stop",
                          "message": { "role": "assistant", "content": text } }],
            "usage": { "prompt_tokens": prompt, "completion_tokens": completion,
                       "cost": 0.000_012_5 },
        }),
    )
}

/// A streamed chunk that adds `delta` to the reply.
pub(super) fn delta(delta: Value) -> Value {
    json!({ "model": "vendor/model", "choices": [{ "index": 0, "delta": delta, "finish_reason": null }] })
}

/// A streamed reply that sends `events`, then holds back its end for good.
pub(super) fn streams_then_holds(events: &[Value]) -> Reply {
    use crate::chat_completions::fake::{Part, sse_bytes};
    Reply::stream(vec![
        Part::Bytes(sse_bytes(events)),
        Part::Wait(Arc::new(Notify::new())),
    ])
}

pub(super) fn kinds(entries: &[ChatEntry]) -> Vec<&'static str> {
    entries
        .iter()
        .map(|entry| match entry {
            ChatEntry::User { .. } => "user",
            ChatEntry::Assistant { .. } => "assistant",
            ChatEntry::ToolResult { .. } => "tool_result",
            ChatEntry::Notice { .. } => "notice",
            ChatEntry::System { .. } => "system",
            ChatEntry::Context { .. } => "context",
            ChatEntry::Compaction { .. } => "compaction",
        })
        .collect()
}

pub(super) fn notice_text(entry: &ChatEntry) -> &str {
    match entry {
        ChatEntry::Notice { text, .. } => text,
        other => panic!("expected a notice, got {other:?}"),
    }
}

/// Every tool call of every assistant entry has a result right after the group.
pub(super) fn assert_valid(entries: &[ChatEntry]) {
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

/// `TURN_LIMITS`, retrying after `wait` and then double it each time.
pub(super) fn retrying_after(wait: Duration) -> TurnLimits {
    TurnLimits {
        first_retry_wait: wait,
        ..TURN_LIMITS
    }
}

/// A reply from the model that has called `files_write` and nothing else: what an
/// interrupted turn leaves behind.
pub(super) fn dangling_call() -> crate::chat_completions::Completion {
    crate::chat_completions::Completion {
        text: None,
        thinking: None,
        tool_calls: vec![ToolCall {
            id: "x".into(),
            name: "files_write".into(),
            arguments: "{}".into(),
        }],
        native: None,
        model: "m".into(),
        cost: None,
        prompt_tokens: None,
        completion_tokens: None,
        cached_tokens: None,
        cache_write_tokens: None,
        finish_reason: FinishReason::ToolCalls,
        call_ms: None,
    }
}

pub(super) async fn call(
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

/// The routes as `user` sees them: the layers stand in for the auth middleware.
pub(super) fn app_as(h: &Harness, user: UserId) -> Router {
    routes()
        .layer(Extension(team_of(&h.db, user)))
        .layer(Extension(user))
        .with_state(Arc::clone(&h.chat))
}

/// Installs the manual's types `names` in the user's personal team as its pages agents/<name>
/// (`agent_types::manual_file`), as a team that wants them does.
pub(super) async fn install_types(h: &Harness, names: &'static [&'static str]) {
    let (team, user) = (team_of(&h.db, h.user).id, h.user);
    h.db.call(move |conn| {
        for name in names {
            let path = format!("{}{name}", crate::wiki::TYPES);
            let file = crate::agent_types::manual_file(name);
            let by = crate::wiki::Author::Person(user);
            let limits = crate::storage::Limits::DEFAULT;
            crate::wiki::write(conn, limits, team, &path, Some(file), by, None)?.expect("written");
        }
        Ok(())
    })
    .await
    .unwrap();
}

/// `user`'s personal team, as `http::authenticate` finds it.
pub(super) fn team_of(db: &Db, user: UserId) -> Team {
    db.call_now(|conn| teams::personal(conn, user))
        .unwrap()
        .expect("every account has a team")
}

pub(super) fn app(h: &Harness) -> Router {
    app_as(h, h.user)
}

pub(super) fn messages_uri(session: i64) -> String {
    format!("/sessions/{session}/messages")
}

/// One server-sent event, as `EventStream` reads it.
#[derive(Debug)]
pub(super) struct SentEvent {
    pub(super) kind: String,
    pub(super) id: Option<i64>,
    pub(super) data: Value,
}

/// `SESSION`'s events stream, read one event at a time.
pub(super) struct EventStream {
    pub(super) body: Body,
    pub(super) buffer: String,
}

impl EventStream {
    /// `GET /sessions/{SESSION}/events{query}` with `headers`; panics unless it's a 200 stream.
    pub(super) async fn open(app: &Router, query: &str, headers: &[(&str, &str)]) -> Self {
        Self::open_at(app, &format!("/sessions/{SESSION}/events{query}"), headers).await
    }

    /// `GET {uri}` with `headers`; panics unless it's a 200 stream.
    pub(super) async fn open_at(app: &Router, uri: &str, headers: &[(&str, &str)]) -> Self {
        let mut request = Request::builder().uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/event-stream"
        );
        EventStream {
            body: response.into_body(),
            buffer: String::new(),
        }
    }

    /// The next event, skipping keepalive comments; `None` once the stream has ended. Fails
    /// the test when nothing comes for 10 s.
    pub(super) async fn next(&mut self) -> Option<SentEvent> {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let field = |name: &str| {
                    block
                        .lines()
                        .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
                };
                let Some(kind) = field("event") else { continue };
                return Some(SentEvent {
                    kind: kind.to_owned(),
                    id: field("id").map(|id| id.parse().unwrap()),
                    data: serde_json::from_str(field("data").unwrap()).unwrap(),
                });
            }
            let frame = tokio::time::timeout(Duration::from_secs(10), self.body.frame())
                .await
                .expect("an event, or the end, within 10 s")?
                .unwrap();
            if let Ok(data) = frame.into_data() {
                self.buffer.push_str(std::str::from_utf8(&data).unwrap());
            }
        }
    }

    /// Every event until the stream ends.
    pub(super) async fn rest(mut self) -> Vec<SentEvent> {
        let mut events = Vec::new();
        while let Some(event) = self.next().await {
            events.push(event);
        }
        events
    }
}

pub(super) async fn queue(h: &Harness, text: &str) -> QueuedMessage {
    match h.chat.send(h.user, SESSION, text.into(), None).await {
        Ok(SendReply::Queued { message }) => message,
        other => panic!("expected it queued, got {other:?}"),
    }
}

/// Starts a turn in each of `sessions` and waits until each holds its slots at the model.
pub(super) async fn fill(h: &Harness, arrived: &Arrivals, sessions: &[i64]) {
    for (i, &id) in sessions.iter().enumerate() {
        h.chat
            .send(h.user, id, format!("go {id}"), None)
            .await
            .unwrap();
        arrived.wait(i).await;
    }
}

/// Waits until session `id`'s turn is waiting for a slot.
pub(super) async fn waiting(h: &Harness, id: i64) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !h
            .chat
            .live_receiver(id)
            .is_some_and(|live| live.borrow().waiting)
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the turn waits for a slot");
}

/// The texts of a transcript's user messages and replies, in order ("" for a reply without).
pub(super) fn texts(entries: &[ChatEntry]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            ChatEntry::User { text, .. } => Some(text.clone()),
            ChatEntry::Assistant { text, .. } => Some(text.clone().unwrap_or_default()),
            _ => None,
        })
        .collect()
}

/// Sets tool settings of `session` through the API.
pub(super) async fn patch_tools(h: &Harness, session: i64, body: Value) {
    let (status, _) = call(
        &app(h),
        Method::PATCH,
        &format!("/sessions/{session}"),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

/// The tool results of a transcript as (call id, output, is_error), in order.
pub(super) fn results(entries: &[ChatEntry]) -> Vec<(String, String, bool)> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            ChatEntry::ToolResult {
                tool_call_id,
                output,
                is_error,
                ..
            } => Some((tool_call_id.clone(), output.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

/// Gives `SESSION` the folder `ws/`, and returns its path as stored.
pub(super) async fn give_folder(h: &Harness) -> String {
    let ws = dunce::canonicalize(h.files.path().join("ws")).unwrap();
    let ws = ws.to_str().unwrap().to_owned();
    let folders = json!([ws]).to_string();
    h.db.call(move |conn| {
        conn.execute(
            "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
            rusqlite::params![folders, SESSION],
        )
    })
    .await
    .unwrap();
    ws
}

pub(super) async fn running(h: &Harness) -> Option<String> {
    h.db.call(|conn| {
        conn.query_row("SELECT running_call_id FROM chat_sessions", [], |r| {
            r.get(0)
        })
    })
    .await
    .unwrap()
}

/// The tool results of a transcript as (call id, whether it has a duration), in order.
pub(super) fn timed(entries: &[ChatEntry]) -> Vec<(&str, bool)> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            ChatEntry::ToolResult {
                tool_call_id,
                duration_ms,
                ..
            } => Some((tool_call_id.as_str(), duration_ms.is_some())),
            _ => None,
        })
        .collect()
}

pub(super) async fn awaiting(h: &Harness) -> Option<String> {
    let user = h.user;
    h.db.call(move |conn| sessions::get(conn, user, SESSION))
        .await
        .unwrap()
        .unwrap()
        .awaiting_approval
}

pub(super) async fn decide_call(h: &Harness, call_id: &str, allow: bool) {
    let decision = Decision {
        call_id: call_id.into(),
        allow,
    };
    h.chat
        .decide(h.mine(SESSION).await, decision)
        .await
        .expect("decision accepted");
    h.chat.wait_for_turn(SESSION).await;
}

/// Puts `SESSION` on the user's machine Laptop, which `answers` stands in for, with
/// `report` as what its MCP servers offer (`None`: never reported).
pub(super) async fn on_machine(
    h: &Harness,
    answers: machines::StandIn,
    report: Option<String>,
) -> i64 {
    let user = h.user;
    let laptop =
        h.db.call(move |conn| {
            conn.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash, mcp_json)
                     VALUES (?1, 'Laptop', 'linux', 'h', ?2) RETURNING id",
                rusqlite::params![user.0, report],
                |r| r.get::<_, i64>(0),
            )
        })
        .await
        .unwrap();
    let remote = h.files.path().join("remote");
    for dir in ["ws", "data"] {
        std::fs::create_dir_all(remote.join(dir)).unwrap();
    }
    let shared = director_machine::protocol::Shared::new(
        dunce::canonicalize(remote.join("data")).unwrap(),
        director_machine::folders::Roots::Under(vec![dunce::canonicalize(&remote).unwrap()]),
    )
    .scratch_in(remote.join(director_machine::scratch::ROOT));
    let machines = Arc::clone(&h.chat.env.machines);
    tokio::spawn({
        let machines = Arc::clone(&machines);
        async move {
            machines
                .serve_in_process(laptop, shared, None, Some(answers))
                .await;
        }
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !machines.is_online(laptop) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the laptop comes online");
    let ws = dunce::canonicalize(remote.join("ws")).unwrap();
    let fields = json!({ "machine_id": laptop, "folders": [ws] });
    patch_tools(h, SESSION, fields).await;
    laptop
}

pub(super) fn decision_uri(session: i64) -> String {
    format!("/sessions/{session}/decision")
}

pub(super) fn decision(call_id: &str, allow: bool) -> Option<Value> {
    Some(json!({ "call_id": call_id, "allow": allow }))
}

pub(super) async fn wait_on(h: &Harness, session: i64, call_id: &'static str) {
    h.db.call(move |conn| sessions::set_awaiting(conn, session, call_id, None))
        .await
        .unwrap();
}

pub(super) fn usd(nanos: i64) -> UsdNanos {
    UsdNanos::from_nanos(nanos).unwrap()
}

/// OpenRouter's price list with the harness's model, `vendor/model`, at $1 per million prompt
/// tokens and $5 per million reply tokens.
pub(super) fn vendor_model_prices() -> Reply {
    prices_of(&["vendor/model"])
}

/// OpenRouter's catalog with `models`, each priced as `vendor/model` is.
pub(super) fn prices_of(models: &[&str]) -> Reply {
    let windows: Vec<(&str, u32)> = models.iter().map(|&id| (id, 200_000)).collect();
    prices_with_windows(&windows)
}

/// `prices_of`, each model with its window.
pub(super) fn prices_with_windows(models: &[(&str, u32)]) -> Reply {
    let data: Vec<Value> = models
        .iter()
        .map(|(id, window)| {
            json!({
                "id": id,
                "name": "Vendor Model",
                "context_length": window,
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "pricing": { "prompt": "0.000001", "completion": "0.000005" },
                "supported_parameters": ["tools"],
            })
        })
        .collect();
    Reply::json(200, json!({ "data": data }))
}

/// `harness`, with its price list read from the fake as request 0 (`prices`, then
/// `script`): a chat started through the API is a chat with the Director, whose allowance
/// needs the price of each call (`read_prices_from_the_fake`).
pub(super) async fn priced_harness(prices: Reply, mut script: Vec<Reply>) -> Harness {
    script.insert(0, prices);
    let mut h = harness(script).await;
    read_prices_from_the_fake(&mut h);
    h
}

/// Gives `h` a chat whose price list is read from `h.fake`, as the next reply of its script,
/// so calls to `vendor/model` have a price (`vendor_model_prices`). Read before the first call
/// (for the model's window), then kept.
pub(super) fn read_prices_from_the_fake(h: &mut Harness) {
    read_prices_from_the_fake_limited(h, retrying_after(Duration::ZERO));
}

/// `read_prices_from_the_fake`, with turns limited by `limits`.
pub(super) fn read_prices_from_the_fake_limited(h: &mut Harness, limits: TurnLimits) {
    let keys = Keys::detached(&[(INFERENCE_KEY_VAR, "sk-test")]);
    let price_list = OpenRouter::new(h.fake.base.clone(), Arc::clone(&keys)).unwrap();
    let base = h.fake.base.clone();
    let machines = Arc::clone(&h.chat.env.machines);
    let inference = Inference::new(
        keys,
        PriceBook::new(Arc::new(price_list)),
        "vendor/model".into(),
        Arc::clone(&machines),
        move |_| Some(base.clone()),
    );
    h.chat = Arc::new(
        Chat::new(
            h.db.clone(),
            Arc::new(inference),
            machines,
            Arc::clone(&h.chat.files),
            TurnSlots::DEFAULT,
            crate::storage::Limits::DEFAULT,
        )
        .with_limits(limits),
    );
}

/// Makes `session` a chat with its account's Director, as every chat the user starts is, with a
/// reply limit of 800 tokens, and gives its team's pool `pool` nanodollars from now, nothing
/// spent: a call to `vendor/model` with a prompt of 1,000 to 5,000 tokens can cost between
/// $0.005 and $0.009. A first call with every tool offered has about 5,000.
pub(super) async fn make_foreman(h: &Harness, session: i64, pool: i64) {
    h.db.call(move |conn| {
        conn.execute(
            "UPDATE chat_sessions
                 SET role = 'foreman', budget_nanos = 1, max_output_tokens = 800 WHERE id = ?1",
            [session],
        )?;
        conn.execute(
            "DELETE FROM pool_entries
             WHERE team_id = (SELECT team_id FROM chat_sessions WHERE id = ?1)",
            [session],
        )?;
        conn.execute(
            "INSERT INTO pool_entries (team_id, amount_nanos, kind)
             SELECT team_id, ?2, 'start' FROM chat_sessions WHERE id = ?1",
            rusqlite::params![session, pool],
        )?;
        conn.execute(
            "UPDATE pools SET spent_nanos = 0
             WHERE team_id = (SELECT team_id FROM chat_sessions WHERE id = ?1)",
            [session],
        )
    })
    .await
    .unwrap();
}

/// Sends `h.user`'s hired agents' asks straight to the user, as every ask went before
/// (`director::AsksGoTo::User`).
pub(super) async fn asks_go_to_the_user(h: &Harness) {
    let user = h.user;
    h.db.call(move |conn| {
        conn.execute(
            "INSERT INTO director_settings (user_id, asks_go_to) VALUES (?1, 'user')
                 ON CONFLICT (user_id) DO UPDATE SET asks_go_to = 'user'",
            [user.0],
        )
    })
    .await
    .unwrap();
}

/// Sets the tool settings of `h.user`'s Director (`director`), as stored: `hidden` and
/// `policies` are JSON.
pub(super) async fn set_director_tools(h: &Harness, hidden: &'static str, policies: &'static str) {
    let user = h.user;
    h.db.call(move |conn| {
        conn.execute(
            "INSERT INTO director_settings (user_id, hidden_toolsets, tool_policies)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (user_id) DO UPDATE
                 SET hidden_toolsets = excluded.hidden_toolsets,
                     tool_policies = excluded.tool_policies",
            rusqlite::params![user.0, hidden, policies],
        )
    })
    .await
    .unwrap();
}

pub(super) async fn agent_spend(h: &Harness, session: i64) -> Option<AgentSpend> {
    h.chat.context(h.mine(session).await).await.unwrap().agent
}

/// Hires an agent of `role` below `parent`, with a reply limit of 800 tokens, as `make_foreman`
/// makes a foreman; `budget` is stored, as the table's CHECK wants, and read by nothing.
pub(super) async fn hire(h: &Harness, parent: i64, role: &'static str, budget: i64) -> i64 {
    let user = h.user;
    h.db.call(move |conn| {
        let session = sessions::create(
            conn,
            owner(conn, user),
            "hired",
            "vendor/model",
            &Default::default(),
            "openrouter",
            CallOptions::default(),
        )?;
        conn.execute(
            "UPDATE chat_sessions SET role = ?2, budget_nanos = ?3, parent_id = ?4,
                                          max_output_tokens = 800
                 WHERE id = ?1",
            rusqlite::params![session.id, role, budget, parent],
        )?;
        Ok(session.id)
    })
    .await
    .unwrap()
}

/// A second team in the user's personal org, which the user may use.
pub(super) async fn second_team(h: &Harness) -> i64 {
    let user = h.user;
    h.db.call(move |conn| {
        let personal = teams::personal(conn, user)?.expect("a personal team");
        let team: i64 = conn.query_row(
            "INSERT INTO teams (org_id, name)
                 SELECT org_id, 'Second' FROM teams WHERE id = ?1 RETURNING id",
            [personal.id],
            |row| row.get(0),
        )?;
        conn.execute(
            "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2)",
            [team, user.0],
        )?;
        Ok(team)
    })
    .await
    .unwrap()
}

/// A family's org, with a team that the user and a cousin are in, the user's chats moved to it:
/// the team and the cousin (`plans/chat-sharing.md`).
pub(super) async fn family(h: &Harness) -> (i64, UserId) {
    let user = h.user;
    h.db.call(move |conn| {
        let cousin = insert_user(conn, "cousin@example.com");
        let org: i64 = conn.query_row(
            "INSERT INTO orgs (name) VALUES ('Family') RETURNING id",
            [],
            |row| row.get(0),
        )?;
        let team: i64 = conn.query_row(
            "INSERT INTO teams (org_id, name) VALUES (?1, 'Everyone') RETURNING id",
            [org],
            |row| row.get(0),
        )?;
        conn.execute(
            "INSERT INTO org_members (org_id, user_id, role)
             VALUES (?1, ?2, 'owner'), (?1, ?3, 'member')",
            [org, user.0, cousin.0],
        )?;
        conn.execute(
            "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2), (?1, ?3)",
            [team, user.0, cousin.0],
        )?;
        conn.execute(
            "UPDATE chat_sessions SET team_id = ?1 WHERE user_id = ?2",
            [team, user.0],
        )?;
        Ok((team, cousin))
    })
    .await
    .unwrap()
}

/// Waits until `session`'s transcript is `kinds` long and of those kinds, at most 10 s.
pub(super) async fn until(h: &Harness, session: i64, expected: &[&str]) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let got = h.transcript_of(session).await;
        if kinds(&got) == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{session}: {:?}, not {expected:?}",
            kinds(&got)
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Queues a brief from `parent` for `agent`, as `agents_delegate` does, and wakes it.
pub(super) async fn brief_by_hand(h: &Harness, agent: i64, parent: i64) {
    h.db.call(move |conn| chat_store::queue_from(conn, agent, parent, "Go."))
        .await
        .unwrap();
    h.chat.wake(agent).await.unwrap();
}

pub(super) async fn paused_of(h: &Harness, session: i64) -> Option<Paused> {
    h.db.call(move |conn| sessions::paused(conn, session))
        .await
        .unwrap()
}

pub(super) async fn unattended_of(h: &Harness, session: i64) -> i64 {
    h.db.call(move |conn| {
        conn.query_row(
            "SELECT unattended_turns FROM chat_sessions WHERE id = ?1",
            [session],
            |row| row.get(0),
        )
    })
    .await
    .unwrap()
}

/// The text and author of the user message at `index` in `session`'s transcript.
pub(super) async fn message_at(h: &Harness, session: i64, index: usize) -> (String, Option<i64>) {
    match &h.transcript_of(session).await[index] {
        ChatEntry::User { text, from, .. } => (text.clone(), *from),
        other => panic!("expected a user message, got {other:?}"),
    }
}

/// What is queued for `session`, as (text, author).
pub(super) async fn queued_of(h: &Harness, session: i64) -> Vec<(String, Option<i64>)> {
    h.db.call(move |conn| chat_store::queued(conn, session))
        .await
        .unwrap()
        .into_iter()
        .map(|queued| (queued.text, queued.from))
        .collect()
}
