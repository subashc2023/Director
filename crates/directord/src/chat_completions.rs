//! Client for OpenAI-compatible chat-completions endpoints, non-streaming. Its first (and so
//! far only) endpoint is OpenRouter's; it reads OpenRouter's extras when they are present:
//! `usage.cost` (with the BYOK provider's charge) and `reasoning_details`. Everything the endpoint sends is untrusted: it is
//! parsed into typed values here, once, and callers never see raw JSON except the opaque
//! reasoning blocks that must be passed back unchanged.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::{Client, Response, Url, header, redirect};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ts_rs::TS;

use crate::keys::Keys;
use crate::money::UsdNanos;
use crate::openrouter::INFERENCE_KEY_VAR;
use crate::providers::{self, Route};

/// Upper bound on the tokens one call may generate.
pub const MAX_COMPLETION_TOKENS: u32 = 8_192;
/// The whole call, from connecting to the last byte of the body.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest response body read, error bodies included.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Longest endpoint error message kept, in characters.
const ERROR_MESSAGE_MAX_CHARS: usize = 300;

/// One function call the model asked for. `arguments` is the raw JSON text the model wrote:
/// untrusted, and not necessarily valid JSON. The tool dispatcher parses it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// A message of the conversation sent to the model.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    System(String),
    User(String),
    Assistant {
        text: Option<String>,
        tool_calls: Vec<ToolCall>,
        /// The endpoint's opaque reasoning blocks from this message, passed back unchanged:
        /// reasoning models need them to continue after a tool call.
        reasoning_details: Option<Vec<Value>>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

impl Message {
    fn to_json(&self) -> Value {
        match self {
            Message::System(text) => json!({ "role": "system", "content": text }),
            Message::User(text) => json!({ "role": "user", "content": text }),
            Message::Assistant {
                text,
                tool_calls,
                reasoning_details,
            } => {
                let mut message = json!({ "role": "assistant", "content": text });
                if !tool_calls.is_empty() {
                    message["tool_calls"] = tool_calls
                        .iter()
                        .map(|call| {
                            // The model may have written something that isn't a JSON object
                            // (the daemon answered that call with an error). Some providers
                            // refuse a history that contains such arguments, which would wedge
                            // the conversation, so they are echoed as `{}`. The stored call is
                            // left as written.
                            let arguments = match serde_json::from_str::<
                                serde_json::Map<String, Value>,
                            >(&call.arguments)
                            {
                                Ok(_) => call.arguments.as_str(),
                                Err(_) => "{}",
                            };
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": { "name": call.name, "arguments": arguments },
                            })
                        })
                        .collect();
                }
                if let Some(details) = reasoning_details {
                    message["reasoning_details"] = Value::Array(details.clone());
                }
                message
            }
            Message::Tool {
                tool_call_id,
                content,
            } => json!({ "role": "tool", "tool_call_id": tool_call_id, "content": content }),
        }
    }
}

/// A function the model may call. `parameters` is a JSON Schema object.
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    ToolCalls,
    /// The reply hit the token limit and may be cut off, tool-call arguments included.
    Length,
    ContentFilter,
    /// Missing or not one of the above.
    Other,
}

/// One model reply, with what it cost.
#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    pub text: Option<String>,
    /// Ids are non-empty and unique within the reply.
    pub tool_calls: Vec<ToolCall>,
    pub reasoning_details: Option<Vec<Value>>,
    /// The model that answered, as the endpoint reports it (a router may pick another).
    pub model: String,
    /// What the call cost in total: OpenRouter's charge plus, on a BYOK call, what the provider
    /// billed the user's own key. `None` when the endpoint didn't say (or said something
    /// unusable).
    pub cost: Option<UsdNanos>,
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    /// Prompt tokens served from the provider's prompt cache.
    pub cached_tokens: Option<u32>,
    /// Prompt tokens written to the cache (models with explicit caching only).
    pub cache_write_tokens: Option<u32>,
    pub finish_reason: FinishReason,
}

/// Why a call produced no usable reply. `Display` is written for the person reading the
/// transcript. Except for `NotConfigured`, the outcome of the call is unknown: it may have been
/// billed.
#[derive(Debug, PartialEq)]
pub enum ChatError {
    /// No API key. Nothing was sent.
    NotConfigured,
    /// 401 or 403: the key is wrong, disabled or not allowed.
    Rejected(String),
    /// 402: out of credits, or a spending limit of the key or account is reached.
    PaymentRequired(String),
    /// Network failure, 408, 429, 5xx, or an error the model's provider reported.
    Unavailable(String),
    /// The call did not finish within `CALL_TIMEOUT`.
    Timeout,
    /// Any other 4xx: the endpoint refused the request (unknown model, no tool support, ...).
    Refused { status: u16, message: String },
    /// A 2xx whose body is oversized, not JSON, or not shaped like a completion.
    BadResponse(String),
}

impl fmt::Display for ChatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChatError::NotConfigured => {
                f.write_str(&providers::missing_key_message(INFERENCE_KEY_VAR))
            }
            ChatError::Rejected(message) => {
                write!(f, "OpenRouter rejected OPENROUTER_API_KEY: {message}")
            }
            ChatError::PaymentRequired(message) => {
                write!(f, "out of credits or over a spending limit: {message}")
            }
            ChatError::Unavailable(message) => write!(f, "the model is unavailable: {message}"),
            ChatError::Timeout => write!(
                f,
                "the model did not answer within {} seconds",
                CALL_TIMEOUT.as_secs()
            ),
            ChatError::Refused { status, message } => {
                write!(f, "the request was refused ({status}): {message}")
            }
            ChatError::BadResponse(message) => write!(f, "unusable model response: {message}"),
        }
    }
}

impl std::error::Error for ChatError {}

/// The `tools` array of a request: what the model is told it may call. Also what the context
/// estimate measures, so the estimate counts what is really sent.
pub fn tools_json(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                },
            })
        })
        .collect()
}

/// A chat-completions endpoint with its credentials. Each call names its model. Cheap to share
/// by reference.
pub struct ChatCompletions {
    http: Client,
    url: String,
    /// The key is read from here on every call, so one saved in Settings applies at once.
    keys: Arc<Keys>,
    default_model: String,
}

impl ChatCompletions {
    /// A client for `{base}/chat/completions` (`base` is e.g. `https://openrouter.ai/api/v1`),
    /// authenticated with the `OPENROUTER_API_KEY` slot of `keys`. Without a key, `complete`
    /// fails with `NotConfigured` before touching the network. Panics if the TLS stack can't
    /// initialize, which is a broken installation, not a runtime condition.
    pub fn new(base: Url, keys: Arc<Keys>, default_model: String) -> Self {
        let http = Client::builder()
            .timeout(CALL_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            // A redirect would carry the request, and the key, to a host nobody configured.
            .redirect(redirect::Policy::none())
            .build()
            .expect("the HTTP client's TLS stack failed to initialize");
        let url = format!("{}/chat/completions", base.as_str().trim_end_matches('/'));
        Self {
            http,
            url,
            keys,
            default_model,
        }
    }

    /// The model a new chat session starts on (`DIRECTOR_MODEL`).
    pub fn default_model(&self) -> &str {
        &self.default_model
    }

    pub fn has_key(&self) -> bool {
        self.keys.get(INFERENCE_KEY_VAR).is_some()
    }

    /// Sends the conversation to `model` and returns its reply. One attempt, no retries: a retry
    /// could be billed twice, and the caller decides what a failure means. No `tools` field is
    /// sent when `tools` is empty, and no `provider` field when `route` is auto.
    pub async fn complete(
        &self,
        model: &str,
        route: &Route,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<Completion, ChatError> {
        let key = self
            .keys
            .get(INFERENCE_KEY_VAR)
            .ok_or(ChatError::NotConfigured)?;
        let mut body = json!({
            "model": model,
            "messages": messages.iter().map(Message::to_json).collect::<Vec<_>>(),
            "max_completion_tokens": MAX_COMPLETION_TOKENS,
        });
        if !tools.is_empty() {
            body["tools"] = tools_json(tools).into();
        }
        if let Some(preferences) = route.openrouter_preferences() {
            body["provider"] = preferences;
        }

        let mut auth =
            header::HeaderValue::from_str(&format!("Bearer {}", key.expose())).map_err(|_| {
                ChatError::Rejected("the key contains characters a header can't hold".into())
            })?;
        auth.set_sensitive(true);
        let response = self
            .http
            .post(&self.url)
            .header(header::AUTHORIZATION, auth)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status();
        let bytes = read_capped(response).await?;
        if status.is_success() {
            parse_completion(&bytes, model)
        } else {
            Err(error_for_status(status.as_u16(), error_message(&bytes)))
        }
    }
}

/// Reads the body, failing once it exceeds `MAX_BODY_BYTES`.
async fn read_capped(mut response: Response) -> Result<Vec<u8>, ChatError> {
    let too_big = || ChatError::BadResponse(format!("body over {MAX_BODY_BYTES} bytes"));
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BODY_BYTES as u64)
    {
        return Err(too_big());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(too_big());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn transport_error(err: reqwest::Error) -> ChatError {
    if err.is_timeout() {
        ChatError::Timeout
    } else {
        // Without the URL: it is configuration, not information.
        ChatError::Unavailable(err.without_url().to_string())
    }
}

/// Maps an HTTP status (or an `error.code` the endpoint put in a 200 body) to the error.
fn error_for_status(status: u16, message: String) -> ChatError {
    match status {
        401 | 403 => ChatError::Rejected(message),
        402 => ChatError::PaymentRequired(message),
        408 | 429 | 500..=599 => ChatError::Unavailable(message),
        400..=499 => ChatError::Refused { status, message },
        _ => ChatError::BadResponse(format!("unexpected status {status}")),
    }
}

#[derive(Deserialize)]
struct WireError {
    code: Option<Value>,
    message: Option<String>,
}

impl WireError {
    fn message(&self) -> String {
        truncate_chars(self.message.as_deref().unwrap_or("no message"))
    }
}

/// The endpoint's message from an error body (`{"error": {"message": ...}}`), else the body
/// itself. Cut to `ERROR_MESSAGE_MAX_CHARS`.
fn error_message(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct Body {
        error: WireError,
    }
    match serde_json::from_slice::<Body>(body) {
        Ok(parsed) => parsed.error.message(),
        Err(_) => truncate_chars(String::from_utf8_lossy(body).trim()),
    }
}

fn truncate_chars(text: &str) -> String {
    match text.char_indices().nth(ERROR_MESSAGE_MAX_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

#[derive(Deserialize)]
struct WireResponse {
    model: Option<String>,
    #[serde(default)]
    choices: Vec<WireChoice>,
    usage: Option<WireUsage>,
    /// Errors can arrive with a 200 status.
    error: Option<WireError>,
}

#[derive(Deserialize)]
struct WireChoice {
    message: Option<WireMessage>,
    finish_reason: Option<String>,
    /// Set (with `finish_reason: "error"`) when the provider failed while generating.
    error: Option<WireError>,
}

#[derive(Deserialize)]
struct WireMessage {
    content: Option<String>,
    tool_calls: Option<Vec<WireToolCall>>,
    reasoning_details: Option<Vec<Value>>,
}

#[derive(Deserialize)]
struct WireToolCall {
    id: String,
    function: WireFunction,
}

#[derive(Deserialize)]
struct WireFunction {
    name: String,
    arguments: String,
}

#[derive(Deserialize)]
struct WireUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    prompt_tokens_details: Option<WirePromptDetails>,
    /// What OpenRouter charged the account's credits.
    cost: Option<f64>,
    is_byok: Option<bool>,
    cost_details: Option<WireCostDetails>,
}

#[derive(Deserialize)]
struct WirePromptDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct WireCostDetails {
    /// What the provider billed: on a BYOK call, charged to the user's own provider key.
    upstream_inference_cost: Option<f64>,
}

impl WireUsage {
    /// What the call cost in total. On a BYOK call `cost` is only OpenRouter's fee and the
    /// provider bills the user's own key `upstream_inference_cost` on top, so a BYOK call without
    /// that figure is unpriced rather than understated. Negative or out-of-range figures are
    /// unusable, so also `None`.
    fn total_cost(&self) -> Option<UsdNanos> {
        let usd = |value: f64| UsdNanos::from_usd(value).ok().filter(|v| v.nanos() >= 0);
        let charged = usd(self.cost?)?;
        if self.is_byok != Some(true) {
            return Some(charged);
        }
        let upstream = usd(self.cost_details.as_ref()?.upstream_inference_cost?)?;
        charged.checked_add(upstream)
    }
}

fn parse_completion(body: &[u8], requested_model: &str) -> Result<Completion, ChatError> {
    let bad = |what: String| ChatError::BadResponse(what);
    let response: WireResponse =
        serde_json::from_slice(body).map_err(|err| bad(format!("not a completion: {err}")))?;
    if let Some(error) = &response.error {
        let status = error.code.as_ref().and_then(Value::as_u64);
        return Err(error_for_status(
            status.and_then(|s| u16::try_from(s).ok()).unwrap_or(502),
            error.message(),
        ));
    }
    let choice = response
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| bad("no choices".to_owned()))?;
    if let Some(error) = &choice.error {
        return Err(ChatError::Unavailable(error.message()));
    }
    let finish_reason = match choice.finish_reason.as_deref() {
        Some("stop") => FinishReason::Stop,
        Some("tool_calls") => FinishReason::ToolCalls,
        Some("length") => FinishReason::Length,
        Some("content_filter") => FinishReason::ContentFilter,
        Some("error") => {
            return Err(ChatError::Unavailable(
                "the provider reported an error".into(),
            ));
        }
        _ => FinishReason::Other,
    };
    let message = choice.message.ok_or_else(|| bad("no message".to_owned()))?;

    let mut tool_calls: Vec<ToolCall> = Vec::new();
    for call in message.tool_calls.unwrap_or_default() {
        if call.id.is_empty() || call.function.name.is_empty() {
            return Err(bad("a tool call has no id or no name".to_owned()));
        }
        if tool_calls.iter().any(|seen| seen.id == call.id) {
            return Err(bad("two tool calls share an id".to_owned()));
        }
        tool_calls.push(ToolCall {
            id: call.id,
            name: call.function.name,
            arguments: call.function.arguments,
        });
    }
    let usage = response.usage;
    let details = usage
        .as_ref()
        .and_then(|u| u.prompt_tokens_details.as_ref());
    Ok(Completion {
        text: message.content.filter(|text| !text.trim().is_empty()),
        tool_calls,
        reasoning_details: message
            .reasoning_details
            .filter(|details| !details.is_empty()),
        model: response.model.unwrap_or_else(|| requested_model.to_owned()),
        cost: usage.as_ref().and_then(WireUsage::total_cost),
        prompt_tokens: usage
            .as_ref()
            .and_then(|u| u.prompt_tokens)
            .and_then(|n| u32::try_from(n).ok()),
        completion_tokens: usage
            .as_ref()
            .and_then(|u| u.completion_tokens)
            .and_then(|n| u32::try_from(n).ok()),
        cached_tokens: details
            .and_then(|d| d.cached_tokens)
            .and_then(|n| u32::try_from(n).ok()),
        cache_write_tokens: details
            .and_then(|d| d.cache_write_tokens)
            .and_then(|n| u32::try_from(n).ok()),
        finish_reason,
    })
}

/// A scripted fake endpoint on `127.0.0.1:0`, shared by the tests of every module that calls
/// the model.
#[cfg(test)]
pub mod fake {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::post;
    use serde_json::Value;
    use tokio::sync::Notify;
    use tokio::task::JoinHandle;

    use super::Url;

    pub struct Reply {
        pub status: u16,
        pub body: Vec<u8>,
        /// Runs when the request arrives, before the reply is sent.
        pub on_request: Option<Box<dyn FnOnce() + Send>>,
        /// The reply waits for `notify_one` on this before it is sent.
        pub gate: Option<Arc<Notify>>,
    }

    impl Reply {
        pub fn json(status: u16, body: Value) -> Self {
            Self::raw(status, body.to_string().into_bytes())
        }

        pub fn raw(status: u16, body: Vec<u8>) -> Self {
            Self {
                status,
                body,
                on_request: None,
                gate: None,
            }
        }

        pub fn on_request(mut self, hook: impl FnOnce() + Send + 'static) -> Self {
            self.on_request = Some(Box::new(hook));
            self
        }

        pub fn wait_for(mut self, gate: Arc<Notify>) -> Self {
            self.gate = Some(gate);
            self
        }
    }

    /// What the fake saw: the bearer header and the parsed JSON body of each request.
    pub struct Seen {
        pub authorization: Option<String>,
        pub body: Value,
    }

    struct Shared {
        script: Mutex<VecDeque<Reply>>,
        seen: Mutex<Vec<Seen>>,
    }

    pub struct FakeEndpoint {
        /// The base URL: the client appends `/chat/completions`.
        pub base: Url,
        shared: Arc<Shared>,
        task: JoinHandle<()>,
    }

    impl FakeEndpoint {
        pub async fn start(script: Vec<Reply>) -> Self {
            let shared = Arc::new(Shared {
                script: Mutex::new(script.into()),
                seen: Mutex::new(Vec::new()),
            });
            let app = Router::new()
                .route("/chat/completions", post(handle))
                .with_state(Arc::clone(&shared));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            Self { base, shared, task }
        }

        /// The requests received so far, oldest first.
        pub fn seen(&self) -> std::sync::MutexGuard<'_, Vec<Seen>> {
            self.shared.seen.lock().unwrap()
        }
    }

    impl Drop for FakeEndpoint {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn handle(
        State(shared): State<Arc<Shared>>,
        headers: HeaderMap,
        body: Bytes,
    ) -> impl IntoResponse {
        shared.seen.lock().unwrap().push(Seen {
            authorization: headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            body: serde_json::from_slice(&body).unwrap_or(Value::Null),
        });
        let reply = shared.script.lock().unwrap().pop_front();
        match reply {
            Some(reply) => {
                if let Some(hook) = reply.on_request {
                    hook();
                }
                if let Some(gate) = reply.gate {
                    gate.notified().await;
                }
                (
                    StatusCode::from_u16(reply.status).unwrap(),
                    [(header::CONTENT_TYPE, "application/json")],
                    reply.body,
                )
            }
            None => (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "application/json")],
                br#"{"error":{"message":"fake endpoint: script exhausted"}}"#.to_vec(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FakeEndpoint, Reply};
    use super::*;
    use crate::providers::RouteSort;

    fn client(fake: &FakeEndpoint) -> ChatCompletions {
        ChatCompletions::new(
            fake.base.clone(),
            Keys::detached(&[(INFERENCE_KEY_VAR, "sk-test")]),
            "vendor/model".into(),
        )
    }

    fn user(text: &str) -> Vec<Message> {
        vec![Message::User(text.into())]
    }

    fn answer(message: Value) -> Reply {
        Reply::json(
            200,
            json!({
                "id": "gen-1",
                "model": "vendor/model-2026",
                "choices": [{ "index": 0, "finish_reason": "stop", "message": message }],
                "usage": { "prompt_tokens": 12, "completion_tokens": 3, "cost": 0.000_042 },
            }),
        )
    }

    #[tokio::test]
    async fn sends_model_messages_tools_limit_and_bearer_key() {
        let fake = FakeEndpoint::start(vec![answer(
            json!({ "role": "assistant", "content": "ok" }),
        )])
        .await;
        let history = vec![
            Message::System("be brief".into()),
            Message::User("hi".into()),
            Message::Assistant {
                text: None,
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "list_projects".into(),
                    arguments: "{}".into(),
                }],
                reasoning_details: Some(vec![json!({ "type": "reasoning.text", "text": "hm" })]),
            },
            Message::Tool {
                tool_call_id: "c1".into(),
                content: "[]".into(),
            },
        ];
        let tools = [ToolSpec {
            name: "list_projects",
            description: "Lists projects.",
            parameters: json!({ "type": "object", "properties": {} }),
        }];
        client(&fake)
            .complete("vendor/model", &Route::Auto, &history, &tools)
            .await
            .unwrap();

        let seen = fake.seen();
        assert_eq!(seen[0].authorization.as_deref(), Some("Bearer sk-test"));
        assert_eq!(
            seen[0].body,
            json!({
                "model": "vendor/model",
                "max_completion_tokens": 8192,
                "messages": [
                    { "role": "system", "content": "be brief" },
                    { "role": "user", "content": "hi" },
                    {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "c1",
                            "type": "function",
                            "function": { "name": "list_projects", "arguments": "{}" },
                        }],
                        "reasoning_details": [{ "type": "reasoning.text", "text": "hm" }],
                    },
                    { "role": "tool", "tool_call_id": "c1", "content": "[]" },
                ],
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "list_projects",
                        "description": "Lists projects.",
                        "parameters": { "type": "object", "properties": {} },
                    },
                }],
            })
        );
    }

    #[tokio::test]
    async fn each_call_names_its_own_model_and_the_client_only_keeps_a_default() {
        let fake = FakeEndpoint::start(vec![
            answer(json!({ "role": "assistant", "content": "a" })),
            answer(json!({ "role": "assistant", "content": "b" })),
        ])
        .await;
        let client = client(&fake);
        client
            .complete("a/one", &Route::Auto, &user("x"), &[])
            .await
            .unwrap();
        client
            .complete("b/two", &Route::Auto, &user("x"), &[])
            .await
            .unwrap();

        let models: Vec<String> = fake
            .seen()
            .iter()
            .map(|seen| seen.body["model"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(models, ["a/one", "b/two"]);
        assert_eq!(client.default_model(), "vendor/model");
    }

    #[test]
    fn tool_call_arguments_that_are_not_a_json_object_are_echoed_as_an_empty_object() {
        let echoed = |arguments: &str| {
            Message::Assistant {
                text: None,
                tool_calls: vec![ToolCall {
                    id: "c".into(),
                    name: "n".into(),
                    arguments: arguments.into(),
                }],
                reasoning_details: None,
            }
            .to_json()["tool_calls"][0]["function"]["arguments"]
                .clone()
        };
        assert_eq!(echoed(r#"{"name":"x"}"#), r#"{"name":"x"}"#);
        for bad in ["{", "", "[1]", "null", "\"s\""] {
            assert_eq!(echoed(bad), "{}", "{bad:?}");
        }
    }

    #[tokio::test]
    async fn parses_text_cost_tokens_and_the_answering_model() {
        let fake = FakeEndpoint::start(vec![answer(
            json!({ "role": "assistant", "content": "Hello" }),
        )])
        .await;
        let got = client(&fake)
            .complete("vendor/model", &Route::Auto, &user("hi"), &[])
            .await
            .unwrap();
        assert_eq!(got.text.as_deref(), Some("Hello"));
        assert!(got.tool_calls.is_empty());
        assert_eq!(got.model, "vendor/model-2026");
        assert_eq!(got.cost, Some(UsdNanos::from_nanos(42_000).unwrap()));
        assert_eq!(
            (got.prompt_tokens, got.completion_tokens),
            (Some(12), Some(3))
        );
        assert_eq!(got.finish_reason, FinishReason::Stop);
        // No tools: the request carries no `tools` key at all.
        assert!(fake.seen()[0].body.get("tools").is_none());
    }

    #[tokio::test]
    async fn parses_tool_calls_and_keeps_reasoning_blocks_opaque() {
        let details = json!([{ "type": "reasoning.encrypted", "data": "abc", "format": "x" }]);
        let fake = FakeEndpoint::start(vec![answer(json!({
            "role": "assistant",
            "content": null,
            "reasoning_details": details,
            "tool_calls": [
                { "id": "a", "type": "function", "function": { "name": "list_projects", "arguments": "{}" } },
                { "id": "b", "type": "function", "function": { "name": "create_project", "arguments": "{\"name\":\"X\"}" } },
            ],
        }))])
        .await;
        let got = client(&fake)
            .complete("vendor/model", &Route::Auto, &user("hi"), &[])
            .await
            .unwrap();
        assert_eq!(got.text, None);
        assert_eq!(got.tool_calls.len(), 2);
        assert_eq!(got.tool_calls[1].name, "create_project");
        assert_eq!(got.tool_calls[1].arguments, r#"{"name":"X"}"#);
        assert_eq!(
            got.reasoning_details,
            Some(details.as_array().unwrap().clone())
        );
    }

    #[tokio::test]
    async fn missing_usage_and_unusable_cost_are_none_not_zero() {
        let fake = FakeEndpoint::start(vec![
            Reply::json(
                200,
                json!({ "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": "a" } }] }),
            ),
            Reply::json(
                200,
                json!({
                    "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": "b" } }],
                    "usage": { "prompt_tokens": 1, "completion_tokens": 1, "cost": -1.0 },
                }),
            ),
        ])
        .await;
        let first = client(&fake)
            .complete("vendor/model", &Route::Auto, &user("x"), &[])
            .await
            .unwrap();
        // No `model` in the reply: the requested one stands in.
        assert_eq!(
            (first.cost, first.prompt_tokens, first.model.as_str()),
            (None, None, "vendor/model")
        );
        let second = client(&fake)
            .complete("vendor/model", &Route::Auto, &user("x"), &[])
            .await
            .unwrap();
        assert_eq!(second.cost, None);
    }

    #[tokio::test]
    async fn parses_cache_tokens_when_reported_and_leaves_them_none_otherwise() {
        let usage = |usage: Value| {
            Reply::json(
                200,
                json!({
                    "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": "a" } }],
                    "usage": usage,
                }),
            )
        };
        let fake = FakeEndpoint::start(vec![
            usage(json!({
                "prompt_tokens": 500,
                "prompt_tokens_details": { "cached_tokens": 400, "cache_write_tokens": 100, "audio_tokens": 0 },
            })),
            // One field missing, the other out of u32 range.
            usage(json!({ "prompt_tokens_details": { "cached_tokens": 7 } })),
            usage(json!({ "prompt_tokens_details": { "cached_tokens": 5_000_000_000_u64 } })),
            // No details object at all.
            usage(json!({ "prompt_tokens": 500 })),
        ])
        .await;
        let mut got = Vec::new();
        for _ in 0..4 {
            let c = client(&fake)
                .complete("vendor/model", &Route::Auto, &user("x"), &[])
                .await
                .unwrap();
            got.push((c.cached_tokens, c.cache_write_tokens));
        }
        assert_eq!(
            got,
            [
                (Some(400), Some(100)),
                (Some(7), None),
                (None, None),
                (None, None)
            ]
        );
    }

    #[tokio::test]
    async fn a_byok_call_costs_the_openrouter_fee_plus_what_the_provider_billed() {
        let usage = |usage: Value| {
            Reply::json(
                200,
                json!({
                    "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": "a" } }],
                    "usage": usage,
                }),
            )
        };
        let fake = FakeEndpoint::start(vec![
            usage(json!({
                "cost": 0.000_01,
                "is_byok": true,
                "cost_details": { "upstream_inference_cost": 0.000_2 },
            })),
            // BYOK without the provider's figure: unpriced, not understated as the fee alone.
            usage(json!({ "cost": 0.000_01, "is_byok": true, "cost_details": null })),
            // Not BYOK: `upstream_inference_cost` is informational and already inside `cost`.
            usage(json!({
                "cost": 0.000_3,
                "is_byok": false,
                "cost_details": { "upstream_inference_cost": 0.000_3 },
            })),
        ])
        .await;
        let client = client(&fake);
        let mut costs = Vec::new();
        for _ in 0..3 {
            costs.push(
                client
                    .complete("vendor/model", &Route::Auto, &user("x"), &[])
                    .await
                    .unwrap()
                    .cost,
            );
        }
        assert_eq!(
            costs,
            [
                Some(UsdNanos::from_nanos(210_000).unwrap()),
                None,
                Some(UsdNanos::from_nanos(300_000).unwrap()),
            ]
        );
    }

    #[tokio::test]
    async fn status_codes_map_to_errors_and_messages_pass_through() {
        let message = |text: &str| json!({ "error": { "code": 0, "message": text } });
        let fake = FakeEndpoint::start(vec![
            Reply::json(401, message("No auth credentials found")),
            Reply::json(402, message("Insufficient credits")),
            Reply::json(429, message("Rate limit exceeded")),
            Reply::json(500, message("boom")),
            Reply::json(404, message("No endpoints found that support tool use")),
            Reply::raw(502, b"<html>bad gateway</html>".to_vec()),
        ])
        .await;
        let client = client(&fake);
        let mut errors = Vec::new();
        for _ in 0..6 {
            errors.push(
                client
                    .complete("vendor/model", &Route::Auto, &user("x"), &[])
                    .await
                    .unwrap_err(),
            );
        }
        assert_eq!(
            errors[0],
            ChatError::Rejected("No auth credentials found".into())
        );
        assert!(errors[0].to_string().contains("OPENROUTER_API_KEY"));
        assert_eq!(
            errors[1],
            ChatError::PaymentRequired("Insufficient credits".into())
        );
        assert_eq!(
            errors[2],
            ChatError::Unavailable("Rate limit exceeded".into())
        );
        assert_eq!(errors[3], ChatError::Unavailable("boom".into()));
        assert_eq!(
            errors[4],
            ChatError::Refused {
                status: 404,
                message: "No endpoints found that support tool use".into()
            }
        );
        assert_eq!(
            errors[5],
            ChatError::Unavailable("<html>bad gateway</html>".into())
        );
    }

    #[tokio::test]
    async fn long_error_messages_are_cut_at_300_characters() {
        let long = "é".repeat(500);
        let fake = FakeEndpoint::start(vec![Reply::json(
            402,
            json!({ "error": { "message": long } }),
        )])
        .await;
        let ChatError::PaymentRequired(message) = client(&fake)
            .complete("vendor/model", &Route::Auto, &user("x"), &[])
            .await
            .unwrap_err()
        else {
            panic!("expected PaymentRequired");
        };
        assert_eq!(message.chars().count(), ERROR_MESSAGE_MAX_CHARS + 1);
        assert!(message.ends_with('…'));
    }

    #[tokio::test]
    async fn errors_inside_a_200_body_are_errors() {
        let fake = FakeEndpoint::start(vec![
            Reply::json(
                200,
                json!({ "error": { "code": 402, "message": "Out of credits" } }),
            ),
            Reply::json(
                200,
                json!({ "choices": [{
                    "finish_reason": "error",
                    "message": { "role": "assistant", "content": "partial" },
                    "error": { "code": 502, "message": "Provider disconnected" },
                }] }),
            ),
        ])
        .await;
        let client = client(&fake);
        assert_eq!(
            client
                .complete("vendor/model", &Route::Auto, &user("x"), &[])
                .await
                .unwrap_err(),
            ChatError::PaymentRequired("Out of credits".into())
        );
        assert_eq!(
            client
                .complete("vendor/model", &Route::Auto, &user("x"), &[])
                .await
                .unwrap_err(),
            ChatError::Unavailable("Provider disconnected".into())
        );
    }

    #[tokio::test]
    async fn malformed_replies_are_bad_responses() {
        let call = |id: &str, name: &str| json!({ "id": id, "type": "function", "function": { "name": name, "arguments": "{}" } });
        let with_calls = |calls: Vec<Value>| {
            Reply::json(
                200,
                json!({ "choices": [{ "finish_reason": "tool_calls", "message": { "role": "assistant", "tool_calls": calls } }] }),
            )
        };
        let fake = FakeEndpoint::start(vec![
            Reply::raw(200, b"not json".to_vec()),
            Reply::json(200, json!({ "choices": [] })),
            with_calls(vec![call("", "list_projects")]),
            with_calls(vec![call("a", "x"), call("a", "y")]),
        ])
        .await;
        let client = client(&fake);
        for _ in 0..4 {
            let err = client
                .complete("vendor/model", &Route::Auto, &user("x"), &[])
                .await
                .unwrap_err();
            assert!(matches!(err, ChatError::BadResponse(_)), "{err:?}");
        }
    }

    #[tokio::test]
    async fn an_oversized_body_is_a_bad_response() {
        let fake = FakeEndpoint::start(vec![Reply::raw(200, vec![b' '; MAX_BODY_BYTES + 1])]).await;
        let err = client(&fake)
            .complete("vendor/model", &Route::Auto, &user("x"), &[])
            .await
            .unwrap_err();
        assert!(matches!(err, ChatError::BadResponse(_)), "{err:?}");
    }

    #[tokio::test]
    async fn no_key_means_not_configured_and_nothing_is_sent() {
        let fake = FakeEndpoint::start(vec![]).await;
        let client = ChatCompletions::new(fake.base.clone(), Keys::detached(&[]), "m".into());
        assert_eq!(
            client
                .complete("vendor/model", &Route::Auto, &user("x"), &[])
                .await
                .unwrap_err(),
            ChatError::NotConfigured
        );
        assert!(fake.seen().is_empty());
        // The message names both ways to fix it.
        let message = ChatError::NotConfigured.to_string();
        assert!(message.contains("Settings → Providers"), "{message}");
        assert!(message.contains("OPENROUTER_API_KEY"), "{message}");
    }

    #[tokio::test]
    async fn a_key_saved_after_startup_is_used_by_the_next_call() {
        let fake = FakeEndpoint::start(vec![
            answer(json!({ "role": "assistant", "content": "a" })),
            answer(json!({ "role": "assistant", "content": "b" })),
        ])
        .await;
        let keys = Keys::detached(&[]);
        let client = ChatCompletions::new(fake.base.clone(), Arc::clone(&keys), "m".into());
        assert!(!client.has_key());
        assert_eq!(
            client
                .complete("vendor/model", &Route::Auto, &user("x"), &[])
                .await
                .unwrap_err(),
            ChatError::NotConfigured
        );

        keys.save(INFERENCE_KEY_VAR, "sk-saved-later")
            .await
            .unwrap();
        assert!(client.has_key());
        client
            .complete("vendor/model", &Route::Auto, &user("x"), &[])
            .await
            .unwrap();
        // Removing it takes effect at once too.
        keys.remove(INFERENCE_KEY_VAR).await.unwrap();
        assert!(!client.has_key());

        let seen = fake.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0].authorization.as_deref(),
            Some("Bearer sk-saved-later")
        );
    }

    #[tokio::test]
    async fn each_route_sets_the_provider_object_and_auto_sets_none() {
        let replies = (0..5)
            .map(|_| answer(json!({ "role": "assistant", "content": "ok" })))
            .collect();
        let fake = FakeEndpoint::start(replies).await;
        let client = client(&fake);
        let routes = [
            Route::Auto,
            Route::Sort {
                by: RouteSort::Price,
            },
            Route::Sort {
                by: RouteSort::Throughput,
            },
            Route::Sort {
                by: RouteSort::Latency,
            },
            Route::Provider {
                tag: "deepinfra/fp8".into(),
            },
        ];
        for route in &routes {
            client
                .complete("vendor/model", route, &user("x"), &[])
                .await
                .unwrap();
        }
        let sent: Vec<Option<Value>> = fake
            .seen()
            .iter()
            .map(|seen| seen.body.get("provider").cloned())
            .collect();
        assert_eq!(
            sent,
            [
                None,
                Some(json!({ "sort": "price" })),
                Some(json!({ "sort": "throughput" })),
                Some(json!({ "sort": "latency" })),
                Some(json!({ "order": ["deepinfra/fp8"], "allow_fallbacks": false })),
            ]
        );
    }

    #[tokio::test]
    async fn a_dead_endpoint_is_unavailable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        drop(listener);
        let client = ChatCompletions::new(
            base,
            Keys::detached(&[(INFERENCE_KEY_VAR, "k")]),
            "m".into(),
        );
        let err = client
            .complete("vendor/model", &Route::Auto, &user("x"), &[])
            .await
            .unwrap_err();
        assert!(matches!(err, ChatError::Unavailable(_)), "{err:?}");
    }
}
