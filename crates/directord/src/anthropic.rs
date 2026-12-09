//! Client for Anthropic's Messages API (`POST /v1/messages`), over plain HTTP: Anthropic has no
//! Rust SDK. It speaks `chat_completions`' `Message`, `Call`, `Completion` and `ChatError`, so a
//! session can move between providers in the middle of a conversation. Replies stream: their
//! events are put back together into the message a call without streaming returns (`Assembly`),
//! and that is parsed as one.
//!
//! Thinking. Claude may think before it answers, and each thinking block carries a signature
//! bound to what came before it: the system prompt, the tools and every earlier message. Every
//! reply's whole `content` is kept as `Native::Anthropic` and replayed verbatim on every later
//! call, earlier turns included: the history only grows, so the blocks stay valid, models that
//! preserve thinking keep their reasoning (the API leaves it out for older ones), and each call
//! reads the one before it from the prompt cache. Stripping earlier turns' blocks instead cost a
//! cache write of the whole previous turn on every new one. The system prompt and the tools are
//! frozen in the branch's system entry (`context::ChatContext::tool_specs`); a compaction or a
//! fresh system entry changes what came before the replies it follows, so theirs go
//! (`Native::after_prefix_change`). Replies from other providers are rebuilt as text and
//! `tool_use` blocks.
//!
//! Should a signature still not match (a bug, or a history edited by hand), Claude refuses the
//! request with a 400 before generating anything, on accounts that enforce the check (those
//! created from 2026-08-31; older ones let the block through), so it is sent once more without
//! any thinking blocks, which the API always accepts.
//!
//! A model that takes adaptive thinking (its model list says so) is asked for it with summaries:
//! Claude 5 models think by default but leave the text out, and Opus/Sonnet 4.6 to Opus 4.8
//! don't think unless asked. Older models (Haiku 4.5 and the other 4.5s) refuse `adaptive`, so
//! they get no `thinking` field and don't think.

use reqwest::{Client, Url, header};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::chat_completions::{
    self, Call, ChatError, Completion, Delta, Effort, Endpoint, FinishReason, LIST_TIMEOUT,
    Message, Native, OnDelta, ToolCall, arguments_object, tokens, truncate_chars,
};
use crate::files::{self, Part};

/// Anthropic's API root.
pub const BASE_URL: &str = "https://api.anthropic.com/v1";
/// The key slot (see `keys`), named by its environment variable.
pub const KEY_VAR: &str = "ANTHROPIC_API_KEY";
/// The slot of the workspace calls run in, which a key not scoped to one workspace (an
/// organization's "all workspaces" key) must name on every request, or Anthropic refuses it.
pub const WORKSPACE_VAR: &str = "ANTHROPIC_WORKSPACE_ID";
/// The header `WORKSPACE_VAR`'s value goes in.
pub const WORKSPACE_HEADER: &str = "anthropic-workspace-id";
/// The API version every request names.
const VERSION: &str = "2026-10-21";
/// Models per page of the model list, the API's maximum.
const MODELS_PAGE_LIMIT: u32 = 1_000;
/// Pages of the model list read before giving up: far more models than Anthropic has.
const MAX_MODEL_PAGES: usize = 10;

/// Sends the call's model the conversation and returns its reply, streaming it to
/// `call.on_delta`. One attempt, plus one more without thinking blocks if Claude refused a stale
/// signature (see the module comment); that refusal comes before any output, so nothing is billed
/// twice. No `tools` field is sent when the call offers none, and no effort without
/// `options.effort` (the model's default applies). `adaptive_thinking` is the model's
/// `ListedModel::adaptive_thinking`: it asks for adaptive thinking with summaries.
pub async fn complete(
    http: &Client,
    endpoint: &Endpoint<'_>,
    call: &Call<'_>,
    adaptive_thinking: bool,
) -> Result<Completion, ChatError> {
    let body = |keep_thinking| request_body(call, adaptive_thinking, keep_thinking);
    let (first, sent_thinking) = body(true);
    match post_message(http, endpoint, &first, call).await {
        Err(err) if sent_thinking && is_stale_thinking(&err) => {
            tracing::warn!(
                err = %endpoint.redact(err),
                "Claude refused a thinking block; sending the turn without them"
            );
            post_message(http, endpoint, &body(false).0, call).await
        }
        result => result,
    }
}

/// A model as Anthropic lists it.
#[derive(Debug, PartialEq)]
pub struct ListedModel {
    pub id: String,
    pub name: Option<String>,
    /// The context window in tokens.
    pub context_length: Option<u32>,
    /// Most tokens a reply may use (`max_tokens`).
    pub max_output_tokens: Option<u32>,
    /// The efforts it takes (`capabilities.effort`), strongest first; empty when it takes none.
    pub efforts: Vec<Effort>,
    /// It takes `thinking: {type: "adaptive"}` (`capabilities.thinking.types.adaptive`).
    pub adaptive_thinking: bool,
}

/// Every model the key can use, following the list's pages.
pub async fn list_models(
    http: &Client,
    endpoint: &Endpoint<'_>,
) -> Result<Vec<ListedModel>, ChatError> {
    #[derive(Deserialize)]
    struct Page {
        data: Vec<Entry>,
        #[serde(default)]
        has_more: bool,
        last_id: Option<String>,
    }
    #[derive(Deserialize)]
    struct Entry {
        id: String,
        display_name: Option<String>,
        max_input_tokens: Option<u64>,
        max_tokens: Option<u64>,
        /// A tree with `{"supported": bool}` at each leaf, e.g. `effort.max.supported`.
        #[serde(default)]
        capabilities: Value,
    }
    let mut models = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..MAX_MODEL_PAGES {
        let mut url: Url = endpoint.base.clone();
        url.path_segments_mut()
            .expect("the base URL is http(s)")
            .pop_if_empty()
            .push("models");
        url.query_pairs_mut()
            .append_pair("limit", &MODELS_PAGE_LIMIT.to_string());
        if let Some(after) = &after {
            url.query_pairs_mut().append_pair("after_id", after);
        }
        let request = with_headers(http.get(url), endpoint)?;
        let (status, bytes) = chat_completions::send(request, LIST_TIMEOUT).await?;
        chat_completions::check_ok(status, &bytes, endpoint.slot())?;
        let page: Page = serde_json::from_slice(&bytes)
            .map_err(|err| ChatError::BadResponse(format!("not a model list: {err}")))?;
        models.extend(page.data.into_iter().map(|entry| {
            ListedModel {
                efforts: Effort::strongest_first(
                    Effort::ALL
                        .into_iter()
                        .map(Effort::as_str)
                        .filter(|name| entry.capabilities["effort"][name]["supported"] == true),
                ),
                adaptive_thinking: entry.capabilities["thinking"]["types"]["adaptive"]["supported"]
                    == true,
                id: entry.id,
                name: entry.display_name,
                context_length: tokens(entry.max_input_tokens),
                max_output_tokens: tokens(entry.max_tokens),
            }
        }));
        if !page.has_more {
            return Ok(models);
        }
        after = Some(page.last_id.ok_or_else(|| {
            ChatError::BadResponse("a model list page has more but no last_id".into())
        })?);
    }
    Err(ChatError::BadResponse(format!(
        "the model list runs past {MAX_MODEL_PAGES} pages"
    )))
}

/// `request` with the key and the API version.
fn with_headers(
    request: reqwest::RequestBuilder,
    endpoint: &Endpoint<'_>,
) -> Result<reqwest::RequestBuilder, ChatError> {
    let request = endpoint.with_slot_headers(request.header("anthropic-version", VERSION))?;
    Ok(match &endpoint.key {
        Some(key) => request.header("x-api-key", key.header(key.secret.expose().to_owned())?),
        None => request,
    })
}

async fn post_message(
    http: &Client,
    endpoint: &Endpoint<'_>,
    body: &Value,
    call: &Call<'_>,
) -> Result<Completion, ChatError> {
    let request = http
        .post(endpoint.url("messages"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    let request = with_headers(request, endpoint)?;
    let mut assembly = Assembly::default();
    let (status, answer) =
        chat_completions::send_streaming(request, call.options.timeout(), |event| {
            assembly.add(&event.data, call.on_delta)
        })
        .await?;
    chat_completions::finish_answer(
        status,
        answer,
        endpoint.slot(),
        || assembly.finish(call.model),
        |body| parse_message(body, call.model),
    )
}

/// A streamed message so far, put back together as the message it stands for. Each block's
/// `index` is its place in `content`; tool input arrives as JSON text in pieces and is parsed when
/// its block stops.
#[derive(Default)]
struct Assembly {
    model: Option<String>,
    blocks: Vec<Value>,
    /// Each block's `input_json_delta`s so far.
    inputs: Vec<String>,
    stop_reason: Option<Value>,
    /// `message_start`'s, then each `message_delta`'s fields over it (they are totals so far).
    usage: Map<String, Value>,
    stopped: bool,
    /// Thinking has been shown, so the next thinking block's first delta starts after a gap, as
    /// `Completion::thinking` joins blocks.
    shown_thinking: bool,
    gap_before_thinking: bool,
}

impl Assembly {
    fn add(&mut self, data: &str, on_delta: OnDelta<'_>) -> Result<(), ChatError> {
        let bad = |what: &str| ChatError::BadResponse(what.to_owned());
        let event: Value =
            serde_json::from_str(data).map_err(|_| bad("a stream event isn't JSON"))?;
        let index = || -> Result<usize, ChatError> {
            event["index"]
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .ok_or_else(|| bad("a block event has no index"))
        };
        match event["type"].as_str() {
            Some("message_start") => {
                let message = &event["message"];
                self.model = message["model"].as_str().map(str::to_owned);
                if let Some(Value::Object(usage)) = message.get("usage") {
                    self.usage.clone_from(usage);
                    // As `Completion` counts the prompt: the cached and written apart too.
                    let count = |field: &str| {
                        usage
                            .get(field)
                            .and_then(Value::as_u64)
                            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
                    };
                    let (input, cached, written) = (
                        count("input_tokens"),
                        count("cache_read_input_tokens"),
                        count("cache_creation_input_tokens"),
                    );
                    on_delta(Delta::Prompt {
                        tokens: input.saturating_add(cached).saturating_add(written),
                        cached,
                        written,
                    });
                }
            }
            Some("content_block_start") => {
                if index()? != self.blocks.len() {
                    return Err(bad("content blocks arrived out of order"));
                }
                let block = event["content_block"].clone();
                if block["type"] == "thinking" {
                    self.gap_before_thinking = self.shown_thinking;
                }
                self.blocks.push(block);
                self.inputs.push(String::new());
            }
            Some("content_block_delta") => {
                let index = index()?;
                let block = self
                    .blocks
                    .get_mut(index)
                    .ok_or_else(|| bad("a delta for a block that never started"))?;
                let delta = &event["delta"];
                let piece = |field: &str| delta[field].as_str().unwrap_or_default();
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        on_delta(Delta::Text(piece("text")));
                        append(block, "text", piece("text"));
                    }
                    Some("thinking_delta") => {
                        let thinking = piece("thinking");
                        if !thinking.is_empty() {
                            if self.gap_before_thinking {
                                on_delta(Delta::Thinking("\n\n"));
                                self.gap_before_thinking = false;
                            }
                            on_delta(Delta::Thinking(thinking));
                            self.shown_thinking = true;
                        }
                        append(block, "thinking", thinking);
                    }
                    Some("signature_delta") => append(block, "signature", piece("signature")),
                    Some("input_json_delta") => self.inputs[index].push_str(piece("partial_json")),
                    // Kinds added later aren't read; the block keeps what it started with.
                    _ => {}
                }
            }
            Some("content_block_stop") => {
                let index = index()?;
                let block = self
                    .blocks
                    .get_mut(index)
                    .ok_or_else(|| bad("a stop for a block that never started"))?;
                if matches!(block["type"].as_str(), Some("tool_use" | "server_tool_use")) {
                    let input = self.inputs[index].trim();
                    block["input"] = if input.is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(input)
                            .map_err(|_| bad("a tool call's streamed input isn't JSON"))?
                    };
                }
            }
            Some("message_delta") => {
                if let Some(reason) = event["delta"].get("stop_reason") {
                    self.stop_reason = Some(reason.clone());
                }
                if let Some(Value::Object(usage)) = event.get("usage") {
                    for (field, value) in usage {
                        self.usage.insert(field.clone(), value.clone());
                    }
                }
            }
            Some("message_stop") => self.stopped = true,
            // After a 200: overloaded, or failed while generating.
            Some("error") => {
                let message = event["error"]["message"].as_str().unwrap_or("no message");
                return Err(ChatError::Unavailable(truncate_chars(message)));
            }
            // `ping`, and event types added later.
            _ => {}
        }
        Ok(())
    }

    /// The reply, once the stream has ended. A stream that ended before `message_stop` is a
    /// `BadResponse`: what arrived may be cut anywhere.
    fn finish(self, requested_model: &str) -> Result<Completion, ChatError> {
        if !self.stopped {
            return Err(ChatError::BadResponse(
                "the stream ended before the message did".into(),
            ));
        }
        let message = json!({
            "model": self.model,
            "content": self.blocks,
            "stop_reason": self.stop_reason,
            "usage": self.usage,
        });
        let message: WireMessage = serde_json::from_value(message)
            .map_err(|err| ChatError::BadResponse(format!("not a message: {err}")))?;
        message_from(message, requested_model)
    }
}

/// Appends `piece` to the block's text field `field`, creating it if it isn't there.
fn append(block: &mut Value, field: &str, piece: &str) {
    match block.get_mut(field) {
        Some(Value::String(text)) => text.push_str(piece),
        _ => block[field] = piece.into(),
    }
}

/// Claude's refusal of a thinking block whose signature no longer matches the conversation:
/// "Invalid `signature` in `thinking` block".
fn is_stale_thinking(err: &ChatError) -> bool {
    matches!(err, ChatError::Refused { status: 400, message }
        if message.contains("signature") && message.contains("thinking"))
}

/// The request body, and whether it carries any thinking block. `keep_thinking` sends every
/// thinking block the replies hold; without it, none goes (the module comment says why).
pub(crate) fn request_body(
    call: &Call<'_>,
    adaptive_thinking: bool,
    keep_thinking: bool,
) -> (Value, bool) {
    let Call {
        model,
        options,
        messages,
        tools,
        ..
    } = *call;
    let mut system: Vec<&str> = Vec::new();
    // Consecutive messages of one role are merged: the API wants roles to alternate, and tool
    // results (one `Message::Tool` each) go back together in one user message.
    let mut turns: Vec<(&str, Vec<Value>)> = Vec::new();
    let mut sent_thinking = false;
    for message in messages {
        let (role, blocks) = match message {
            Message::System(text) => {
                system.push(text);
                continue;
            }
            Message::User(user) if user.files.is_empty() => {
                ("user", vec![json!({ "type": "text", "text": user.text })])
            }
            Message::User(user) => {
                let blocks = files::parts(user)
                    .into_iter()
                    .map(|part| match part {
                        Part::Text(text) => json!({ "type": "text", "text": text }),
                        Part::Image { media_type, data } => json!({
                            "type": "image",
                            "source": { "type": "base64", "media_type": media_type, "data": data },
                        }),
                        Part::Pdf { data, .. } => json!({
                            "type": "document",
                            "source": {
                                "type": "base64",
                                "media_type": "application/pdf",
                                "data": data,
                            },
                        }),
                    })
                    .collect();
                ("user", blocks)
            }
            Message::Assistant {
                text,
                tool_calls,
                native,
            } => {
                let blocks = match native {
                    Some(Native::Anthropic(content)) if keep_thinking => content.clone(),
                    Some(Native::Anthropic(content)) => without_thinking(content.clone()),
                    _ => rebuilt(text.as_deref(), tool_calls),
                };
                sent_thinking |= blocks.iter().any(is_thinking);
                ("assistant", blocks)
            }
            Message::Tool {
                tool_call_id,
                content,
            } => (
                "user",
                vec![json!({
                    "type": "tool_result",
                    "tool_use_id": tool_use_id(tool_call_id),
                    "content": content,
                })],
            ),
        };
        if blocks.is_empty() {
            continue;
        }
        match turns.last_mut() {
            Some((last, content)) if *last == role => content.extend(blocks),
            _ => turns.push((role, blocks)),
        }
    }

    let mut body = json!({
        "model": model,
        "stream": true,
        "max_tokens": options.output_limit(),
        "messages": turns
            .into_iter()
            .map(|(role, content)| json!({ "role": role, "content": content }))
            .collect::<Vec<_>>(),
        // Caches the conversation up to its last block, so the next call of a turn, and the next
        // turn, read it back at a tenth of the price.
        "cache_control": { "type": "ephemeral" },
    });
    // The system prompt's parts (`Message::System`), most stable first, as text blocks cached at
    // the end of each but the last: a new chat that sends the same tools and leading parts as one
    // from the last few minutes reads them from the cache (`plans/prompt-layers.md`). A prompt has
    // at most four parts (`context::SystemParts`): with the top-level breakpoint, that's all 4 a
    // request may have.
    match system.as_slice() {
        [] => {}
        [whole] => body["system"] = (*whole).into(),
        [rest @ .., last] => {
            let mut blocks: Vec<Value> = rest
                .iter()
                .map(|text| {
                    json!({ "type": "text", "text": text, "cache_control": { "type": "ephemeral" } })
                })
                .collect();
            blocks.push(json!({ "type": "text", "text": last }));
            body["system"] = blocks.into();
        }
    }
    if let Some(effort) = options.effort {
        body["output_config"] = json!({ "effort": effort });
    }
    if adaptive_thinking {
        body["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
    }
    if !tools.is_empty() {
        body["tools"] = tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.parameters,
                })
            })
            .collect();
    }
    (body, sent_thinking)
}

fn is_thinking(block: &Value) -> bool {
    matches!(
        block["type"].as_str(),
        Some("thinking" | "redacted_thinking")
    )
}

/// A reply's `content` without its thinking blocks.
pub(crate) fn without_thinking(content: Vec<Value>) -> Vec<Value> {
    content
        .into_iter()
        .filter(|block| !is_thinking(block))
        .collect()
}

/// Another provider's reply as Anthropic blocks: its text, then its tool calls.
fn rebuilt(text: Option<&str>, tool_calls: &[ToolCall]) -> Vec<Value> {
    let text = text
        .filter(|text| !text.is_empty())
        .map(|text| json!({ "type": "text", "text": text }));
    text.into_iter()
        .chain(tool_calls.iter().map(|call| {
            json!({
                "type": "tool_use",
                "id": tool_use_id(&call.id),
                "name": call.name,
                // As for the other providers: arguments that aren't an object go back as `{}`.
                "input": arguments_object(&call.arguments).map_or_else(|| json!({}), Value::Object),
            })
        }))
        .collect()
}

/// A tool call id as Anthropic accepts it (`[A-Za-z0-9_-]+`). Another provider's id that isn't
/// one becomes `id_` and its bytes in hex: the same id maps the same way in the call and in its
/// result, and Claude's own ids pass unchanged.
fn tool_use_id(id: &str) -> String {
    let valid = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    if !id.is_empty() && id.bytes().all(valid) {
        id.to_owned()
    } else {
        let hex: String = id.bytes().map(|b| format!("{b:02x}")).collect();
        format!("id_{hex}")
    }
}

#[derive(Deserialize)]
struct WireMessage {
    model: Option<String>,
    content: Vec<Value>,
    stop_reason: Option<String>,
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireUsage {
    /// Prompt tokens neither read from nor written to the cache.
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    /// Empty when the model's thinking display is omitted (Claude 5.5's default).
    Thinking {
        #[serde(default)]
        thinking: String,
    },
    /// Redacted thinking, and any block type added later: kept in `native`, not read.
    #[serde(other)]
    Other,
}

fn parse_message(body: &[u8], requested_model: &str) -> Result<Completion, ChatError> {
    let message: WireMessage = serde_json::from_slice(body)
        .map_err(|err| ChatError::BadResponse(format!("not a message: {err}")))?;
    message_from(message, requested_model)
}

fn message_from(message: WireMessage, requested_model: &str) -> Result<Completion, ChatError> {
    let bad = |what: String| ChatError::BadResponse(what);
    let mut text = String::new();
    let mut thoughts: Vec<String> = Vec::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    for block in &message.content {
        match WireBlock::deserialize(block).map_err(|err| bad(format!("a content block: {err}")))? {
            WireBlock::Text { text: part } => text.push_str(&part),
            WireBlock::Thinking { thinking } if !thinking.trim().is_empty() => {
                thoughts.push(thinking);
            }
            WireBlock::ToolUse { id, name, input } => {
                if id.is_empty() || name.is_empty() {
                    return Err(bad("a tool call has no id or no name".to_owned()));
                }
                if tool_calls.iter().any(|seen| seen.id == id) {
                    return Err(bad("two tool calls share an id".to_owned()));
                }
                tool_calls.push(ToolCall {
                    id,
                    name,
                    arguments: input.to_string(),
                });
            }
            WireBlock::Thinking { .. } | WireBlock::Other => {}
        }
    }
    let finish_reason = match message.stop_reason.as_deref() {
        Some("end_turn" | "stop_sequence") => FinishReason::Stop,
        Some("tool_use") => FinishReason::ToolCalls,
        Some("max_tokens" | "model_context_window_exceeded") => FinishReason::Length,
        Some("refusal") => FinishReason::ContentFilter,
        _ => FinishReason::Other,
    };
    let usage = message.usage.as_ref();
    let field = |get: fn(&WireUsage) -> Option<u64>| usage.and_then(get);
    let cache_read = field(|u| u.cache_read_input_tokens);
    let cache_write = field(|u| u.cache_creation_input_tokens);
    // Every prompt token, as `Completion` counts them: Anthropic reports the cached and
    // cache-written ones apart from `input_tokens`.
    let prompt = field(|u| u.input_tokens).and_then(|input| {
        input
            .checked_add(cache_read.unwrap_or(0))?
            .checked_add(cache_write.unwrap_or(0))
    });
    Ok(Completion {
        text: Some(text).filter(|text| !text.trim().is_empty()),
        thinking: Some(thoughts.join("\n\n")).filter(|thinking| !thinking.is_empty()),
        tool_calls,
        native: Some(Native::Anthropic(message.content)),
        model: message.model.unwrap_or_else(|| requested_model.to_owned()),
        // Anthropic doesn't report a price; `inference` estimates one.
        cost: None,
        prompt_tokens: tokens(prompt),
        completion_tokens: tokens(field(|u| u.output_tokens)),
        cached_tokens: tokens(cache_read),
        cache_write_tokens: tokens(cache_write),
        finish_reason,
        call_ms: None,
    })
}

#[cfg(test)]
mod tests {
    use axum::http::Method;

    use super::*;
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::chat_completions::{ApiKey, CallOptions, ToolSpec, http_client, ignore_delta};
    use crate::secret::Secret;

    fn endpoint(fake: &FakeEndpoint) -> Endpoint<'_> {
        Endpoint {
            base: &fake.base,
            key: Some(ApiKey {
                slot: KEY_VAR,
                secret: Secret::for_test("sk-ant-test"),
            }),
            headers: Vec::new(),
        }
    }

    async fn call(fake: &FakeEndpoint, messages: &[Message]) -> Result<Completion, ChatError> {
        call_with(fake, CallOptions::default(), messages).await
    }

    /// A system prompt in parts goes as text blocks, each but the last cached at its end, beside
    /// the top-level breakpoint; one in one part goes as one string, as before parts.
    /// A message's files go before its text as image and document blocks, each after a line
    /// naming it.
    #[test]
    fn files_go_as_image_and_document_blocks() {
        let call = Call {
            model: "claude-x",
            options: CallOptions::default(),
            messages: &[crate::files::tests::sample()],
            tools: &[],
            on_delta: &ignore_delta,
        };
        let body = request_body(&call, false, true).0;
        let source = |media_type: &str, data: &str| json!({ "type": "base64", "media_type": media_type, "data": data });
        assert_eq!(
            body["messages"],
            json!([{ "role": "user", "content": [
                { "type": "text", "text": "Attached: a.png" },
                { "type": "image", "source": source("image/png", "cG5n") },
                { "type": "text", "text": "Attached: b.pdf" },
                { "type": "document", "source": source("application/pdf", "cGRm") },
                { "type": "text", "text": "Attached: c.csv\nx,y" },
                { "type": "text", "text": "[d.png: an image this model can't read]" },
                { "type": "text", "text": "What are these?" },
            ] }])
        );
    }

    #[test]
    fn system_parts_are_blocks_cached_at_their_ends() {
        let body = |messages: &[Message]| {
            let call = Call {
                model: "claude-x",
                options: CallOptions::default(),
                messages,
                tools: &[],
                on_delta: &ignore_delta,
            };
            request_body(&call, false, true).0
        };
        let user = Message::User("hi".into());
        let parts = body(&[
            Message::System("Fixed.\n\n".into()),
            Message::System("Yours.\n\n".into()),
            Message::System("Project.\n\n".into()),
            Message::System("Chat.".into()),
            user.clone(),
        ]);
        let cached = |text: &str| json!({ "type": "text", "text": text, "cache_control": { "type": "ephemeral" } });
        assert_eq!(
            parts["system"],
            json!([
                cached("Fixed.\n\n"),
                cached("Yours.\n\n"),
                cached("Project.\n\n"),
                { "type": "text", "text": "Chat." },
            ])
        );
        assert_eq!(parts["cache_control"], json!({ "type": "ephemeral" }));
        let whole = body(&[Message::System("All.".into()), user]);
        assert_eq!(whole["system"], "All.");
    }

    async fn call_with(
        fake: &FakeEndpoint,
        options: CallOptions,
        messages: &[Message],
    ) -> Result<Completion, ChatError> {
        streamed(fake, options, messages, &[], &ignore_delta).await
    }

    async fn streamed(
        fake: &FakeEndpoint,
        options: CallOptions,
        messages: &[Message],
        tools: &[ToolSpec],
        on_delta: OnDelta<'_>,
    ) -> Result<Completion, ChatError> {
        let call = Call {
            model: "claude-x",
            options,
            messages,
            tools,
            on_delta,
        };
        // As for a model without adaptive thinking; `adaptive_thinking_is_asked_for_with_summaries`
        // covers the other kind.
        complete(&http_client(), &endpoint(fake), &call, false).await
    }

    fn reply(content: Value, stop_reason: &str) -> Reply {
        Reply::json(
            200,
            json!({
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "model": "claude-x-20261007",
                "content": content,
                "stop_reason": stop_reason,
                "usage": {
                    "input_tokens": 10,
                    "cache_creation_input_tokens": 200,
                    "cache_read_input_tokens": 3000,
                    "output_tokens": 7,
                },
            }),
        )
    }

    fn done() -> Reply {
        reply(json!([{ "type": "text", "text": "ok" }]), "end_turn")
    }

    fn thinking(text: &str) -> Value {
        json!({ "type": "thinking", "thinking": text, "signature": format!("sig-{text}") })
    }

    fn call_tool(id: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "list_projects".into(),
            arguments: "{}".into(),
        }
    }

    /// A Claude reply that called `id`, with the thinking before it.
    fn claude_called(id: &str, thought: &str) -> Message {
        Message::Assistant {
            text: None,
            tool_calls: vec![call_tool(id)],
            native: Some(Native::Anthropic(vec![
                thinking(thought),
                json!({ "type": "tool_use", "id": id, "name": "list_projects", "input": {} }),
            ])),
        }
    }

    fn result(id: &str) -> Message {
        Message::Tool {
            tool_call_id: id.into(),
            content: "[]".into(),
        }
    }

    #[tokio::test]
    async fn sends_system_tools_cache_control_and_the_key_headers() {
        let fake = FakeEndpoint::start(vec![done()]).await;
        let history = vec![
            Message::System("be brief".into()),
            Message::User("hi".into()),
            // From another provider, with an id Anthropic wouldn't accept and arguments that
            // aren't an object.
            Message::Assistant {
                text: Some("Looking.".into()),
                tool_calls: vec![
                    call_tool("call:1"),
                    ToolCall {
                        id: "call_2".into(),
                        name: "create_project".into(),
                        arguments: "[1]".into(),
                    },
                ],
                native: Some(Native::OpenRouter(vec![
                    json!({ "type": "reasoning.text" }),
                ])),
            },
            result("call:1"),
            result("call_2"),
        ];
        let tools = [ToolSpec {
            name: "list_projects".into(),
            description: "Lists projects.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }];
        let options = CallOptions {
            effort: Some(Effort::Xhigh),
            max_output_tokens: Some(64_000),
            conversation: Some(7),
            native_pdfs: false,
        };
        streamed(&fake, options, &history, &tools, &ignore_delta)
            .await
            .unwrap();

        let seen = fake.seen();
        assert_eq!(
            (&seen[0].method, seen[0].path.as_str()),
            (&Method::POST, "/messages")
        );
        assert_eq!(seen[0].headers["x-api-key"], "sk-ant-test");
        assert_eq!(seen[0].headers["anthropic-version"], VERSION);
        assert_eq!(seen[0].authorization, None);
        let id = "id_63616c6c3a31"; // "call:1" in hex
        assert_eq!(
            seen[0].body,
            json!({
                "model": "claude-x",
                "stream": true,
                "max_tokens": 64_000,
                "system": "be brief",
                "output_config": { "effort": "xhigh" },
                "cache_control": { "type": "ephemeral" },
                "messages": [
                    { "role": "user", "content": [{ "type": "text", "text": "hi" }] },
                    { "role": "assistant", "content": [
                        { "type": "text", "text": "Looking." },
                        { "type": "tool_use", "id": id, "name": "list_projects", "input": {} },
                        { "type": "tool_use", "id": "call_2", "name": "create_project", "input": {} },
                    ] },
                    // Both results in one user message.
                    { "role": "user", "content": [
                        { "type": "tool_result", "tool_use_id": id, "content": "[]" },
                        { "type": "tool_result", "tool_use_id": "call_2", "content": "[]" },
                    ] },
                ],
                "tools": [{
                    "name": "list_projects",
                    "description": "Lists projects.",
                    "input_schema": { "type": "object", "properties": {} },
                }],
            })
        );
    }

    #[tokio::test]
    async fn thinking_goes_back_verbatim_in_every_turn() {
        let fake = FakeEndpoint::start(vec![done()]).await;
        let history = vec![
            Message::User("first".into()),
            claude_called("toolu_a", "old"),
            result("toolu_a"),
            Message::User("second".into()),
            claude_called("toolu_b", "new"),
            result("toolu_b"),
        ];
        call(&fake, &history).await.unwrap();

        let messages = &fake.seen()[0].body["messages"];
        // Each reply goes back exactly as Claude sent it, the earlier turn's too.
        for (i, (id, thought)) in [(1, ("toolu_a", "old")), (3, ("toolu_b", "new"))] {
            assert_eq!(
                messages[i]["content"],
                json!([
                    thinking(thought),
                    { "type": "tool_use", "id": id, "name": "list_projects", "input": {} },
                ])
            );
        }
        // The first tool result and the next user message share one user message.
        assert_eq!(messages[2]["content"][1]["text"], "second");
    }

    #[tokio::test]
    async fn a_stale_thinking_signature_is_retried_once_without_thinking() {
        let stale = || {
            Reply::json(
                400,
                json!({ "type": "error", "error": {
                    "type": "invalid_request_error",
                    "message": "messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation.",
                } }),
            )
        };
        let fake = FakeEndpoint::start(vec![stale(), done(), stale(), stale()]).await;
        let history = vec![
            Message::User("go".into()),
            claude_called("toolu_a", "hm"),
            result("toolu_a"),
        ];
        assert_eq!(
            call_with(
                &fake,
                CallOptions {
                    effort: Some(Effort::Low),
                    max_output_tokens: None,
                    conversation: None,
                    native_pdfs: false,
                },
                &history
            )
            .await
            .unwrap()
            .text
            .as_deref(),
            Some("ok")
        );
        // Only once: a second refusal is the call's error.
        let err = call(&fake, &history).await.unwrap_err();
        assert!(
            matches!(err, ChatError::Refused { status: 400, .. }),
            "{err:?}"
        );

        let seen = fake.seen();
        assert_eq!(seen.len(), 4);
        assert_eq!(seen[0].body["messages"][1]["content"][0], thinking("hm"));
        assert_eq!(
            seen[1].body["messages"][1]["content"],
            json!([{ "type": "tool_use", "id": "toolu_a", "name": "list_projects", "input": {} }])
        );
        // The retry keeps the effort; a call without one sends none.
        assert_eq!(seen[1].body["output_config"], json!({ "effort": "low" }));
        assert_eq!(seen[2].body.get("output_config"), None);
    }

    #[tokio::test]
    async fn adaptive_thinking_is_asked_for_with_summaries() {
        let stale = Reply::json(
            400,
            json!({ "type": "error", "error": {
                "type": "invalid_request_error",
                "message": "Invalid `signature` in `thinking` block",
            } }),
        );
        let fake = FakeEndpoint::start(vec![stale, done(), done()]).await;
        let history = vec![
            Message::User("go".into()),
            claude_called("toolu_a", "hm"),
            result("toolu_a"),
        ];
        for adaptive_thinking in [true, false] {
            let call = Call {
                model: "claude-x",
                options: CallOptions::default(),
                messages: &history,
                tools: &[],
                on_delta: &ignore_delta,
            };
            complete(&http_client(), &endpoint(&fake), &call, adaptive_thinking)
                .await
                .unwrap();
        }

        let seen = fake.seen();
        let asked = json!({ "type": "adaptive", "display": "summarized" });
        // The retry without thinking blocks still asks for thinking.
        assert_eq!(seen[0].body["thinking"], asked);
        assert_eq!(seen[1].body["thinking"], asked);
        assert_eq!(
            seen[1].body["messages"][1]["content"][0]["type"],
            "tool_use"
        );
        assert_eq!(seen[2].body.get("thinking"), None);
    }

    #[tokio::test]
    async fn other_refusals_and_requests_without_thinking_are_not_retried() {
        let refused = |message: &str| {
            Reply::json(
                400,
                json!({ "error": { "type": "invalid_request_error", "message": message } }),
            )
        };
        let fake = FakeEndpoint::start(vec![
            refused("max_tokens: too large"),
            refused("Invalid `signature` in `thinking` block"),
        ])
        .await;
        let with_thinking = vec![
            Message::User("go".into()),
            claude_called("toolu_a", "hm"),
            result("toolu_a"),
        ];
        assert!(call(&fake, &with_thinking).await.is_err());
        // Nothing to strip: retrying would be the same request.
        assert!(call(&fake, &[Message::User("go".into())]).await.is_err());
        assert_eq!(fake.seen().len(), 2);
    }

    #[tokio::test]
    async fn parses_text_tool_calls_usage_and_keeps_the_whole_content() {
        let content = json!([
            thinking("let me look"),
            { "type": "text", "text": "Checking " },
            { "type": "text", "text": "now." },
            { "type": "tool_use", "id": "toolu_1", "name": "create_project", "input": { "name": "X" } },
        ]);
        let fake = FakeEndpoint::start(vec![reply(content.clone(), "tool_use")]).await;
        let got = call(&fake, &[Message::User("hi".into())]).await.unwrap();
        assert_eq!(got.text.as_deref(), Some("Checking now."));
        assert_eq!(got.thinking.as_deref(), Some("let me look"));
        assert_eq!(
            got.tool_calls,
            [ToolCall {
                id: "toolu_1".into(),
                name: "create_project".into(),
                arguments: r#"{"name":"X"}"#.into(),
            }]
        );
        assert_eq!(
            got.native,
            Some(Native::Anthropic(content.as_array().unwrap().clone()))
        );
        assert_eq!(got.model, "claude-x-20261007");
        assert_eq!(got.finish_reason, FinishReason::ToolCalls);
        assert_eq!(got.cost, None);
        // 10 uncached + 200 written to the cache + 3000 read from it.
        assert_eq!(got.prompt_tokens, Some(3_210));
        assert_eq!(
            (
                got.completion_tokens,
                got.cached_tokens,
                got.cache_write_tokens
            ),
            (Some(7), Some(3_000), Some(200))
        );
    }

    #[tokio::test]
    async fn omitted_thinking_is_no_thinking_but_its_block_is_kept() {
        let content = json!([thinking(""), { "type": "text", "text": "hi" }]);
        let fake = FakeEndpoint::start(vec![reply(content.clone(), "end_turn")]).await;
        let got = call(&fake, &[Message::User("hi".into())]).await.unwrap();
        assert_eq!(got.thinking, None);
        assert_eq!(
            got.native,
            Some(Native::Anthropic(content.as_array().unwrap().clone()))
        );
    }

    #[tokio::test]
    async fn stop_reasons_map_to_finish_reasons() {
        let reasons = [
            ("end_turn", FinishReason::Stop),
            ("stop_sequence", FinishReason::Stop),
            ("max_tokens", FinishReason::Length),
            ("model_context_window_exceeded", FinishReason::Length),
            ("refusal", FinishReason::ContentFilter),
            ("pause_turn", FinishReason::Other),
        ];
        let fake = FakeEndpoint::start(
            reasons
                .iter()
                .map(|(reason, _)| reply(json!([{ "type": "text", "text": "x" }]), reason))
                .collect(),
        )
        .await;
        for (reason, expected) in reasons {
            let got = call(&fake, &[Message::User("hi".into())]).await.unwrap();
            assert_eq!(got.finish_reason, expected, "{reason}");
        }
    }

    #[tokio::test]
    async fn errors_map_like_any_model_call_and_name_the_key() {
        let error = |kind: &str, message: &str| json!({ "type": "error", "error": { "type": kind, "message": message } });
        let fake = FakeEndpoint::start(vec![
            Reply::json(401, error("authentication_error", "invalid x-api-key")),
            Reply::json(529, error("overloaded_error", "Overloaded")),
            Reply::json(404, error("not_found_error", "model: claude-nope")),
        ])
        .await;
        let user = [Message::User("hi".into())];
        let rejected = call(&fake, &user).await.unwrap_err();
        assert_eq!(
            rejected.to_string(),
            "Anthropic rejected ANTHROPIC_API_KEY: invalid x-api-key"
        );
        assert_eq!(
            call(&fake, &user).await.unwrap_err(),
            ChatError::Unavailable("Overloaded".into())
        );
        assert_eq!(
            call(&fake, &user).await.unwrap_err(),
            ChatError::Refused {
                status: 404,
                message: "model: claude-nope".into()
            }
        );
    }

    #[tokio::test]
    async fn malformed_replies_are_bad_responses() {
        let tool_use = |id: &str| json!({ "type": "tool_use", "id": id, "name": "n", "input": {} });
        let fake = FakeEndpoint::start(vec![
            Reply::raw(200, b"not json".to_vec()),
            Reply::json(200, json!({ "type": "message" })),
            reply(json!([tool_use("")]), "tool_use"),
            reply(json!([tool_use("a"), tool_use("a")]), "tool_use"),
            reply(json!([{ "type": "text" }]), "end_turn"),
        ])
        .await;
        for _ in 0..5 {
            let err = call(&fake, &[Message::User("hi".into())])
                .await
                .unwrap_err();
            assert!(matches!(err, ChatError::BadResponse(_)), "{err:?}");
        }
    }

    #[test]
    fn tool_ids_anthropic_accepts_pass_and_others_map_one_to_one() {
        assert_eq!(tool_use_id("toolu_01A-b"), "toolu_01A-b");
        assert_eq!(tool_use_id("a:b"), "id_613a62");
        assert_eq!(tool_use_id(""), "id_");
        assert_ne!(tool_use_id("a:b"), tool_use_id("a.b"));
    }

    #[tokio::test]
    async fn lists_every_page_of_models() {
        let model = |id: &str| json!({ "type": "model", "id": id, "display_name": id.to_uppercase(), "max_input_tokens": 200_000, "max_tokens": 64_000 });
        let supported = |yes: bool| json!({ "supported": yes });
        let mut with_efforts = model("claude-a");
        with_efforts["capabilities"] = json!({
            "thinking": { "supported": true, "types": { "adaptive": supported(true) } },
            "effort": {
                "supported": true,
                "low": supported(true), "medium": supported(true), "high": supported(true),
                "xhigh": supported(false), "max": supported(true), "ultra": supported(true),
            },
        });
        let fake = FakeEndpoint::start(vec![
            Reply::json(
                200,
                json!({ "data": [with_efforts], "has_more": true, "first_id": "claude-a", "last_id": "claude-a" }),
            ),
            Reply::json(
                200,
                json!({ "data": [{ "type": "model", "id": "claude-b" }], "has_more": false, "last_id": "claude-b" }),
            ),
            Reply::json(401, json!({ "error": { "message": "invalid x-api-key" } })),
        ])
        .await;
        let endpoint = endpoint(&fake);
        let models = list_models(&http_client(), &endpoint).await.unwrap();
        assert_eq!(
            models,
            [
                ListedModel {
                    id: "claude-a".into(),
                    name: Some("CLAUDE-A".into()),
                    context_length: Some(200_000),
                    max_output_tokens: Some(64_000),
                    // Unsupported and unknown levels are left out.
                    efforts: vec![Effort::Max, Effort::High, Effort::Medium, Effort::Low],
                    adaptive_thinking: true,
                },
                ListedModel {
                    id: "claude-b".into(),
                    name: None,
                    context_length: None,
                    max_output_tokens: None,
                    efforts: vec![],
                    adaptive_thinking: false,
                },
            ]
        );
        assert!(matches!(
            list_models(&http_client(), &endpoint).await.unwrap_err(),
            ChatError::Rejected {
                key: Some(KEY_VAR),
                ..
            }
        ));

        let seen = fake.seen();
        assert_eq!(seen[0].method, Method::GET);
        assert_eq!(seen[0].path, "/models?limit=1000");
        assert_eq!(seen[1].path, "/models?limit=1000&after_id=claude-a");
        assert_eq!(seen[1].headers["x-api-key"], "sk-ant-test");
    }

    fn block_start(index: u64, block: Value) -> Value {
        json!({ "type": "content_block_start", "index": index, "content_block": block })
    }

    fn block_delta(index: u64, delta: Value) -> Value {
        json!({ "type": "content_block_delta", "index": index, "delta": delta })
    }

    fn block_stop(index: u64) -> Value {
        json!({ "type": "content_block_stop", "index": index })
    }

    fn message_start() -> Value {
        json!({ "type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-x-20261007",
            "content": [], "stop_reason": null,
            "usage": { "input_tokens": 10, "cache_creation_input_tokens": 200,
                       "cache_read_input_tokens": 3000, "output_tokens": 1 },
        } })
    }

    #[tokio::test]
    async fn a_streamed_message_is_the_message_it_would_have_been_whole() {
        let stream = Reply::sse(&[
            message_start(),
            json!({ "type": "ping" }),
            block_start(
                0,
                json!({ "type": "thinking", "thinking": "", "signature": "" }),
            ),
            block_delta(0, json!({ "type": "thinking_delta", "thinking": "Hmm, " })),
            block_delta(0, json!({ "type": "thinking_delta", "thinking": "two." })),
            block_delta(
                0,
                json!({ "type": "signature_delta", "signature": "sig-Hmm, two." }),
            ),
            block_stop(0),
            block_start(1, json!({ "type": "text", "text": "" })),
            block_delta(1, json!({ "type": "text_delta", "text": "Check" })),
            block_delta(1, json!({ "type": "text_delta", "text": "ing." })),
            block_stop(1),
            block_start(
                2,
                json!({ "type": "tool_use", "id": "toolu_1", "name": "list_projects", "input": {} }),
            ),
            block_delta(2, json!({ "type": "input_json_delta", "partial_json": "" })),
            block_delta(
                2,
                json!({ "type": "input_json_delta", "partial_json": "{\"a\":" }),
            ),
            block_delta(
                2,
                json!({ "type": "input_json_delta", "partial_json": "1}" }),
            ),
            block_stop(2),
            block_start(
                3,
                json!({ "type": "tool_use", "id": "toolu_2", "name": "get_budget", "input": {} }),
            ),
            block_stop(3),
            block_start(
                4,
                json!({ "type": "thinking", "thinking": "", "signature": "" }),
            ),
            block_delta(4, json!({ "type": "thinking_delta", "thinking": "More." })),
            block_stop(4),
            json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use", "stop_sequence": null },
                    "usage": { "output_tokens": 7 } }),
            json!({ "type": "message_stop" }),
        ]);
        let whole = reply(
            json!([
                thinking("Hmm, two."),
                { "type": "text", "text": "Checking." },
                { "type": "tool_use", "id": "toolu_1", "name": "list_projects", "input": { "a": 1 } },
                { "type": "tool_use", "id": "toolu_2", "name": "get_budget", "input": {} },
                { "type": "thinking", "thinking": "More.", "signature": "" },
            ]),
            "tool_use",
        );
        let fake = FakeEndpoint::start(vec![stream, whole]).await;
        let deltas = std::sync::Mutex::new(Vec::new());
        let on_delta = |delta: Delta<'_>| deltas.lock().unwrap().push(format!("{delta:?}"));
        let user = [Message::User("hi".into())];
        let streamed = streamed(&fake, CallOptions::default(), &user, &[], &on_delta)
            .await
            .unwrap();
        let in_one_piece = call(&fake, &user).await.unwrap();

        assert_eq!(streamed, in_one_piece);
        assert_eq!(streamed.thinking.as_deref(), Some("Hmm, two.\n\nMore."));
        assert_eq!(streamed.tool_calls[0].arguments, r#"{"a":1}"#);
        // Input and cache counts come from `message_start`, output from `message_delta`.
        assert_eq!(
            (streamed.prompt_tokens, streamed.completion_tokens),
            (Some(3210), Some(7))
        );
        assert_eq!(
            deltas.into_inner().unwrap(),
            [
                "Prompt { tokens: 3210, cached: 3000, written: 200 }",
                r#"Thinking("Hmm, ")"#,
                r#"Thinking("two.")"#,
                r#"Text("Check")"#,
                r#"Text("ing.")"#,
                r#"Thinking("\n\n")"#,
                r#"Thinking("More.")"#,
            ]
        );
    }

    #[tokio::test]
    async fn a_stream_that_errors_or_ends_early_is_no_reply() {
        let fake = FakeEndpoint::start(vec![
            Reply::sse(&[
                message_start(),
                json!({ "type": "error", "error": { "type": "overloaded_error", "message": "Overloaded" } }),
            ]),
            Reply::sse(&[
                message_start(),
                block_start(0, json!({ "type": "text", "text": "" })),
                block_delta(0, json!({ "type": "text_delta", "text": "Hal" })),
            ]),
            Reply::sse(&[
                message_start(),
                block_start(0, json!({ "type": "tool_use", "id": "t", "name": "x", "input": {} })),
                block_delta(0, json!({ "type": "input_json_delta", "partial_json": "{\"a\"" })),
                block_stop(0),
            ]),
            Reply::sse(&[message_start(), block_start(1, json!({ "type": "text", "text": "" }))]),
        ])
        .await;
        let user = [Message::User("hi".into())];
        assert_eq!(
            call(&fake, &user).await.unwrap_err(),
            ChatError::Unavailable("Overloaded".into())
        );
        assert_eq!(
            call(&fake, &user).await.unwrap_err(),
            ChatError::BadResponse("the stream ended before the message did".into())
        );
        assert_eq!(
            call(&fake, &user).await.unwrap_err(),
            ChatError::BadResponse("a tool call's streamed input isn't JSON".into())
        );
        assert_eq!(
            call(&fake, &user).await.unwrap_err(),
            ChatError::BadResponse("content blocks arrived out of order".into())
        );
        assert_eq!(fake.seen()[0].body["stream"], true);
    }
}
