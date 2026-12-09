//! Client for OpenAI-compatible chat-completions endpoints: OpenRouter and Ollama, each in its
//! `Dialect`. It reads OpenRouter's extras when they are present: `usage.cost` (with the BYOK
//! provider's charge) and `reasoning_details`. Everything an endpoint sends is untrusted: it is
//! parsed into typed values here, once, and callers never see raw JSON except the opaque `Native`
//! content that must be passed back unchanged.
//!
//! Streaming. Every call asks for a stream, and the reply's thinking and text go to the caller's
//! `Call::on_delta` as they arrive. The chunks are put back together into the response a call
//! without streaming would have had, and that is parsed as one (`Assembly`): validation, replay
//! and costs have one path, whichever way the reply came. An endpoint that answers in one piece
//! anyway is parsed the same way.
//!
//! `Message`, `Call`, `Completion` and `ChatError` are also what the Anthropic and OpenAI clients
//! (`anthropic`, `openai`) speak, so a session can change provider in the middle of a
//! conversation.

use std::fmt;
use std::time::Duration;

use axum::body::Bytes;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Client, RequestBuilder, Response, Url, header, redirect};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use ts_rs::TS;

use crate::anthropic;
use crate::capped::{self, Over};
use crate::files::{self, Attached, Part};
use crate::money::UsdNanos;
use crate::providers::{self, Dialect};
use crate::secret::Secret;
use crate::sse;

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
/// Most bytes of a streamed reply read. A stream spends a hundred or more bytes of framing per
/// token, so a 128,000-token reply is about 25 MB; the cap only stops a runaway stream.
const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;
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
    /// The session the call belongs to. Providers that route by a conversation key get one made
    /// from it (`conversation_key`), so each call of a conversation lands where the previous
    /// call's prompt is cached.
    pub conversation: Option<i64>,
    /// OpenRouter only: the model reads PDFs itself (`file` in its catalog entry), so a call that
    /// carries one asks for OpenRouter's `native` engine; otherwise for its free text extraction.
    pub native_pdfs: bool,
}

impl CallOptions {
    /// The reply's token limit.
    pub fn output_limit(self) -> u32 {
        self.max_output_tokens.unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS)
    }

    /// How long the call may take, from connecting to the stream's last byte: 120 seconds per
    /// 8,192 tokens of its limit, at least 120 seconds and at most 30 minutes. There is no limit
    /// on the silence between chunks: a reasoning model can think for minutes before it sends
    /// anything.
    pub fn timeout(self) -> Duration {
        let base = BASE_CALL_TIMEOUT.as_secs();
        let scaled =
            (base * u64::from(self.output_limit())).div_ceil(u64::from(DEFAULT_MAX_OUTPUT_TOKENS));
        Duration::from_secs(scaled.clamp(base, MAX_CALL_TIMEOUT.as_secs()))
    }
}

/// The key a provider that routes by conversation gets for session `id`: OpenRouter's
/// `session_id` and OpenAI's `prompt_cache_key`.
pub(crate) fn conversation_key(id: i64) -> String {
    format!("director-session-{id}")
}

/// A piece of a reply as it streams in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Delta<'a> {
    /// More of its thinking (as `Completion::thinking` will have it).
    Thinking(&'a str),
    /// More of its answer text.
    Text(&'a str),
    /// What the prompt came to, as the provider said before its reply (Anthropic's
    /// `message_start`): every prompt token, those read from the cache and those written to it.
    /// A reply cut by Stop is priced from it (`Inference::complete`).
    Prompt {
        tokens: u32,
        cached: u32,
        written: u32,
    },
}

/// Where a call's deltas go. Called from the task making the call, between reads of the stream,
/// so it must be quick.
pub type OnDelta<'a> = &'a (dyn Fn(Delta<'_>) + Send + Sync);

/// For tests that only want the whole reply.
#[cfg(test)]
pub fn ignore_delta(_: Delta<'_>) {}

/// One model call: the model, what the session asks of it, the conversation, and where the reply
/// goes as it streams in. The `Completion` it returns is the whole reply either way.
pub struct Call<'a> {
    pub model: &'a str,
    pub options: CallOptions,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    pub on_delta: OnDelta<'a>,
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

impl Native {
    /// The content of a reply from before a change to what comes before it (a compaction
    /// replaced the conversation, or a system entry the system prompt and tools), as it may go
    /// back: Claude's thinking blocks are bound to all of that, so they go. OpenAI's reasoning
    /// isn't bound that way (the paid check sent it back after a compaction), and OpenRouter's is
    /// left as it was.
    pub fn after_prefix_change(self) -> Native {
        match self {
            Native::Anthropic(content) => Native::Anthropic(anthropic::without_thinking(content)),
            other => other,
        }
    }
}

/// A message of the conversation sent to the model.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    /// A system prompt, or one part of it: consecutive ones are its parts, most stable first,
    /// each ending with what joins it to the next (`context::SystemParts`). They're sent joined as
    /// they are, or where a provider caches by breakpoint, as blocks cached at each part's end.
    System(String),
    User(UserMessage),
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

/// A user message as the model is sent it: its files, in the order attached, then its text.
#[derive(Clone, Debug, PartialEq)]
pub struct UserMessage {
    pub text: String,
    pub files: Vec<Attached>,
}

impl From<String> for UserMessage {
    fn from(text: String) -> UserMessage {
        UserMessage {
            text,
            files: Vec::new(),
        }
    }
}

impl From<&str> for UserMessage {
    fn from(text: &str) -> UserMessage {
        text.to_owned().into()
    }
}

impl Message {
    fn to_json(&self, dialect: Dialect) -> Value {
        match self {
            Message::System(text) => json!({ "role": "system", "content": text }),
            // As it always was without files, so a chat's cached prefix stays the same.
            Message::User(user) if user.files.is_empty() => {
                json!({ "role": "user", "content": user.text })
            }
            Message::User(user) => {
                let content: Vec<Value> = files::parts(user)
                    .into_iter()
                    .map(|part| match part {
                        Part::Text(text) => json!({ "type": "text", "text": text }),
                        Part::Image { media_type, data } => json!({
                            "type": "image_url",
                            "image_url": { "url": files::data_url(media_type, &data) },
                        }),
                        Part::Pdf { name, data } => json!({
                            "type": "file",
                            "file": {
                                "filename": name,
                                "file_data": files::data_url("application/pdf", &data),
                            },
                        }),
                    })
                    .collect();
                json!({ "role": "user", "content": content })
            }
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

/// A function the model may call. `parameters` is a JSON Schema object. Owned and serializable,
/// so a spec can be stored and sent again word for word.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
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
    /// How long the call took in milliseconds, from its first attempt to the reply, its retries
    /// and their waits included. Set by `Turn::call_model`, not by a provider; `None` for a reply
    /// no turn's call made (a harness's, a cut or empty one). Stored as `chat_entries.call_ms`.
    pub call_ms: Option<u32>,
}

/// Why a call produced no usable reply. `Display` is written for the person reading the
/// transcript. Except for `NotConfigured`, the outcome of the call is unknown: it may have been
/// billed.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatError {
    /// The team can't make this provider's calls: no key in the slot they need, or the provider
    /// is off or not the team's to use. Nothing was sent.
    NotConfigured(providers::NotReady),
    /// 401 or 403: the key is wrong, disabled or not allowed. `key` is the slot it came from;
    /// `None` when the endpoint takes no key.
    Rejected {
        key: Option<&'static str>,
        message: String,
    },
    /// 402: out of credits, or a spending limit of the key or account is reached.
    PaymentRequired(String),
    /// Network failure (a connection not made within `CONNECT_TIMEOUT` included), 408, 5xx, or an
    /// error the model's provider reported.
    Unavailable(String),
    /// 429: the provider is limiting the key's rate. `retry_after`: how long it asked callers to
    /// wait (its `Retry-After` header), when it said.
    RateLimited {
        message: String,
        retry_after: Option<Duration>,
    },
    /// The call did not finish within this time (`CallOptions::timeout`, or `LIST_TIMEOUT` for a
    /// model list).
    Timeout(Duration),
    /// Any other 4xx: the endpoint refused the request (unknown model, no tool support, ...).
    Refused { status: u16, message: String },
    /// A 2xx whose body is oversized, not JSON, or not shaped like a completion.
    BadResponse(String),
    /// A file the call carries couldn't be read from this server's store (`files::read_in`):
    /// which, and why. Nothing was sent.
    MissingFile(String),
}

impl fmt::Display for ChatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChatError::NotConfigured(why) => write!(f, "{why}"),
            ChatError::Rejected {
                key: Some(slot),
                message,
            } => match providers::find_key(slot) {
                Some((owner, _)) => write!(f, "{owner} rejected {slot}: {message}"),
                None => write!(f, "{slot} was rejected: {message}"),
            },
            ChatError::Rejected { key: None, message } => {
                write!(f, "the endpoint refused access: {message}")
            }
            ChatError::PaymentRequired(message) => {
                write!(f, "out of credits or over a spending limit: {message}")
            }
            ChatError::Unavailable(message) => write!(f, "the model is unavailable: {message}"),
            ChatError::RateLimited { message, .. } => {
                write!(f, "the provider is limiting this key's rate: {message}")
            }
            ChatError::Timeout(limit) => write!(
                f,
                "the model did not answer within {} seconds",
                limit.as_secs()
            ),
            ChatError::Refused { status, message } => {
                write!(f, "the request was refused ({status}): {message}")
            }
            ChatError::BadResponse(message) => write!(f, "unusable model response: {message}"),
            ChatError::MissingFile(message) => {
                write!(f, "an attached file can't be read: {message}")
            }
        }
    }
}

impl std::error::Error for ChatError {}

impl ChatError {
    /// This error with `f` applied to the text in it that came from the endpoint.
    fn map_message(self, f: impl Fn(String) -> String) -> ChatError {
        match self {
            ChatError::Rejected { key, message } => ChatError::Rejected {
                key,
                message: f(message),
            },
            ChatError::PaymentRequired(message) => ChatError::PaymentRequired(f(message)),
            ChatError::Unavailable(message) => ChatError::Unavailable(f(message)),
            ChatError::RateLimited {
                message,
                retry_after,
            } => ChatError::RateLimited {
                message: f(message),
                retry_after,
            },
            ChatError::Refused { status, message } => ChatError::Refused {
                status,
                message: f(message),
            },
            ChatError::BadResponse(message) => ChatError::BadResponse(f(message)),
            other @ (ChatError::NotConfigured(_)
            | ChatError::Timeout(_)
            | ChatError::MissingFile(_)) => other,
        }
    }
}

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

    /// `err` with every secret this endpoint sends (its key and its header slots' values)
    /// replaced by `[redacted]`. A provider may echo what it was sent in its error text, and that
    /// text reaches the transcript, the log, and people who use a team's key without being shown
    /// it. Whoever holds an endpoint passes its errors through this.
    pub(crate) fn redact(&self, err: ChatError) -> ChatError {
        err.map_message(|message| self.redact_text(message))
    }

    /// `text` with this endpoint's secrets replaced by `[redacted]`, as `redact`.
    pub(crate) fn redact_text(&self, text: String) -> String {
        self.key
            .iter()
            .chain(self.headers.iter().map(|(_, key)| key))
            .fold(text, |text, key| redact_secret(text, key.secret.expose()))
    }
}

const REDACTED: &str = "[redacted]";

/// The shortest start of a secret, cut off by `truncate_chars`, that `redact_secret` still
/// blanks. Shorter, it is at most the public prefix every key of a provider starts with (`sk-`).
const MIN_CUT_SECRET: usize = 4;

/// `text` with each whole `secret` replaced by `[redacted]`, and its start too where
/// `truncate_chars` cut the text inside it (the text then ends with the secret's start and "…").
fn redact_secret(text: String, secret: &str) -> String {
    if secret.is_empty() {
        return text;
    }
    let text = text.replace(secret, REDACTED);
    let Some(kept) = text.strip_suffix('…') else {
        return text;
    };
    let cut = (MIN_CUT_SECRET..secret.len())
        .rev()
        .filter(|&end| secret.is_char_boundary(end))
        .find(|&end| kept.ends_with(&secret[..end]));
    match cut {
        Some(end) => format!("{}{REDACTED}…", &kept[..kept.len() - end]),
        None => text,
    }
}

/// Sends the call's model the conversation and returns its reply, streaming it to
/// `call.on_delta` as it arrives. One attempt, no retries: a retry could be billed twice, and the
/// caller decides what a failure means.
pub async fn complete(
    http: &Client,
    endpoint: &Endpoint<'_>,
    dialect: Dialect,
    call: &Call<'_>,
) -> Result<Completion, ChatError> {
    let request = http
        .post(endpoint.url("chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(request_body(dialect, call).to_string());
    let response = Direct::send(endpoint.bearer(request)?, call.options.timeout()).await?;
    read_completion(response, dialect, call, endpoint.slot()).await
}

/// Reads the response to `call`'s request: an event stream goes to `call.on_delta` as it arrives
/// and is put back together, a reply in one piece is parsed as it is, and anything else is the
/// endpoint's error. `key`: the slot of the key the request carried.
pub(crate) async fn read_completion(
    incoming: impl Incoming,
    dialect: Dialect,
    call: &Call<'_>,
    key: Option<&'static str>,
) -> Result<Completion, ChatError> {
    let mut assembly = Assembly::default();
    let (status, answer) =
        read_answer(incoming, |event| assembly.add(&event.data, call.on_delta)).await?;
    finish_answer(
        status,
        answer,
        key,
        || assembly.finish(call.model, dialect, key),
        |body| parse_completion(body, call.model, dialect, key),
    )
}

/// The request body. No `tools` field is sent when the call offers none.
///
/// Thinking: a session's level goes in the dialect's field. Without one, OpenRouter is asked to
/// think anyway (`reasoning.enabled`), at the model's own default level: many of its models,
/// Claude among them, don't think unless asked, and a model that can't think ignores the field.
/// Ollama's thinking models think by default.
///
/// Caching: OpenRouter gets the conversation's `session_id`, which keeps the calls of a
/// conversation on one upstream provider and so on its cache, and for Claude a top-level
/// `cache_control`, which caches the conversation up to its last block as on Anthropic's own API,
/// and the system prompt's parts as text parts cached at their ends, as `anthropic` sends them.
/// The other models OpenRouter serves cache on their own, and get the parts joined.
pub(crate) fn request_body(dialect: Dialect, call: &Call<'_>) -> Value {
    let options = call.options;
    let claude = matches!(dialect, Dialect::OpenRouter) && call.model.starts_with("anthropic/");
    let mut messages = Vec::new();
    let mut system: Vec<&str> = Vec::new();
    for message in call.messages {
        match message {
            Message::System(text) => system.push(text),
            other => {
                messages.extend(system_message(&std::mem::take(&mut system), claude));
                messages.push(other.to_json(dialect));
            }
        }
    }
    messages.extend(system_message(&system, claude));
    let mut body = json!({
        "model": call.model,
        "messages": messages,
        "stream": true,
    });
    match dialect {
        Dialect::OpenRouter => {
            body["max_completion_tokens"] = options.output_limit().into();
            body["reasoning"] = match options.effort {
                Some(effort) => json!({ "effort": effort }),
                None => json!({ "enabled": true }),
            };
            if let Some(id) = options.conversation {
                body["session_id"] = conversation_key(id).into();
            }
            if claude {
                body["cache_control"] = json!({ "type": "ephemeral" });
            }
            // Pinned, or OpenRouter would read a PDF with its paid OCR engine for a model that
            // doesn't read files itself ($2 per 1,000 pages, every call).
            if files::any_pdf(call.messages) {
                let engine = match options.native_pdfs {
                    true => "native",
                    false => "cloudflare-ai",
                };
                body["plugins"] = json!([{ "id": "file-parser", "pdf": { "engine": engine } }]);
            }
        }
        Dialect::Ollama => {
            body["max_tokens"] = options.output_limit().into();
            if let Some(effort) = options.effort {
                body["reasoning_effort"] = json!(effort);
            }
            // OpenRouter always ends a stream with the usage; Ollama only when asked.
            body["stream_options"] = json!({ "include_usage": true });
        }
    }
    if !call.tools.is_empty() {
        body["tools"] = tools_json(call.tools).into();
    }
    body
}

/// One system message of `parts` (`Message::System`), or none for none: for Claude (`claude`)
/// with more than one, a text part each, cached at the end of all but the last; else the parts
/// joined.
fn system_message(parts: &[&str], claude: bool) -> Option<Value> {
    match parts {
        [] => None,
        [rest @ .., last] if claude && !rest.is_empty() => {
            let mut content: Vec<Value> = rest
                .iter()
                .map(|text| {
                    json!({ "type": "text", "text": text, "cache_control": { "type": "ephemeral" } })
                })
                .collect();
            content.push(json!({ "type": "text", "text": last }));
            Some(json!({ "role": "system", "content": content }))
        }
        _ => Some(json!({ "role": "system", "content": parts.concat() })),
    }
}

/// The ids `GET {base}/models` lists, in the shape OpenAI and Ollama share:
/// `{"data": [{"id": ...}, ...]}`.
pub async fn list_models(http: &Client, endpoint: &Endpoint<'_>) -> Result<Vec<String>, ChatError> {
    let request = http.get(endpoint.url("models"));
    let response = Direct::send(endpoint.bearer(request)?, LIST_TIMEOUT).await?;
    read_model_list(response, endpoint.slot()).await
}

/// The ids in the response to `GET {base}/models`, or the endpoint's error. `key`: the slot of the
/// key the request carried.
pub(crate) async fn read_model_list(
    mut incoming: impl Incoming,
    key: Option<&'static str>,
) -> Result<Vec<String>, ChatError> {
    #[derive(Deserialize)]
    struct List {
        data: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        id: String,
    }
    let status = incoming.status();
    let bytes = read_capped(&mut incoming).await?;
    check_ok(status, &bytes, key)?;
    let list: List = serde_json::from_slice(&bytes)
        .map_err(|err| ChatError::BadResponse(format!("not a model list: {err}")))?;
    Ok(list.data.into_iter().map(|entry| entry.id).collect())
}

/// A one-off question to a model on OpenRouter whose answer must be JSON of one shape: a
/// system prompt, one user message, and the shape.
pub struct Structured<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub user: &'a str,
    /// `response_format.json_schema`: `{"name", "strict", "schema"}`.
    pub schema: &'a Value,
    pub effort: Effort,
    pub max_output_tokens: u32,
    /// The whole call, from connecting to the last byte.
    pub timeout: Duration,
}

/// Asks `question` at `endpoint` (OpenRouter) without streaming, and returns the reply, whose
/// text is the JSON answer for the caller to parse, and its cost. OpenRouter is told to route
/// only to providers that take every parameter, so the shape is enforced, not merely requested.
/// One attempt, like `complete`.
pub async fn structured(
    http: &Client,
    endpoint: &Endpoint<'_>,
    question: &Structured<'_>,
) -> Result<Completion, ChatError> {
    let body = json!({
        "model": question.model,
        "messages": [
            Message::System(question.system.to_owned()).to_json(Dialect::OpenRouter),
            Message::User(question.user.into()).to_json(Dialect::OpenRouter),
        ],
        "stream": false,
        "max_completion_tokens": question.max_output_tokens,
        "reasoning": { "effort": question.effort },
        "response_format": { "type": "json_schema", "json_schema": question.schema },
        "provider": { "require_parameters": true },
    });
    let request = http
        .post(endpoint.url("chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    let (status, bytes) = send(endpoint.bearer(request)?, question.timeout).await?;
    check_ok(status, &bytes, endpoint.slot())?;
    parse_completion(&bytes, question.model, Dialect::OpenRouter, endpoint.slot())
}

/// A response to a model call or a model list as it arrives: from the endpoint itself (`Direct`),
/// or relayed from a machine's model server. `read_answer` and `read_capped` read both the same
/// way, so what an endpoint sends is checked by one piece of code wherever it came from.
pub(crate) trait Incoming {
    fn status(&self) -> u16;
    /// Whether the body is an event stream (`Content-Type: text/event-stream`).
    fn is_event_stream(&self) -> bool;
    /// `Retry-After`, when it was given in seconds.
    fn retry_after(&self) -> Option<Duration>;
    /// The body's length, when the response announced it: an announced body over the cap is
    /// refused before any of it is read.
    fn content_length(&self) -> Option<u64> {
        None
    }
    /// The body's next piece; `None` once it has all arrived.
    async fn chunk(&mut self) -> Result<Option<Bytes>, ChatError>;
}

/// A response from the endpoint itself. `timeout` is the request's, which its errors name.
pub(crate) struct Direct {
    response: Response,
    timeout: Duration,
}

impl Direct {
    /// Sends `request`, which must finish within `timeout`, body included.
    pub(crate) async fn send(
        request: RequestBuilder,
        timeout: Duration,
    ) -> Result<Self, ChatError> {
        let response = request
            .timeout(timeout)
            .send()
            .await
            .map_err(|err| transport_error(err, timeout))?;
        Ok(Self { response, timeout })
    }
}

impl Incoming for Direct {
    fn status(&self) -> u16 {
        self.response.status().as_u16()
    }

    fn is_event_stream(&self) -> bool {
        self.response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/event-stream"))
    }

    fn retry_after(&self) -> Option<Duration> {
        retry_after(self.response.headers())
    }

    fn content_length(&self) -> Option<u64> {
        self.response.content_length()
    }

    async fn chunk(&mut self) -> Result<Option<Bytes>, ChatError> {
        self.response
            .chunk()
            .await
            .map_err(|err| transport_error(err, self.timeout))
    }
}

/// Sends `request`, which must finish within `timeout`; its status and body, read up to
/// `MAX_BODY_BYTES`.
pub(crate) async fn send(
    request: RequestBuilder,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), ChatError> {
    let mut response = Direct::send(request, timeout).await?;
    Ok((response.status(), read_capped(&mut response).await?))
}

/// How a 2xx to a streaming request came: as an event stream, already read through `on_event`,
/// or in one piece (an endpoint that didn't stream). Anything else is `Whole`, read for its error.
pub(crate) enum Answer {
    Streamed,
    Whole {
        body: Vec<u8>,
        /// The response's `Retry-After`, when it gave one in seconds.
        retry_after: Option<Duration>,
    },
}

/// Sends `request`, which asked for a stream and must finish within `timeout`, and reads its
/// response (`read_answer`).
pub(crate) async fn send_streaming(
    request: RequestBuilder,
    timeout: Duration,
    on_event: impl FnMut(sse::Event) -> Result<(), ChatError>,
) -> Result<(u16, Answer), ChatError> {
    read_answer(Direct::send(request, timeout).await?, on_event).await
}

/// Reads the response to a request that asked for a stream. A 2xx event stream is read as it
/// arrives, each event going to `on_event`, whose error ends the call. Any other response is read
/// whole, up to `MAX_BODY_BYTES`.
pub(crate) async fn read_answer(
    mut incoming: impl Incoming,
    mut on_event: impl FnMut(sse::Event) -> Result<(), ChatError>,
) -> Result<(u16, Answer), ChatError> {
    let status = incoming.status();
    if !(200..300).contains(&status) || !incoming.is_event_stream() {
        let retry_after = incoming.retry_after();
        let body = read_capped(&mut incoming).await?;
        return Ok((status, Answer::Whole { body, retry_after }));
    }
    let bad = ChatError::BadResponse;
    let mut parser = sse::Parser::default();
    let mut read = 0;
    while let Some(chunk) = incoming.chunk().await? {
        read += chunk.len();
        if read > MAX_STREAM_BYTES {
            return Err(bad(format!("stream over {MAX_STREAM_BYTES} bytes")));
        }
        for event in parser.feed(&chunk).map_err(bad)? {
            on_event(event)?;
        }
    }
    if let Some(event) = parser.finish().map_err(bad)? {
        on_event(event)?;
    }
    Ok((status, Answer::Streamed))
}

/// The `Retry-After` header as a wait, when it is a number of seconds, the form the providers
/// send. An HTTP date, or anything else, is ignored.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let seconds: f64 = headers
        .get(header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds.min(86_400.0)))
}

/// Reads the body, failing once it exceeds `MAX_BODY_BYTES`.
async fn read_capped(incoming: &mut impl Incoming) -> Result<Vec<u8>, ChatError> {
    match capped::read_capped(incoming, MAX_BODY_BYTES, Over::Refuse).await? {
        (body, false) => Ok(body),
        (_, true) => Err(ChatError::BadResponse(format!(
            "body over {MAX_BODY_BYTES} bytes"
        ))),
    }
}

/// Whether `err` is a connection not made within `CONNECT_TIMEOUT`, which reqwest counts as a
/// timeout too. That is a network failure, not the request's timeout: nothing was sent, so it is
/// unavailable (and tried again), not a call that ran out of time.
pub(crate) fn connect_timed_out(err: &reqwest::Error) -> bool {
    err.is_connect() && err.is_timeout()
}

/// Whether `status` is a 2xx answer; else the endpoint's error for it, from `body`. `key`: the
/// slot of the key the request carried.
pub(crate) fn check_ok(
    status: u16,
    body: &[u8],
    key: Option<&'static str>,
) -> Result<(), ChatError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    Err(error_for_status(status, error_message(body), key))
}

/// The reply to a streaming call from its answer: the stream put back together (`from_stream`), a
/// 2xx reply in one piece (`parse`), or the endpoint's error with its `Retry-After`. The three
/// wire modules end their calls with this.
pub(crate) fn finish_answer(
    status: u16,
    answer: Answer,
    key: Option<&'static str>,
    from_stream: impl FnOnce() -> Result<Completion, ChatError>,
    parse: impl FnOnce(&[u8]) -> Result<Completion, ChatError>,
) -> Result<Completion, ChatError> {
    match answer {
        Answer::Streamed => from_stream(),
        Answer::Whole { body, .. } if (200..300).contains(&status) => parse(&body),
        Answer::Whole { body, retry_after } => {
            Err(error_for_answer(status, &body, retry_after, key))
        }
    }
}

/// `timeout`: the request's, which is what a timeout means it passed. reqwest counts a connection
/// not made within `CONNECT_TIMEOUT` as a timeout too; that one is a network failure: nothing was
/// sent, so it's tried again, and its message names its own limit.
fn transport_error(err: reqwest::Error, timeout: Duration) -> ChatError {
    if connect_timed_out(&err) {
        ChatError::Unavailable(format!(
            "couldn't connect within {} seconds",
            CONNECT_TIMEOUT.as_secs()
        ))
    } else if err.is_timeout() {
        ChatError::Timeout(timeout)
    } else {
        ChatError::Unavailable(network_failure(err))
    }
}

/// What a request that failed without timing out says, with its cause: "couldn't connect:
/// connection refused", or reqwest's own text and the cause ("error sending request: connection
/// reset"). reqwest's text alone names no cause. Never the URL: it is configuration, not
/// information.
pub(crate) fn network_failure(err: reqwest::Error) -> String {
    let cause = cause(&err);
    let what = if err.is_connect() {
        "couldn't connect".to_owned()
    } else {
        err.without_url().to_string()
    };
    match cause {
        Some(cause) => format!("{what}: {cause}"),
        None => what,
    }
}

/// The kind of the first network I/O error among `err`'s sources, which reads the same on every
/// OS ("connection refused"); else the deepest source's text (a DNS lookup's, say); `None`
/// without a source.
fn cause(err: &reqwest::Error) -> Option<String> {
    use std::io::ErrorKind;
    let mut deepest = None;
    let mut next = std::error::Error::source(err);
    while let Some(source) = next {
        if let Some(io) = source.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::NotConnected
                    | ErrorKind::AddrNotAvailable
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
            )
        {
            return Some(io.kind().to_string());
        }
        deepest = Some(source);
        next = source.source();
    }
    deepest.map(ToString::to_string)
}

/// Maps an HTTP status (or an `error.code` the endpoint put in a 200 body) to the error. `key` is
/// the slot of the key the request carried. Anthropic refuses a call on an account without credit
/// with a 400 that says its credit balance is too low: that is out of credits too.
pub(crate) fn error_for_status(
    status: u16,
    message: String,
    key: Option<&'static str>,
) -> ChatError {
    match status {
        401 | 403 => ChatError::Rejected { key, message },
        402 => ChatError::PaymentRequired(message),
        400 if message.to_lowercase().contains("credit balance is too low") => {
            ChatError::PaymentRequired(message)
        }
        429 => ChatError::RateLimited {
            message,
            retry_after: None,
        },
        408 | 500..=599 => ChatError::Unavailable(message),
        400..=499 => ChatError::Refused { status, message },
        _ => ChatError::BadResponse(format!("unexpected status {status}")),
    }
}

/// The error for a model call's non-2xx `Answer::Whole`: as `error_for_status`, with the
/// endpoint's message from `body` and, for a 429, the wait it asked for.
pub(crate) fn error_for_answer(
    status: u16,
    body: &[u8],
    retry_after: Option<Duration>,
    key: Option<&'static str>,
) -> ChatError {
    match error_for_status(status, error_message(body), key) {
        ChatError::RateLimited { message, .. } => ChatError::RateLimited {
            message,
            retry_after,
        },
        other => other,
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

/// `text` cut to `ERROR_MESSAGE_MAX_CHARS`, for an endpoint's error message.
pub(crate) fn truncate_chars(text: &str) -> String {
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
    fn total_cost(&self) -> Option<UsdNanos> {
        openrouter_cost(
            self.cost,
            self.is_byok,
            self.cost_details
                .as_ref()
                .and_then(|details| details.upstream_inference_cost),
        )
    }
}

/// What an OpenRouter call cost in total, from its `usage`: `cost`, `is_byok` and
/// `cost_details.upstream_inference_cost`. On a BYOK call `cost` is only OpenRouter's fee and the
/// provider bills the user's own key `upstream_inference_cost` on top, so a BYOK call without
/// that figure is unpriced rather than understated. Negative or out-of-range figures are
/// unusable, so also `None`.
pub(crate) fn openrouter_cost(
    cost: Option<f64>,
    is_byok: Option<bool>,
    upstream: Option<f64>,
) -> Option<UsdNanos> {
    let usd = |value: f64| UsdNanos::from_usd(value).ok().filter(|v| v.nanos() >= 0);
    let charged = usd(cost?)?;
    if is_byok != Some(true) {
        return Some(charged);
    }
    charged.checked_add(usd(upstream?)?)
}

fn parse_completion(
    body: &[u8],
    requested_model: &str,
    dialect: Dialect,
    key: Option<&'static str>,
) -> Result<Completion, ChatError> {
    let response: WireResponse = serde_json::from_slice(body)
        .map_err(|err| ChatError::BadResponse(format!("not a completion: {err}")))?;
    completion_from(response, requested_model, dialect, key)
}

/// The text of the readable `reasoning_details` (OpenRouter's `reasoning.text` and
/// `reasoning.summary`; encrypted ones have none), for a reply whose `reasoning` is empty.
fn details_text(details: &[Value]) -> Option<String> {
    let parts: Vec<&str> = details
        .iter()
        .filter_map(|detail| match detail["type"].as_str() {
            Some("reasoning.text") => detail["text"].as_str(),
            Some("reasoning.summary") => detail["summary"].as_str(),
            _ => None,
        })
        .filter(|text| !text.trim().is_empty())
        .collect();
    Some(parts.join("\n\n")).filter(|text| !text.is_empty())
}

fn completion_from(
    response: WireResponse,
    requested_model: &str,
    dialect: Dialect,
    key: Option<&'static str>,
) -> Result<Completion, ChatError> {
    let bad = |what: String| ChatError::BadResponse(what);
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
    // Some models fill only `reasoning_details`, not `reasoning`.
    let thinking = message
        .reasoning
        .filter(|text| !text.trim().is_empty())
        .or_else(|| details_text(message.reasoning_details.as_deref().unwrap_or_default()));
    Ok(Completion {
        text: message.content.filter(|text| !text.trim().is_empty()),
        thinking,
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
        call_ms: None,
    })
}

/// One chunk of a streamed chat completion: the same response with `delta`s for `message`s.
#[derive(Deserialize)]
struct WireChunk {
    model: Option<String>,
    #[serde(default)]
    choices: Vec<WireChunkChoice>,
    /// The last chunk's; kept as sent and read with the rest of the response.
    usage: Option<Value>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct WireChunkChoice {
    delta: Option<WireDelta>,
    finish_reason: Option<String>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct WireDelta {
    content: Option<String>,
    reasoning: Option<String>,
    reasoning_details: Option<Vec<Value>>,
    tool_calls: Option<Vec<WireToolCallDelta>>,
}

/// A fragment of a tool call: its `id` and name come first, then the arguments in pieces.
#[derive(Deserialize)]
struct WireToolCallDelta {
    index: Option<usize>,
    id: Option<String>,
    function: Option<WireFunctionDelta>,
}

#[derive(Deserialize)]
struct WireFunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

/// The `reasoning_details` fields whose text arrives in pieces.
const DETAIL_TEXT_FIELDS: [&str; 4] = ["text", "summary", "data", "signature"];

/// A streamed chat completion so far, put back together as the response it stands for.
#[derive(Default)]
struct Assembly {
    model: Option<String>,
    content: String,
    reasoning: String,
    details: Vec<Value>,
    calls: Vec<(String, String, String)>,
    /// For each wire `index` seen, the call in `calls` its fragments now add to.
    at_index: Vec<usize>,
    finish_reason: Option<String>,
    choice_error: Option<Value>,
    usage: Option<Value>,
    error: Option<Value>,
}

impl Assembly {
    /// Takes one event's data, and passes the thinking and text it adds to `on_delta`.
    fn add(&mut self, data: &str, on_delta: OnDelta<'_>) -> Result<(), ChatError> {
        if data == "[DONE]" {
            return Ok(());
        }
        let chunk: WireChunk = serde_json::from_str(data)
            .map_err(|err| ChatError::BadResponse(format!("not a completion chunk: {err}")))?;
        if chunk.model.is_some() {
            self.model = chunk.model;
        }
        if chunk.usage.is_some() {
            self.usage = chunk.usage;
        }
        if chunk.error.is_some() {
            self.error = chunk.error;
        }
        // One choice is asked for; any other is ignored, as in a whole response.
        let Some(choice) = chunk.choices.into_iter().next() else {
            return Ok(());
        };
        if choice.finish_reason.is_some() {
            self.finish_reason = choice.finish_reason;
        }
        if choice.error.is_some() {
            self.choice_error = choice.error;
        }
        let Some(delta) = choice.delta else {
            return Ok(());
        };
        if let Some(text) = delta.content.filter(|text| !text.is_empty()) {
            on_delta(Delta::Text(&text));
            self.content.push_str(&text);
        }
        let reasoning = delta.reasoning.unwrap_or_default();
        if !reasoning.is_empty() {
            on_delta(Delta::Thinking(&reasoning));
            self.reasoning.push_str(&reasoning);
        }
        for piece in delta.reasoning_details.unwrap_or_default() {
            // Shown from the details only when `reasoning` doesn't carry the same text.
            if reasoning.is_empty()
                && let Some(text) = details_text(std::slice::from_ref(&piece))
            {
                on_delta(Delta::Thinking(&text));
            }
            merge_detail(&mut self.details, piece);
        }
        for call in delta.tool_calls.unwrap_or_default() {
            self.add_call(call)?;
        }
        Ok(())
    }

    /// Adds a fragment of a tool call: to the call its `index` stands for, or, with no index, to
    /// the newest call. A fragment with an id other than its call's starts a new call: some
    /// OpenAI-compatible servers give every call of a reply index 0.
    fn add_call(&mut self, piece: WireToolCallDelta) -> Result<(), ChatError> {
        let new_id = piece.id.filter(|id| !id.is_empty());
        let current = match piece.index {
            Some(index) if index < self.at_index.len() => Some(self.at_index[index]),
            Some(index) if index == self.at_index.len() => None,
            Some(_) => {
                return Err(ChatError::BadResponse(
                    "a tool call fragment skips an index".into(),
                ));
            }
            None if new_id.is_some() => None,
            None => self.calls.len().checked_sub(1),
        };
        let starts = |call: usize| {
            let id = &self.calls[call].0;
            new_id
                .as_ref()
                .is_some_and(|new| !id.is_empty() && id != new)
        };
        let call = match current {
            Some(call) if !starts(call) => call,
            _ => {
                self.calls.push(Default::default());
                let call = self.calls.len() - 1;
                match piece.index {
                    Some(index) if index < self.at_index.len() => self.at_index[index] = call,
                    Some(_) => self.at_index.push(call),
                    None => {}
                }
                call
            }
        };
        let (id, name, arguments) = &mut self.calls[call];
        if let Some(more) = new_id {
            *id = more;
        }
        if let Some(function) = piece.function {
            if name.is_empty()
                && let Some(more) = function.name
            {
                *name = more;
            }
            arguments.push_str(&function.arguments.unwrap_or_default());
        }
        Ok(())
    }

    /// The reply, once the stream has ended. A stream that ended before the reply did (no finish
    /// reason, no error) is a `BadResponse`: what arrived may be cut anywhere.
    fn finish(
        self,
        requested_model: &str,
        dialect: Dialect,
        key: Option<&'static str>,
    ) -> Result<Completion, ChatError> {
        let failed = self.error.is_some() || self.choice_error.is_some();
        if self.finish_reason.is_none() && !failed {
            return Err(ChatError::BadResponse(
                "the stream ended before the reply did".into(),
            ));
        }
        let some_text = |text: String| Some(text).filter(|text| !text.is_empty());
        let mut message = json!({
            "content": some_text(self.content),
            "reasoning": some_text(self.reasoning),
        });
        if !self.details.is_empty() {
            message["reasoning_details"] = self.details.into();
        }
        if !self.calls.is_empty() {
            message["tool_calls"] = self
                .calls
                .into_iter()
                .map(|(id, name, arguments)| {
                    json!({ "id": id, "function": { "name": name, "arguments": arguments } })
                })
                .collect();
        }
        let response = json!({
            "model": self.model,
            "choices": [{
                "message": message,
                "finish_reason": self.finish_reason,
                "error": self.choice_error,
            }],
            "usage": self.usage,
            "error": self.error,
        });
        let response: WireResponse = serde_json::from_value(response)
            .map_err(|err| ChatError::BadResponse(format!("not a completion: {err}")))?;
        completion_from(response, requested_model, dialect, key)
    }
}

/// Adds a streamed piece of `reasoning_details` to the ones so far: a piece with the `index` and
/// `type` of an earlier one continues it (its text fields are appended, a field it didn't have is
/// filled in), anything else is a new one. They go back to OpenRouter as merged.
fn merge_detail(details: &mut Vec<Value>, piece: Value) {
    let continues = |detail: &Value| {
        piece.get("index").is_some_and(Value::is_u64)
            && detail.get("index") == piece.get("index")
            && detail.get("type") == piece.get("type")
    };
    let Some(position) = details.iter().position(continues) else {
        details.push(piece);
        return;
    };
    // Both are objects: only an object has an `index`.
    if let (Value::Object(into), Value::Object(from)) = (&mut details[position], piece) {
        for (field, value) in from {
            match (into.get_mut(&field), value) {
                (Some(Value::String(have)), Value::String(more))
                    if DETAIL_TEXT_FIELDS.contains(&field.as_str()) =>
                {
                    have.push_str(&more);
                }
                (Some(slot), value) if slot.is_null() => *slot = value,
                (Some(_), _) => {}
                (None, value) => {
                    into.insert(field, value);
                }
            }
        }
    }
}

/// A scripted fake endpoint on `127.0.0.1:0`, shared by the tests of every module that calls a
/// model. It answers any method on any path from one script, in order, and records each request.
#[cfg(test)]
pub mod fake {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::{Body, Bytes};
    use axum::extract::State;
    use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
    use axum::response::{IntoResponse, Response};
    use http_body_util::BodyExt;
    use http_body_util::channel::Channel;
    use serde_json::Value;
    use tokio::sync::Notify;
    use tokio::task::JoinHandle;

    use super::Url;

    /// A part of a streamed reply.
    pub enum Part {
        Bytes(Vec<u8>),
        /// Nothing more is sent until `notify_one` on this.
        Wait(Arc<Notify>),
    }

    pub struct Reply {
        pub status: u16,
        pub body: Vec<u8>,
        /// Set: the body is a `text/event-stream` sent in these parts instead of `body`.
        pub stream: Option<Vec<Part>>,
        /// Runs when the request arrives, before the reply is sent.
        pub on_request: Option<Box<dyn FnOnce() + Send>>,
        /// The reply waits for `notify_one` on this before it is sent.
        pub gate: Option<Arc<Notify>>,
        /// Headers sent besides its content type.
        pub headers: Vec<(&'static str, &'static str)>,
    }

    impl Reply {
        pub fn json(status: u16, body: Value) -> Self {
            Self::raw(status, body.to_string().into_bytes())
        }

        pub fn raw(status: u16, body: Vec<u8>) -> Self {
            Self {
                status,
                body,
                stream: None,
                on_request: None,
                gate: None,
                headers: Vec::new(),
            }
        }

        pub fn header(mut self, name: &'static str, value: &'static str) -> Self {
            self.headers.push((name, value));
            self
        }

        /// A 200 event stream, one `data:` event per value, sent in one go.
        pub fn sse(events: &[Value]) -> Self {
            Self::stream(vec![Part::Bytes(sse_bytes(events))])
        }

        /// A 200 event stream sent in `parts`.
        pub fn stream(parts: Vec<Part>) -> Self {
            Self {
                stream: Some(parts),
                ..Self::raw(200, Vec::new())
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
        abandoned: AtomicUsize,
    }

    /// Owned by a streamed reply's body. The server drops the body once the reply has ended, or
    /// once it sees the client's connection close; dropped before the reply's last part was sent
    /// (`sent`), it counts the reply abandoned.
    struct Unfinished {
        sent: Arc<AtomicBool>,
        shared: Arc<Shared>,
    }

    impl Drop for Unfinished {
        fn drop(&mut self) {
            if !self.sent.load(Ordering::SeqCst) {
                self.shared.abandoned.fetch_add(1, Ordering::SeqCst);
            }
        }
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
                abandoned: AtomicUsize::new(0),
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

        /// Streamed replies whose client went away before their last part was sent. Counted when
        /// the server notices the connection close, a moment after the client drops it.
        pub fn abandoned(&self) -> usize {
            self.shared.abandoned.load(Ordering::SeqCst)
        }
    }

    impl Drop for FakeEndpoint {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// `events` as `data:` events: JSON values serialized, strings (such as `[DONE]`) as they are,
    /// and strings starting with `:` as comment lines (keepalives).
    pub fn sse_bytes(events: &[Value]) -> Vec<u8> {
        events
            .iter()
            .map(|event| match event {
                Value::String(comment) if comment.starts_with(':') => format!("{comment}\n\n"),
                Value::String(raw) => format!("data: {raw}\n\n"),
                event => format!("data: {event}\n\n"),
            })
            .collect::<String>()
            .into_bytes()
    }

    async fn handle(
        State(shared): State<Arc<Shared>>,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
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
                let status = StatusCode::from_u16(reply.status).unwrap();
                let mut extra = HeaderMap::new();
                for (name, value) in reply.headers {
                    extra.insert(name, value.parse().unwrap());
                }
                let Some(parts) = reply.stream else {
                    return (
                        status,
                        extra,
                        [(header::CONTENT_TYPE, "application/json")],
                        reply.body,
                    )
                        .into_response();
                };
                let (mut sender, body) = Channel::<Bytes, std::convert::Infallible>::new(4);
                let sent = Arc::new(AtomicBool::new(false));
                let unfinished = Unfinished {
                    sent: Arc::clone(&sent),
                    shared: Arc::clone(&shared),
                };
                tokio::spawn(async move {
                    for part in parts {
                        match part {
                            Part::Bytes(bytes) => {
                                if sender.send_data(Bytes::from(bytes)).await.is_err() {
                                    return;
                                }
                            }
                            Part::Wait(gate) => gate.notified().await,
                        }
                    }
                    // Before `sender` drops, which ends the body.
                    sent.store(true, Ordering::SeqCst);
                });
                // The closure owns `unfinished`, so it drops with the body.
                let body = body.map_frame(move |frame| {
                    let _owned = &unfinished;
                    frame
                });
                (
                    status,
                    extra,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::new(body),
                )
                    .into_response()
            }
            None => (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "application/json")],
                br#"{"error":{"message":"fake endpoint: script exhausted"}}"#.to_vec(),
            )
                .into_response(),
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
            self.streamed(model, messages, tools, &ignore_delta).await
        }

        async fn streamed(
            &self,
            model: &str,
            messages: &[Message],
            tools: &[ToolSpec],
            on_delta: OnDelta<'_>,
        ) -> Result<Completion, ChatError> {
            let call = Call {
                model,
                options: self.options,
                messages,
                tools,
                on_delta,
            };
            complete(&self.http, &self.endpoint(), self.dialect, &call).await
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
            name: "list_projects".into(),
            description: "Lists projects.".into(),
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
                "stream": true,
                "max_completion_tokens": 8192,
                // No level picked: think at the model's own (see `request_body`).
                "reasoning": { "enabled": true },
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
                conversation: None,
                native_pdfs: false,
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

    /// Anthropic's refusal for an account without credit is out of credits; another 400 isn't.
    #[test]
    fn a_400_for_a_low_credit_balance_is_out_of_credits() {
        let low = "Your credit balance is too low to access the Anthropic API. Please go to Plans \
                   & Billing to upgrade or purchase credits.";
        assert_eq!(
            error_for_status(400, low.into(), None),
            ChatError::PaymentRequired(low.into())
        );
        assert!(matches!(
            error_for_status(400, "prompt is too long".into(), None),
            ChatError::Refused { status: 400, .. }
        ));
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
            ChatError::RateLimited {
                message: "Rate limit exceeded".into(),
                retry_after: None
            }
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
    async fn a_rate_limit_carries_the_wait_its_retry_after_header_asks_for() {
        let limited = || Reply::json(429, json!({ "error": { "message": "slow down" } }));
        let fake = FakeEndpoint::start(vec![
            limited().header("retry-after", "7"),
            limited().header("retry-after", "1.5"),
            limited().header("retry-after", "Wed, 21 Oct 2015 07:28:00 GMT"),
        ])
        .await;
        let client = TestClient::new(&fake);
        let mut waits = Vec::new();
        for _ in 0..3 {
            match client.complete("vendor/model", &user("x"), &[]).await {
                Err(ChatError::RateLimited { retry_after, .. }) => waits.push(retry_after),
                other => panic!("expected a rate limit, got {other:?}"),
            }
        }
        // A date isn't a number of seconds: the caller falls back to its own waits.
        assert_eq!(
            waits,
            [
                Some(Duration::from_secs(7)),
                Some(Duration::from_millis(1_500)),
                None
            ]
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
        // Its cause, not reqwest's "error sending request".
        assert_eq!(
            err,
            ChatError::Unavailable("couldn't connect: connection refused".into())
        );
    }

    #[tokio::test]
    async fn a_connection_that_never_opens_is_unavailable_within_the_connect_limit() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            // Accept and hold every connection without a word, so the TLS handshake, which
            // reqwest's connect limit covers, never ends.
            let held: Vec<_> = listener.incoming().collect();
            drop(held);
        });
        let err = send(http_client().get(base), Duration::from_secs(60))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            ChatError::Unavailable("couldn't connect within 10 seconds".into())
        );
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

    /// Collects a call's deltas, joining runs of one kind: `("thinking" | "text", what)`.
    #[derive(Default)]
    struct Deltas(std::sync::Mutex<Vec<(&'static str, String)>>);

    impl Deltas {
        fn push(&self, delta: Delta<'_>) {
            let (kind, more) = match delta {
                Delta::Thinking(more) => ("thinking", more),
                Delta::Text(more) => ("text", more),
                Delta::Prompt { .. } => return,
            };
            let mut seen = self.0.lock().unwrap();
            match seen.last_mut() {
                Some((last, text)) if *last == kind => text.push_str(more),
                _ => seen.push((kind, more.to_owned())),
            }
        }

        fn take(&self) -> Vec<(&'static str, String)> {
            std::mem::take(&mut self.0.lock().unwrap())
        }
    }

    /// `events` as an event stream sent a few bytes at a time.
    fn trickled(events: &[Value]) -> Reply {
        let bytes = super::fake::sse_bytes(events);
        Reply::stream(
            bytes
                .chunks(7)
                .map(|chunk| super::fake::Part::Bytes(chunk.to_vec()))
                .collect(),
        )
    }

    fn chunk(delta: Value) -> Value {
        json!({ "id": "gen-1", "model": "vendor/model-2026", "choices": [{ "index": 0, "delta": delta, "finish_reason": null }] })
    }

    #[tokio::test]
    async fn a_streamed_reply_is_the_completion_its_whole_twin_would_be() {
        let usage = json!({ "prompt_tokens": 12, "completion_tokens": 30, "cost": 0.000_042,
                            "prompt_tokens_details": { "cached_tokens": 4 } });
        let stream = trickled(&[
            json!(": OPENROUTER PROCESSING"),
            chunk(json!({ "role": "assistant", "content": "" })),
            chunk(json!({ "reasoning": "Let me ", "reasoning_details": [
                { "type": "reasoning.text", "text": "Let me ", "format": "f", "index": 0 } ] })),
            chunk(json!({ "reasoning": "think. é", "reasoning_details": [
                { "type": "reasoning.text", "text": "think. é", "index": 0, "signature": null } ] })),
            chunk(json!({ "reasoning_details": [
                { "type": "reasoning.text", "index": 0, "signature": "sig" },
                { "type": "reasoning.encrypted", "data": "xyz", "index": 1 } ] })),
            chunk(json!({ "content": "Two " })),
            chunk(json!({ "content": "calls." })),
            chunk(
                json!({ "tool_calls": [{ "index": 0, "id": "c1", "type": "function",
                                           "function": { "name": "list_projects", "arguments": "" } }] }),
            ),
            chunk(
                json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "{\"a\":" } }] }),
            ),
            chunk(
                json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "1}" } },
                                         { "index": 1, "id": "c2", "function": { "name": "get_budget", "arguments": "{}" } }] }),
            ),
            json!({ "id": "gen-1", "model": "vendor/model-2026", "usage": usage,
                    "choices": [{ "index": 0, "delta": { "content": "" }, "finish_reason": "tool_calls" }] }),
            json!("[DONE]"),
        ]);
        let whole = Reply::json(
            200,
            json!({
                "model": "vendor/model-2026",
                "choices": [{ "finish_reason": "tool_calls", "message": {
                    "role": "assistant",
                    "content": "Two calls.",
                    "reasoning": "Let me think. é",
                    "reasoning_details": [
                        { "type": "reasoning.text", "text": "Let me think. é", "format": "f", "index": 0, "signature": "sig" },
                        { "type": "reasoning.encrypted", "data": "xyz", "index": 1 },
                    ],
                    "tool_calls": [
                        { "id": "c1", "type": "function", "function": { "name": "list_projects", "arguments": "{\"a\":1}" } },
                        { "id": "c2", "type": "function", "function": { "name": "get_budget", "arguments": "{}" } },
                    ],
                } }],
                "usage": usage,
            }),
        );
        let fake = FakeEndpoint::start(vec![stream, whole]).await;
        let client = TestClient::new(&fake);
        let deltas = Deltas::default();
        let streamed = client
            .streamed("vendor/model", &user("x"), &[], &|delta| deltas.push(delta))
            .await
            .unwrap();
        let in_one_piece = client
            .complete("vendor/model", &user("x"), &[])
            .await
            .unwrap();

        assert_eq!(streamed, in_one_piece);
        assert_eq!(streamed.thinking.as_deref(), Some("Let me think. é"));
        assert_eq!(streamed.tool_calls.len(), 2);
        assert_eq!(streamed.cached_tokens, Some(4));
        assert_eq!(
            deltas.take(),
            [
                ("thinking", "Let me think. é".to_owned()),
                ("text", "Two calls.".to_owned())
            ]
        );
    }

    /// Some OpenAI-compatible servers number every call of a reply 0. Each call starts with its
    /// own id, and a new id starts a new call, so they stay apart.
    #[tokio::test]
    async fn streamed_calls_that_all_have_index_0_stay_apart_by_their_ids() {
        let stream = trickled(&[
            chunk(
                json!({ "tool_calls": [{ "index": 0, "id": "c1", "type": "function",
                                           "function": { "name": "read_file", "arguments": "{\"path\":" } }] }),
            ),
            chunk(json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "\"a\"}" } }] })),
            chunk(
                json!({ "tool_calls": [{ "index": 0, "id": "c2", "type": "function",
                                           "function": { "name": "list_dir", "arguments": "{" } }] }),
            ),
            chunk(
                json!({ "tool_calls": [{ "index": 0, "id": "c2", "function": { "arguments": "}" } }] }),
            ),
            json!({ "id": "gen-1", "model": "vendor/model-2026",
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }] }),
            json!("[DONE]"),
        ]);
        let fake = FakeEndpoint::start(vec![stream]).await;
        let client = TestClient::new(&fake);
        let streamed = client
            .streamed("vendor/model", &user("x"), &[], &|_| {})
            .await
            .unwrap();
        let calls: Vec<(&str, &str, &str)> = streamed
            .tool_calls
            .iter()
            .map(|call| (&*call.id, &*call.name, &*call.arguments))
            .collect();
        assert_eq!(
            calls,
            [
                ("c1", "read_file", "{\"path\":\"a\"}"),
                ("c2", "list_dir", "{}")
            ]
        );
    }

    #[tokio::test]
    async fn dropping_a_call_mid_stream_closes_its_connection() {
        use super::fake::Part;
        use std::sync::Arc;
        use tokio::sync::Notify;

        let finish = json!({ "id": "gen-1", "model": "vendor/model-2026",
                             "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] });
        let never = Arc::new(Notify::new());
        let fake = FakeEndpoint::start(vec![
            Reply::stream(vec![
                Part::Bytes(super::fake::sse_bytes(&[chunk(
                    json!({ "content": "Hel" }),
                )])),
                Part::Wait(never),
                Part::Bytes(super::fake::sse_bytes(&[finish.clone(), json!("[DONE]")])),
            ]),
            trickled(&[
                chunk(json!({ "content": "Whole." })),
                finish,
                json!("[DONE]"),
            ]),
        ])
        .await;
        let client = TestClient::new(&fake);

        // The call is dropped once its first text has arrived, as a stopped turn drops it.
        let first_text = Notify::new();
        let on_delta = |_: Delta<'_>| first_text.notify_one();
        let messages = user("x");
        tokio::select! {
            _ = client.streamed("vendor/model", &messages, &[], &on_delta) => {
                panic!("the reply can't end while its stream waits");
            }
            arrived = tokio::time::timeout(Duration::from_secs(10), first_text.notified()) => {
                arrived.expect("the first text arrives within 10 s");
            }
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while fake.abandoned() == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the server saw the connection close");

        // A reply read to its end isn't counted.
        let whole = client
            .complete("vendor/model", &user("x"), &[])
            .await
            .unwrap();
        assert_eq!(whole.text.as_deref(), Some("Whole."));
        assert_eq!(fake.abandoned(), 1);
    }

    #[tokio::test]
    async fn ollamas_stream_ends_with_a_usage_chunk_it_was_asked_for() {
        let fake = FakeEndpoint::start(vec![trickled(&[
            chunk(json!({ "role": "assistant", "reasoning": "Hm." })),
            chunk(json!({ "tool_calls": [{ "index": 0, "id": "call_1", "type": "function",
                                           "function": { "name": "get_time", "arguments": "{}" } }] })),
            json!({ "model": "gpt-oss:20b", "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }] }),
            json!({ "model": "gpt-oss:20b", "choices": [], "usage": { "prompt_tokens": 70, "completion_tokens": 9 } }),
            json!("[DONE]"),
        ])])
        .await;
        let mut client = TestClient::new(&fake);
        client.dialect = Dialect::Ollama;
        client.key = None;
        let got = client
            .complete("gpt-oss:20b", &user("x"), &[])
            .await
            .unwrap();
        assert_eq!(got.thinking.as_deref(), Some("Hm."));
        assert_eq!(got.tool_calls[0].name, "get_time");
        assert_eq!(got.finish_reason, FinishReason::ToolCalls);
        assert_eq!(
            (got.prompt_tokens, got.completion_tokens),
            (Some(70), Some(9))
        );
        assert_eq!(got.native, None);

        let body = &fake.seen()[0].body;
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"], json!({ "include_usage": true }));
        // Ollama's thinking models think by default; nothing is sent for it.
        assert_eq!(body.get("reasoning"), None);
        assert_eq!(body.get("session_id"), None);
    }

    #[tokio::test]
    async fn a_stream_that_fails_or_stops_short_is_an_error_not_a_reply() {
        let failed = trickled(&[
            chunk(json!({ "content": "Hal" })),
            json!({ "error": { "code": 502, "message": "Provider disconnected unexpectedly" },
                    "choices": [{ "index": 0, "delta": { "content": "" }, "finish_reason": "error" }] }),
            json!("[DONE]"),
        ]);
        let cut = trickled(&[chunk(json!({ "content": "Half a rep" }))]);
        let junk = trickled(&[json!("not json")]);
        let fake = FakeEndpoint::start(vec![failed, cut, junk]).await;
        let client = TestClient::new(&fake);
        let err = client.complete("a/b", &user("x"), &[]).await.unwrap_err();
        assert_eq!(
            err,
            ChatError::Unavailable("Provider disconnected unexpectedly".into())
        );
        let err = client.complete("a/b", &user("x"), &[]).await.unwrap_err();
        assert_eq!(
            err,
            ChatError::BadResponse("the stream ended before the reply did".into())
        );
        let err = client.complete("a/b", &user("x"), &[]).await.unwrap_err();
        assert!(matches!(err, ChatError::BadResponse(_)), "{err:?}");
    }

    #[tokio::test]
    async fn thinking_is_read_from_reasoning_details_when_reasoning_is_empty() {
        let fake = FakeEndpoint::start(vec![answer(json!({
            "role": "assistant",
            "content": "ok",
            "reasoning": null,
            "reasoning_details": [
                { "type": "reasoning.summary", "summary": "Weighed two options." },
                { "type": "reasoning.encrypted", "data": "opaque" },
                { "type": "reasoning.text", "text": "Then picked one." },
            ],
        }))])
        .await;
        let got = TestClient::new(&fake)
            .complete("openai/gpt-x", &user("x"), &[])
            .await
            .unwrap();
        assert_eq!(
            got.thinking.as_deref(),
            Some("Weighed two options.\n\nThen picked one.")
        );
    }

    /// A message's files go before its text as content parts, each after a line naming it; a
    /// call with a PDF pins OpenRouter's engine: its own reading where the model reads files,
    /// else its free text extraction, never its paid OCR. Ollama gets no plugins.
    #[test]
    fn files_go_as_content_parts_and_a_pdf_pins_openrouters_engine() {
        let body = |dialect, native_pdfs, messages: &[Message]| {
            let call = Call {
                model: "vendor/model",
                options: CallOptions {
                    native_pdfs,
                    ..CallOptions::default()
                },
                messages,
                tools: &[],
                on_delta: &ignore_delta,
            };
            request_body(dialect, &call)
        };
        let sample = [files::tests::sample()];
        let free = body(Dialect::OpenRouter, false, &sample);
        assert_eq!(
            free["messages"][0],
            json!({ "role": "user", "content": [
                { "type": "text", "text": "Attached: a.png" },
                { "type": "image_url", "image_url": { "url": "data:image/png;base64,cG5n" } },
                { "type": "text", "text": "Attached: b.pdf" },
                { "type": "file", "file": {
                    "filename": "b.pdf", "file_data": "data:application/pdf;base64,cGRm",
                } },
                { "type": "text", "text": "Attached: c.csv\nx,y" },
                { "type": "text", "text": "[d.png: an image this model can't read]" },
                { "type": "text", "text": "What are these?" },
            ] })
        );
        assert_eq!(
            free["plugins"],
            json!([{ "id": "file-parser", "pdf": { "engine": "cloudflare-ai" } }])
        );
        let native = body(Dialect::OpenRouter, true, &sample);
        assert_eq!(native["plugins"][0]["pdf"]["engine"], "native");

        let image = [Message::User(UserMessage {
            text: String::new(),
            files: vec![Attached::File {
                name: "a.png".into(),
                kind: files::FileKind::Png,
                bytes: b"png".as_slice().into(),
            }],
        })];
        let ollama = body(Dialect::Ollama, false, &image);
        assert_eq!(
            ollama["messages"][0]["content"],
            json!([
                { "type": "text", "text": "Attached: a.png" },
                { "type": "image_url", "image_url": { "url": "data:image/png;base64,cG5n" } },
            ])
        );
        assert!(ollama.get("plugins").is_none());
        assert!(
            body(Dialect::OpenRouter, false, &image)
                .get("plugins")
                .is_none()
        );
    }

    /// A system prompt in parts goes to Claude on OpenRouter as text parts, each but the last
    /// cached at its end, and to every other model joined, as one prompt in one part always goes.
    #[test]
    fn system_parts_are_cached_parts_for_claude_and_joined_for_the_rest() {
        let parts = [
            Message::System("Fixed.\n\n".into()),
            Message::System("Yours.\n\n".into()),
            Message::System("Project.\n\n".into()),
            Message::System("Chat.".into()),
            Message::User("hi".into()),
        ];
        let first = |dialect, model, messages: &[Message]| {
            let call = Call {
                model,
                options: CallOptions::default(),
                messages,
                tools: &[],
                on_delta: &ignore_delta,
            };
            request_body(dialect, &call)["messages"][0].clone()
        };
        let cached = |text: &str| json!({ "type": "text", "text": text, "cache_control": { "type": "ephemeral" } });
        assert_eq!(
            first(Dialect::OpenRouter, "anthropic/claude-haiku-5.5", &parts),
            json!({ "role": "system", "content": [
                cached("Fixed.\n\n"),
                cached("Yours.\n\n"),
                cached("Project.\n\n"),
                { "type": "text", "text": "Chat." },
            ] })
        );
        let joined =
            json!({ "role": "system", "content": "Fixed.\n\nYours.\n\nProject.\n\nChat." });
        assert_eq!(first(Dialect::OpenRouter, "openai/gpt-x", &parts), joined);
        assert_eq!(first(Dialect::Ollama, "qwen3", &parts), joined);
        let whole = [Message::System("All.".into()), Message::User("hi".into())];
        assert_eq!(
            first(Dialect::OpenRouter, "anthropic/claude-haiku-5.5", &whole),
            json!({ "role": "system", "content": "All." })
        );
    }

    #[tokio::test]
    async fn claude_on_openrouter_is_cached_and_every_call_names_its_conversation() {
        let reply = || answer(json!({ "role": "assistant", "content": "ok" }));
        let fake = FakeEndpoint::start(vec![reply(), reply()]).await;
        let mut client = TestClient::new(&fake);
        client.options.conversation = Some(42);
        client
            .complete("anthropic/claude-haiku-5.5", &user("x"), &[])
            .await
            .unwrap();
        client
            .complete("openai/gpt-x", &user("x"), &[])
            .await
            .unwrap();

        let seen = fake.seen();
        assert_eq!(
            seen[0].body["cache_control"],
            json!({ "type": "ephemeral" })
        );
        // The other models OpenRouter serves cache on their own.
        assert_eq!(seen[1].body.get("cache_control"), None);
        for seen in seen.iter() {
            assert_eq!(seen.body["session_id"], "director-session-42");
        }
    }
}
