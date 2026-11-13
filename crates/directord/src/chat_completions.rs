//! Client for OpenAI-compatible chat-completions endpoints, non-streaming: OpenRouter and Ollama,
//! each in its `Dialect`. It reads OpenRouter's extras when they are present: `usage.cost` (with
//! the BYOK provider's charge) and `reasoning_details`. Everything an endpoint sends is untrusted:
//! it is parsed into typed values here, once, and callers never see raw JSON except the opaque
//! `Native` content that must be passed back unchanged.
//!
//! `Message`, `Completion` and `ChatError` are also what the Anthropic and OpenAI clients
//! (`anthropic`, `openai`) speak, so a session can change provider in the middle of a
//! conversation.

use std::fmt;
use std::time::Duration;

use reqwest::header::HeaderValue;
use reqwest::{Client, RequestBuilder, Response, Url, header, redirect};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use ts_rs::TS;

use crate::money::UsdNanos;
use crate::providers::{self, Dialect};
use crate::secret::Secret;

/// The tokens one call's reply may use, thinking included, unless its session sets a limit.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 8_192;
/// How long a call at the default limit may take, from connecting to the last byte of the body.
const BASE_CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// How long any call may take, whatever its limit.
const MAX_CALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The whole of a model-list request.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(20);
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

/// How much a model thinks before it answers: a session's thinking level. Every provider names
/// the same levels (OpenRouter's and OpenAI's `reasoning.effort`, Ollama's `reasoning_effort`,
/// Anthropic's `output_config.effort`), but each model takes only some of them
/// (`inference::ProviderModel::efforts`). `None` turns thinking off, where a model allows that.
/// Ordered weakest to strongest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum Effort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub const ALL: [Effort; 7] = [
        Effort::None,
        Effort::Minimal,
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::Xhigh,
        Effort::Max,
    ];

    /// The name every provider uses, and the database stores.
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::None => "none",
            Effort::Minimal => "minimal",
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        }
    }

    pub fn parse(name: &str) -> Option<Effort> {
        Effort::ALL
            .into_iter()
            .find(|effort| effort.as_str() == name)
    }

    /// `names` as levels, strongest first, without repeats. Names this build doesn't know are
    /// left out: a model's newer level is simply not offered.
    pub fn strongest_first<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<Effort> {
        let mut efforts: Vec<Effort> = names.into_iter().filter_map(Effort::parse).collect();
        efforts.sort_unstable_by(|a, b| b.cmp(a));
        efforts.dedup();
        efforts
    }
}

/// What a session asks of each of its model calls besides the conversation. `None`s are defaults:
/// the model's thinking level, and `DEFAULT_MAX_OUTPUT_TOKENS`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CallOptions {
    pub effort: Option<Effort>,
    /// Most tokens the reply may use, thinking included. Not checked against the model's own
    /// limit: a provider refuses a limit its model can't take.
    pub max_output_tokens: Option<u32>,
}

impl CallOptions {
    /// The reply's token limit.
    pub fn output_limit(self) -> u32 {
        self.max_output_tokens.unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS)
    }

    /// How long the call may take: 120 seconds per 8,192 tokens of its limit, at least 120
    /// seconds and at most 30 minutes. Replies aren't streamed, so nothing arrives before the
    /// whole reply, and a larger limit is room for a longer one.
    pub fn timeout(self) -> Duration {
        let base = BASE_CALL_TIMEOUT.as_secs();
        let scaled =
            (base * u64::from(self.output_limit())).div_ceil(u64::from(DEFAULT_MAX_OUTPUT_TOKENS));
        Duration::from_secs(scaled.clamp(base, MAX_CALL_TIMEOUT.as_secs()))
    }
}

/// A reply's provider-specific content: passed back unchanged in later calls to the same kind of
/// endpoint, and ignored by the others.
#[derive(Clone, Debug, PartialEq)]
pub enum Native {
    /// OpenRouter's `reasoning_details`: reasoning models need them to continue after a tool call.
    OpenRouter(Vec<Value>),
    /// Anthropic's whole `content` array, thinking blocks included (see `anthropic`).
    Anthropic(Vec<Value>),
    /// OpenAI's whole `output` array, encrypted reasoning included (see `openai`).
    OpenAi(Vec<Value>),
}

/// A message of the conversation sent to the model.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    System(String),
    User(String),
    Assistant {
        text: Option<String>,
        tool_calls: Vec<ToolCall>,
        native: Option<Native>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

impl Message {
    fn to_json(&self, dialect: Dialect) -> Value {
        match self {
            Message::System(text) => json!({ "role": "system", "content": text }),
            Message::User(text) => json!({ "role": "user", "content": text }),
            Message::Assistant {
                text,
                tool_calls,
                native,
            } => {
                let mut message = json!({ "role": "assistant", "content": text });
                if !tool_calls.is_empty() {
                    message["tool_calls"] = tool_calls
                        .iter()
                        .map(|call| {
                            let arguments = match arguments_object(&call.arguments) {
                                Some(_) => call.arguments.as_str(),
                                None => "{}",
                            };
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": { "name": call.name, "arguments": arguments },
                            })
                        })
                        .collect();
                }
                if let (Dialect::OpenRouter, Some(Native::OpenRouter(details))) = (dialect, native)
                {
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

/// A call's arguments as the JSON object they should be, or `None`. The model may have written
/// something that isn't one (the daemon answered that call with an error). Some providers refuse
/// a history that contains such arguments, which would wedge the conversation, so they are
/// echoed as `{}`. The stored call is left as written.
pub(crate) fn arguments_object(arguments: &str) -> Option<Map<String, Value>> {
    serde_json::from_str(arguments).ok()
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
    /// The reasoning text the reply came with, when the provider returned any: OpenRouter's and
    /// Ollama's `reasoning`, Claude's thinking blocks, OpenAI's reasoning summaries. Shown and
    /// copied, never sent back (the provider's own form of it is in `native`).
    pub thinking: Option<String>,
    /// Ids are non-empty and unique within the reply.
    pub tool_calls: Vec<ToolCall>,
    pub native: Option<Native>,
    /// The model that answered, as the endpoint reports it (a router may pick another).
    pub model: String,
    /// What the call cost in total: OpenRouter's charge plus, on a BYOK call, what the provider
    /// billed the user's own key. `None` when the endpoint didn't say (or said something
    /// unusable). `inference` replaces it for providers that don't report costs.
    pub cost: Option<UsdNanos>,
    /// Every prompt token, cached ones included.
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
#[derive(Clone, Debug, PartialEq)]
pub enum ChatError {
    /// No key in the slot this provider's calls need (named by its variable). Nothing was sent.
    NotConfigured(&'static str),
    /// 401 or 403: the key is wrong, disabled or not allowed. `key` is the slot it came from;
    /// `None` when the endpoint takes no key.
    Rejected {
        key: Option<&'static str>,
        message: String,
    },
    /// 402: out of credits, or a spending limit of the key or account is reached.
    PaymentRequired(String),
    /// Network failure, 408, 429, 5xx, or an error the model's provider reported.
    Unavailable(String),
    /// The call did not finish within this time (`CallOptions::timeout`, or `LIST_TIMEOUT` for a
    /// model list).
    Timeout(Duration),
    /// Any other 4xx: the endpoint refused the request (unknown model, no tool support, ...).
    Refused { status: u16, message: String },
    /// A 2xx whose body is oversized, not JSON, or not shaped like a completion.
    BadResponse(String),
}

impl fmt::Display for ChatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChatError::NotConfigured(slot) => f.write_str(&providers::missing_key_message(slot)),
            ChatError::Rejected {
                key: Some(slot),
                message,
            } => match providers::find_key(slot) {
                Some((provider, _)) => write!(f, "{} rejected {slot}: {message}", provider.label),
                None => write!(f, "{slot} was rejected: {message}"),
            },
            ChatError::Rejected { key: None, message } => {
                write!(f, "the endpoint refused access: {message}")
            }
            ChatError::PaymentRequired(message) => {
                write!(f, "out of credits or over a spending limit: {message}")
            }
            ChatError::Unavailable(message) => write!(f, "the model is unavailable: {message}"),
            ChatError::Timeout(limit) => write!(
                f,
                "the model did not answer within {} seconds",
                limit.as_secs()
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

/// The HTTP client model calls and model lists share; each request's whole timeout is set by
/// `send`. Panics if the TLS stack can't initialize, which is a broken installation, not a
/// runtime condition.
pub fn http_client() -> Client {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        // A redirect would carry the request, and the key, to a host nobody configured.
        .redirect(redirect::Policy::none())
        .build()
        .expect("the HTTP client's TLS stack failed to initialize")
}

/// A key for one request, and the slot it came from (for error messages).
pub struct ApiKey {
    pub slot: &'static str,
    pub secret: Secret,
}

impl ApiKey {
    /// `value` (the key in whatever form the endpoint wants it) as a header value that is never
    /// logged.
    pub(crate) fn header(&self, value: String) -> Result<HeaderValue, ChatError> {
        let mut header = HeaderValue::from_str(&value).map_err(|_| ChatError::Rejected {
            key: Some(self.slot),
            message: "the key contains characters a header can't hold".into(),
        })?;
        header.set_sensitive(true);
        Ok(header)
    }
}

/// Where a request goes, and the key it carries (`None`: the endpoint takes none).
pub struct Endpoint<'a> {
    /// The API root, e.g. `https://api.openai.com/v1`.
    pub base: &'a Url,
    pub key: Option<ApiKey>,
    /// Other slots' values every request carries, each in its header (`providers::KeyDef::header`):
    /// Anthropic's workspace ID.
    pub headers: Vec<(&'static str, ApiKey)>,
}

impl Endpoint<'_> {
    pub(crate) fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base.as_str().trim_end_matches('/'))
    }

    pub(crate) fn slot(&self) -> Option<&'static str> {
        self.key.as_ref().map(|key| key.slot)
    }

    /// `request` with `headers`.
    pub(crate) fn with_slot_headers(
        &self,
        mut request: RequestBuilder,
    ) -> Result<RequestBuilder, ChatError> {
        for (name, value) in &self.headers {
            request = request.header(*name, value.header(value.secret.expose().to_owned())?);
        }
        Ok(request)
    }

    /// `request` with `headers` and the key as a bearer token, if there is one.
    pub(crate) fn bearer(&self, request: RequestBuilder) -> Result<RequestBuilder, ChatError> {
        let request = self.with_slot_headers(request)?;
        Ok(match &self.key {
            Some(key) => request.header(
                header::AUTHORIZATION,
                key.header(format!("Bearer {}", key.secret.expose()))?,
            ),
            None => request,
        })
    }
}

/// Sends `model` the conversation and returns its reply. One attempt, no retries: a retry could
/// be billed twice, and the caller decides what a failure means. No `tools` field is sent when
/// `tools` is empty, and no thinking level without `options.effort` (the model's default
/// applies).
pub async fn complete(
    http: &Client,
    endpoint: &Endpoint<'_>,
    dialect: Dialect,
    model: &str,
    options: CallOptions,
    messages: &[Message],
    tools: &[ToolSpec],
) -> Result<Completion, ChatError> {
    let mut body = json!({
        "model": model,
        "messages": messages.iter().map(|m| m.to_json(dialect)).collect::<Vec<_>>(),
    });
    let max_tokens = match dialect {
        Dialect::OpenRouter => "max_completion_tokens",
        Dialect::Ollama => "max_tokens",
    };
    body[max_tokens] = options.output_limit().into();
    if let Some(effort) = options.effort {
        match dialect {
            Dialect::OpenRouter => body["reasoning"] = json!({ "effort": effort }),
            Dialect::Ollama => body["reasoning_effort"] = json!(effort),
        }
    }
    if !tools.is_empty() {
        body["tools"] = tools_json(tools).into();
    }
    let request = http
        .post(endpoint.url("chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    let (status, bytes) = send(endpoint.bearer(request)?, options.timeout()).await?;
    if (200..300).contains(&status) {
        parse_completion(&bytes, model, dialect, endpoint.slot())
    } else {
        Err(error_for_status(
            status,
            error_message(&bytes),
            endpoint.slot(),
        ))
    }
}

/// The ids `GET {base}/models` lists, in the shape OpenAI and Ollama share:
/// `{"data": [{"id": ...}, ...]}`.
pub async fn list_models(http: &Client, endpoint: &Endpoint<'_>) -> Result<Vec<String>, ChatError> {
    #[derive(Deserialize)]
    struct List {
        data: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        id: String,
    }
    let request = http.get(endpoint.url("models"));
    let (status, bytes) = send(endpoint.bearer(request)?, LIST_TIMEOUT).await?;
    if !(200..300).contains(&status) {
        return Err(error_for_status(
            status,
            error_message(&bytes),
            endpoint.slot(),
        ));
    }
    let list: List = serde_json::from_slice(&bytes)
        .map_err(|err| ChatError::BadResponse(format!("not a model list: {err}")))?;
    Ok(list.data.into_iter().map(|entry| entry.id).collect())
}

/// Sends `request`, which must finish within `timeout`; its status and body, read up to
/// `MAX_BODY_BYTES`.
pub(crate) async fn send(
    request: RequestBuilder,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), ChatError> {
    let failed = |err| transport_error(err, timeout);
    let response = request.timeout(timeout).send().await.map_err(failed)?;
    let status = response.status().as_u16();
    Ok((status, read_capped(response, timeout).await?))
}

/// Reads the body, failing once it exceeds `MAX_BODY_BYTES`.
async fn read_capped(mut response: Response, timeout: Duration) -> Result<Vec<u8>, ChatError> {
    let too_big = || ChatError::BadResponse(format!("body over {MAX_BODY_BYTES} bytes"));
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BODY_BYTES as u64)
    {
        return Err(too_big());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| transport_error(err, timeout))?
    {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(too_big());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// `timeout`: the request's, which is what a timeout means it passed.
fn transport_error(err: reqwest::Error, timeout: Duration) -> ChatError {
    if err.is_timeout() {
        ChatError::Timeout(timeout)
    } else {
        // Without the URL: it is configuration, not information.
        ChatError::Unavailable(err.without_url().to_string())
    }
}

/// Maps an HTTP status (or an `error.code` the endpoint put in a 200 body) to the error. `key` is
/// the slot of the key the request carried.
pub(crate) fn error_for_status(
    status: u16,
    message: String,
    key: Option<&'static str>,
) -> ChatError {
    match status {
        401 | 403 => ChatError::Rejected { key, message },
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

/// The endpoint's message from an error body (`{"error": {"message": ...}}`, which Anthropic's
/// errors also have), else the body itself. Cut to `ERROR_MESSAGE_MAX_CHARS`.
pub(crate) fn error_message(body: &[u8]) -> String {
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

/// A token count as the API types hold it: `None` when missing or beyond `u32`.
pub(crate) fn tokens(count: Option<u64>) -> Option<u32> {
    count.and_then(|n| u32::try_from(n).ok())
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
    /// Plain-text reasoning (OpenRouter, Ollama).
    reasoning: Option<String>,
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

fn parse_completion(
    body: &[u8],
    requested_model: &str,
    dialect: Dialect,
    key: Option<&'static str>,
) -> Result<Completion, ChatError> {
    let bad = |what: String| ChatError::BadResponse(what);
    let response: WireResponse =
        serde_json::from_slice(body).map_err(|err| bad(format!("not a completion: {err}")))?;
    if let Some(error) = &response.error {
        let status = error.code.as_ref().and_then(Value::as_u64);
        return Err(error_for_status(
            status.and_then(|s| u16::try_from(s).ok()).unwrap_or(502),
            error.message(),
            key,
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
        thinking: message.reasoning.filter(|text| !text.trim().is_empty()),
        tool_calls,
        // Only OpenRouter's are read back (see `Message::to_json`).
        native: match dialect {
            Dialect::OpenRouter => message
                .reasoning_details
                .filter(|details| !details.is_empty())
                .map(Native::OpenRouter),
            Dialect::Ollama => None,
        },
        model: response.model.unwrap_or_else(|| requested_model.to_owned()),
        cost: usage.as_ref().and_then(WireUsage::total_cost),
        prompt_tokens: tokens(usage.as_ref().and_then(|u| u.prompt_tokens)),
        completion_tokens: tokens(usage.as_ref().and_then(|u| u.completion_tokens)),
        cached_tokens: tokens(details.and_then(|d| d.cached_tokens)),
        cache_write_tokens: tokens(details.and_then(|d| d.cache_write_tokens)),
        finish_reason,
    })
}

/// A scripted fake endpoint on `127.0.0.1:0`, shared by the tests of every module that calls a
/// model. It answers any method on any path from one script, in order, and records each request.
#[cfg(test)]
pub mod fake {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
    use axum::response::IntoResponse;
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

    /// What the fake saw of one request.
    pub struct Seen {
        pub method: Method,
        /// The path and query, e.g. `/models?limit=1000`.
        pub path: String,
        pub authorization: Option<String>,
        pub headers: HeaderMap,
        /// The parsed JSON body; `Null` when there is none or it isn't JSON.
        pub body: Value,
    }

    struct Shared {
        script: Mutex<VecDeque<Reply>>,
        seen: Mutex<Vec<Seen>>,
    }

    pub struct FakeEndpoint {
        /// The base URL: clients append `/chat/completions`, `/messages`, `/models`.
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
                .fallback(handle)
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
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> impl IntoResponse {
        shared.seen.lock().unwrap().push(Seen {
            method,
            path: uri
                .path_and_query()
                .map_or_else(|| uri.path().to_owned(), |pq| pq.as_str().to_owned()),
            authorization: headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            headers,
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
    use axum::http::Method;

    use super::fake::{FakeEndpoint, Reply};
    use super::*;
    use crate::openrouter::INFERENCE_KEY_VAR;

    /// Calls the fake in OpenRouter's dialect with a key and the default options, unless a test
    /// changes them.
    struct TestClient {
        http: Client,
        base: Url,
        dialect: Dialect,
        key: Option<&'static str>,
        options: CallOptions,
    }

    impl TestClient {
        fn new(fake: &FakeEndpoint) -> Self {
            Self::at(fake.base.clone())
        }

        fn at(base: Url) -> Self {
            Self {
                http: http_client(),
                base,
                dialect: Dialect::OpenRouter,
                key: Some("sk-test"),
                options: CallOptions::default(),
            }
        }

        fn endpoint(&self) -> Endpoint<'_> {
            Endpoint {
                base: &self.base,
                key: self.key.map(|key| ApiKey {
                    slot: INFERENCE_KEY_VAR,
                    secret: Secret::for_test(key),
                }),
                headers: Vec::new(),
            }
        }

        async fn complete(
            &self,
            model: &str,
            messages: &[Message],
            tools: &[ToolSpec],
        ) -> Result<Completion, ChatError> {
            complete(
                &self.http,
                &self.endpoint(),
                self.dialect,
                model,
                self.options,
                messages,
                tools,
            )
            .await
        }

        async fn list_models(&self) -> Result<Vec<String>, ChatError> {
            list_models(&self.http, &self.endpoint()).await
        }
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

    /// An assistant turn that called a tool, with `native` content attached.
    fn called_a_tool(native: Option<Native>) -> Message {
        Message::Assistant {
            text: None,
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "list_projects".into(),
                arguments: "{}".into(),
            }],
            native,
        }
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
            called_a_tool(Some(Native::OpenRouter(vec![
                json!({ "type": "reasoning.text", "text": "hm" }),
            ]))),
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
        TestClient::new(&fake)
            .complete("vendor/model", &history, &tools)
            .await
            .unwrap();

        let seen = fake.seen();
        assert_eq!(
            (&seen[0].method, seen[0].path.as_str()),
            (&Method::POST, "/chat/completions")
        );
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
    async fn each_call_names_its_own_model() {
        let fake = FakeEndpoint::start(vec![
            answer(json!({ "role": "assistant", "content": "a" })),
            answer(json!({ "role": "assistant", "content": "b" })),
        ])
        .await;
        let client = TestClient::new(&fake);
        client.complete("a/one", &user("x"), &[]).await.unwrap();
        client.complete("b/two", &user("x"), &[]).await.unwrap();

        let models: Vec<String> = fake
            .seen()
            .iter()
            .map(|seen| seen.body["model"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(models, ["a/one", "b/two"]);
    }

    #[tokio::test]
    async fn each_dialect_sends_the_thinking_level_in_its_own_field() {
        let reply = || answer(json!({ "role": "assistant", "content": "ok" }));
        let fake = FakeEndpoint::start(vec![reply(), reply()]).await;
        let mut client = TestClient::new(&fake);
        client.options.effort = Some(Effort::Xhigh);
        client.complete("a/b", &user("x"), &[]).await.unwrap();
        client.dialect = Dialect::Ollama;
        client.options.effort = Some(Effort::Low);
        client
            .complete("gpt-oss:20b", &user("x"), &[])
            .await
            .unwrap();

        let seen = fake.seen();
        assert_eq!(seen[0].body["reasoning"], json!({ "effort": "xhigh" }));
        assert_eq!(seen[0].body.get("reasoning_effort"), None);
        assert_eq!(seen[1].body["reasoning_effort"], "low");
        assert_eq!(seen[1].body.get("reasoning"), None);
    }

    #[tokio::test]
    async fn each_dialect_sends_the_sessions_reply_limit_in_its_own_field() {
        let reply = || answer(json!({ "role": "assistant", "content": "ok" }));
        let fake = FakeEndpoint::start(vec![reply(), reply()]).await;
        let mut client = TestClient::new(&fake);
        client.options.max_output_tokens = Some(32_768);
        client.complete("a/b", &user("x"), &[]).await.unwrap();
        client.dialect = Dialect::Ollama;
        client.options.max_output_tokens = Some(1_024);
        client
            .complete("gpt-oss:20b", &user("x"), &[])
            .await
            .unwrap();

        let seen = fake.seen();
        assert_eq!(seen[0].body["max_completion_tokens"], 32_768);
        assert_eq!(seen[1].body["max_tokens"], 1_024);
    }

    #[test]
    fn a_calls_timeout_grows_with_its_limit_between_two_and_thirty_minutes() {
        let timeout = |max_output_tokens| {
            CallOptions {
                effort: None,
                max_output_tokens,
            }
            .timeout()
            .as_secs()
        };
        assert_eq!(timeout(None), 120);
        assert_eq!(timeout(Some(8_192)), 120);
        assert_eq!(timeout(Some(1_024)), 120);
        assert_eq!(timeout(Some(32_768)), 480);
        assert_eq!(timeout(Some(64_000)), 938);
        assert_eq!(timeout(Some(128_000)), 1_800);
        assert_eq!(timeout(Some(u32::MAX)), 1_800);
    }

    #[tokio::test]
    async fn a_call_that_outlasts_its_timeout_says_how_long_it_had() {
        let never = std::sync::Arc::new(tokio::sync::Notify::new());
        let fake = FakeEndpoint::start(vec![Reply::json(200, json!({})).wait_for(never)]).await;
        let request = http_client().get(fake.base.clone());
        let err = send(request, Duration::from_millis(200)).await.unwrap_err();
        assert_eq!(err, ChatError::Timeout(Duration::from_millis(200)));
        assert_eq!(
            ChatError::Timeout(Duration::from_secs(480)).to_string(),
            "the model did not answer within 480 seconds"
        );
    }

    #[test]
    fn levels_come_strongest_first_without_repeats_or_unknown_names() {
        assert_eq!(
            Effort::strongest_first(["low", "max", "ultra", "none", "low", "xhigh"]),
            [Effort::Max, Effort::Xhigh, Effort::Low, Effort::None]
        );
        for effort in Effort::ALL {
            assert_eq!(Effort::parse(effort.as_str()), Some(effort));
            assert_eq!(
                json!(effort),
                effort.as_str(),
                "serde and the database agree"
            );
        }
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
                native: None,
            }
            .to_json(Dialect::OpenRouter)["tool_calls"][0]["function"]["arguments"]
                .clone()
        };
        assert_eq!(echoed(r#"{"name":"x"}"#), r#"{"name":"x"}"#);
        for bad in ["{", "", "[1]", "null", "\"s\""] {
            assert_eq!(echoed(bad), "{}", "{bad:?}");
        }
    }

    #[test]
    fn only_openrouter_gets_reasoning_details_back_and_only_its_own() {
        let openrouter = Some(Native::OpenRouter(vec![
            json!({ "type": "reasoning.text" }),
        ]));
        let anthropic = Some(Native::Anthropic(vec![json!({ "type": "thinking" })]));
        let echoed = |dialect, native| {
            called_a_tool(native)
                .to_json(dialect)
                .get("reasoning_details")
                .cloned()
        };
        assert!(echoed(Dialect::OpenRouter, openrouter.clone()).is_some());
        assert_eq!(echoed(Dialect::Ollama, openrouter), None);
        // Another provider's content means nothing here.
        assert_eq!(echoed(Dialect::OpenRouter, anthropic), None);
    }

    #[tokio::test]
    async fn the_ollama_dialect_sends_its_own_limit_field_no_key_and_keeps_no_native_content() {
        let fake = FakeEndpoint::start(vec![answer(json!({
            "role": "assistant",
            "content": "ok",
            "reasoning_details": [{ "type": "reasoning.text", "text": "hm" }],
        }))])
        .await;
        let mut client = TestClient::new(&fake);
        client.dialect = Dialect::Ollama;
        client.key = None;
        let ollama = client
            .complete("llama3.2:3b", &user("x"), &[])
            .await
            .unwrap();

        assert_eq!(ollama.native, None);
        let seen = fake.seen();
        // `max_tokens`, and no Authorization header at all.
        assert_eq!(seen[0].body["max_tokens"], 8192);
        assert!(seen[0].body.get("max_completion_tokens").is_none());
        assert_eq!(seen[0].authorization, None);
    }

    #[tokio::test]
    async fn parses_text_cost_tokens_and_the_answering_model() {
        let fake = FakeEndpoint::start(vec![answer(
            json!({ "role": "assistant", "content": "Hello" }),
        )])
        .await;
        let got = TestClient::new(&fake)
            .complete("vendor/model", &user("hi"), &[])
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
        assert_eq!(got.thinking, None);
        // No tools: the request carries no `tools` key at all.
        assert!(fake.seen()[0].body.get("tools").is_none());
    }

    #[tokio::test]
    async fn reasoning_text_is_the_thinking_in_every_dialect() {
        let reply = |reasoning: Value| {
            answer(json!({ "role": "assistant", "content": "ok", "reasoning": reasoning }))
        };
        let fake = FakeEndpoint::start(vec![
            reply(json!("Let me count.")),
            reply(json!("  \n")),
            reply(Value::Null),
            reply(json!("Ollama thinks too.")),
        ])
        .await;
        let mut client = TestClient::new(&fake);
        let mut thoughts = Vec::new();
        for dialect in [
            Dialect::OpenRouter,
            Dialect::OpenRouter,
            Dialect::OpenRouter,
            Dialect::Ollama,
        ] {
            client.dialect = dialect;
            thoughts.push(
                client
                    .complete("m", &user("x"), &[])
                    .await
                    .unwrap()
                    .thinking,
            );
        }
        assert_eq!(
            thoughts,
            [
                Some("Let me count.".to_owned()),
                None,
                None,
                Some("Ollama thinks too.".to_owned())
            ]
        );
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
        let got = TestClient::new(&fake)
            .complete("vendor/model", &user("hi"), &[])
            .await
            .unwrap();
        assert_eq!(got.text, None);
        assert_eq!(got.tool_calls.len(), 2);
        assert_eq!(got.tool_calls[1].name, "create_project");
        assert_eq!(got.tool_calls[1].arguments, r#"{"name":"X"}"#);
        assert_eq!(
            got.native,
            Some(Native::OpenRouter(details.as_array().unwrap().clone()))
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
        let client = TestClient::new(&fake);
        let first = client
            .complete("vendor/model", &user("x"), &[])
            .await
            .unwrap();
        // No `model` in the reply: the requested one stands in.
        assert_eq!(
            (first.cost, first.prompt_tokens, first.model.as_str()),
            (None, None, "vendor/model")
        );
        let second = client
            .complete("vendor/model", &user("x"), &[])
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
        let client = TestClient::new(&fake);
        let mut got = Vec::new();
        for _ in 0..4 {
            let c = client
                .complete("vendor/model", &user("x"), &[])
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
        let client = TestClient::new(&fake);
        let mut costs = Vec::new();
        for _ in 0..3 {
            costs.push(
                client
                    .complete("vendor/model", &user("x"), &[])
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
        let client = TestClient::new(&fake);
        let mut errors = Vec::new();
        for _ in 0..6 {
            errors.push(
                client
                    .complete("vendor/model", &user("x"), &[])
                    .await
                    .unwrap_err(),
            );
        }
        assert_eq!(
            errors[0],
            ChatError::Rejected {
                key: Some(INFERENCE_KEY_VAR),
                message: "No auth credentials found".into()
            }
        );
        assert_eq!(
            errors[0].to_string(),
            "OpenRouter rejected OPENROUTER_API_KEY: No auth credentials found"
        );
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
    async fn a_keyless_endpoint_that_refuses_access_says_so_without_naming_a_key() {
        let fake = FakeEndpoint::start(vec![Reply::json(
            403,
            json!({ "error": { "message": "forbidden" } }),
        )])
        .await;
        let mut client = TestClient::new(&fake);
        client.dialect = Dialect::Ollama;
        client.key = None;
        let err = client.complete("m", &user("x"), &[]).await.unwrap_err();
        assert_eq!(
            err,
            ChatError::Rejected {
                key: None,
                message: "forbidden".into()
            }
        );
        assert_eq!(err.to_string(), "the endpoint refused access: forbidden");
    }

    #[tokio::test]
    async fn long_error_messages_are_cut_at_300_characters() {
        let long = "é".repeat(500);
        let fake = FakeEndpoint::start(vec![Reply::json(
            402,
            json!({ "error": { "message": long } }),
        )])
        .await;
        let ChatError::PaymentRequired(message) = TestClient::new(&fake)
            .complete("vendor/model", &user("x"), &[])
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
        let client = TestClient::new(&fake);
        assert_eq!(
            client
                .complete("vendor/model", &user("x"), &[])
                .await
                .unwrap_err(),
            ChatError::PaymentRequired("Out of credits".into())
        );
        assert_eq!(
            client
                .complete("vendor/model", &user("x"), &[])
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
        let client = TestClient::new(&fake);
        for _ in 0..4 {
            let err = client
                .complete("vendor/model", &user("x"), &[])
                .await
                .unwrap_err();
            assert!(matches!(err, ChatError::BadResponse(_)), "{err:?}");
        }
    }

    #[tokio::test]
    async fn an_oversized_body_is_a_bad_response() {
        let fake = FakeEndpoint::start(vec![Reply::raw(200, vec![b' '; MAX_BODY_BYTES + 1])]).await;
        let err = TestClient::new(&fake)
            .complete("vendor/model", &user("x"), &[])
            .await
            .unwrap_err();
        assert!(matches!(err, ChatError::BadResponse(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_dead_endpoint_is_unavailable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        drop(listener);
        let err = TestClient::at(base)
            .complete("vendor/model", &user("x"), &[])
            .await
            .unwrap_err();
        assert!(matches!(err, ChatError::Unavailable(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_model_list_is_its_ids_and_its_errors_map_like_a_call() {
        let fake = FakeEndpoint::start(vec![
            Reply::json(
                200,
                json!({ "object": "list", "data": [
                    { "id": "gpt-5.4-nano", "object": "model", "owned_by": "openai" },
                    { "id": "llama3.2:3b", "object": "model" },
                ] }),
            ),
            Reply::json(401, json!({ "error": { "message": "bad key" } })),
            Reply::json(200, json!({ "models": [] })),
        ])
        .await;
        let client = TestClient::new(&fake);
        assert_eq!(
            client.list_models().await.unwrap(),
            ["gpt-5.4-nano", "llama3.2:3b"]
        );
        assert_eq!(
            client.list_models().await.unwrap_err(),
            ChatError::Rejected {
                key: Some(INFERENCE_KEY_VAR),
                message: "bad key".into()
            }
        );
        let err = client.list_models().await.unwrap_err();
        assert!(matches!(err, ChatError::BadResponse(_)), "{err:?}");

        let seen = fake.seen();
        assert_eq!(
            (&seen[0].method, seen[0].path.as_str()),
            (&Method::GET, "/models")
        );
        assert_eq!(seen[0].authorization.as_deref(), Some("Bearer sk-test"));
    }
}
