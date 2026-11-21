//! Client for OpenAI's Responses API (`POST /v1/responses`), over plain HTTP. It speaks
//! `chat_completions`' `Message`, `Call`, `Completion` and `ChatError`, so a session can move
//! between providers in the middle of a conversation. OpenAI's chat completions refuse function
//! tools while a current reasoning model thinks; on this API its models do both.
//!
//! Streaming. Text and summary deltas go to `Call::on_delta` as they arrive; the stream's last
//! event carries the whole response, as a call without streaming returns it, and that is what is
//! parsed and kept.
//!
//! State. Nothing is kept at OpenAI (`store: false`): every call sends the whole conversation, and
//! each reasoning item comes back with its reasoning encrypted. Every OpenAI reply's whole `output`
//! is kept as `Native::OpenAi` and sent back as it came, in every later call, so the model keeps
//! its reasoning across tool calls (and across turns, on models that use earlier turns'), and each
//! message keeps its `phase` (whether it was a preamble or an answer). Reasoning the API can no
//! longer use (from another model family, or after the history before it changed) is dropped by
//! the API, not refused. Replies from other providers are rebuilt as an assistant message and
//! `function_call` items.
//!
//! Summaries. The reasoning itself stays encrypted; what a reply shows as its thinking is the
//! reasoning summary every call asks for (a model that doesn't reason accepts the request and
//! gives none). OpenAI refuses it when the organization isn't verified; that refusal comes before
//! the model runs, so the call is sent once more without asking for summaries.

use std::time::Duration;

use reqwest::{Client, header};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::chat_completions::{
    self, Answer, Call, CallOptions, ChatError, Completion, Delta, Endpoint, FinishReason, Message,
    Native, OnDelta, ToolCall, ToolSpec, arguments_object, conversation_key, error_message, tokens,
    truncate_chars,
};
use crate::files::{self, Part};

/// Sends the call's model the conversation and returns its reply, streaming it to
/// `call.on_delta`. One attempt, plus one more without summaries if OpenAI refused to give them
/// (see the module comment); that refusal comes before any output, so nothing is billed twice.
/// No `tools` field is sent when the call offers none, and no thinking level without
/// `options.effort` (the model's default applies).
pub async fn complete(
    http: &Client,
    endpoint: &Endpoint<'_>,
    call: &Call<'_>,
) -> Result<Completion, ChatError> {
    let body = |summaries| {
        request_body(
            call.model,
            call.options,
            call.messages,
            call.tools,
            summaries,
        )
    };
    let timeout = call.options.timeout();
    let mut assembly = Assembly::default();
    let (mut status, mut answer) = post(
        http,
        endpoint,
        &body(true),
        timeout,
        &mut assembly,
        call.on_delta,
    )
    .await?;
    if let Answer::Whole { body: bytes, .. } = &answer
        && refuses_summaries(status, bytes)
    {
        tracing::warn!(
            refusal = %endpoint.redact_text(error_message(bytes)),
            "OpenAI refused reasoning summaries; sending the call without them"
        );
        assembly = Assembly::default();
        (status, answer) = post(
            http,
            endpoint,
            &body(false),
            timeout,
            &mut assembly,
            call.on_delta,
        )
        .await?;
    }
    chat_completions::finish_answer(
        status,
        answer,
        endpoint.slot(),
        || assembly.finish(call.model),
        |body| parse_response(body, call.model),
    )
}

async fn post(
    http: &Client,
    endpoint: &Endpoint<'_>,
    body: &Value,
    timeout: Duration,
    assembly: &mut Assembly,
    on_delta: OnDelta<'_>,
) -> Result<(u16, Answer), ChatError> {
    let request = http
        .post(endpoint.url("responses"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    chat_completions::send_streaming(endpoint.bearer(request)?, timeout, |event| {
        assembly.add(&event.data, on_delta)
    })
    .await
}

/// A streamed response so far: the text and summary deltas are shown as they come, and the last
/// event's `response` is the reply.
#[derive(Default)]
struct Assembly {
    response: Option<Value>,
    /// Where the last text and summary deltas came from: a delta from another item or summary
    /// part starts after a gap, as `Completion` joins them.
    text_from: Option<u64>,
    summary_from: Option<(u64, u64)>,
}

impl Assembly {
    fn add(&mut self, data: &str, on_delta: OnDelta<'_>) -> Result<(), ChatError> {
        let event: Value = serde_json::from_str(data)
            .map_err(|_| ChatError::BadResponse("a stream event isn't JSON".into()))?;
        let delta = event["delta"].as_str().unwrap_or_default();
        match event["type"].as_str() {
            Some("response.output_text.delta" | "response.refusal.delta") if !delta.is_empty() => {
                let from = event["output_index"].as_u64();
                if self.text_from.is_some() && self.text_from != from {
                    on_delta(Delta::Text("\n\n"));
                }
                self.text_from = from;
                on_delta(Delta::Text(delta));
            }
            Some("response.reasoning_summary_text.delta") if !delta.is_empty() => {
                let from = event["output_index"]
                    .as_u64()
                    .zip(event["summary_index"].as_u64());
                if self.summary_from.is_some() && self.summary_from != from {
                    on_delta(Delta::Thinking("\n\n"));
                }
                self.summary_from = from;
                on_delta(Delta::Thinking(delta));
            }
            Some("response.completed" | "response.incomplete" | "response.failed") => {
                self.response = Some(event["response"].clone());
            }
            Some("error") => {
                let message = event["message"].as_str().unwrap_or("no message");
                return Err(ChatError::Unavailable(truncate_chars(message)));
            }
            _ => {}
        }
        Ok(())
    }

    /// The reply: the response the stream ended with. One that ended before it is a
    /// `BadResponse`.
    fn finish(self, requested_model: &str) -> Result<Completion, ChatError> {
        let response = self.response.ok_or_else(|| {
            ChatError::BadResponse("the stream ended before the response did".into())
        })?;
        let response: WireResponse = serde_json::from_value(response)
            .map_err(|err| ChatError::BadResponse(format!("not a response: {err}")))?;
        response_from(response, requested_model)
    }
}

/// Whether OpenAI refused the request's `reasoning.summary`: a 400 that names it as the
/// parameter at fault.
fn refuses_summaries(status: u16, body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Body {
        error: Error,
    }
    #[derive(Deserialize)]
    struct Error {
        param: Option<String>,
    }
    status == 400
        && serde_json::from_slice::<Body>(body)
            .is_ok_and(|body| body.error.param.as_deref() == Some("reasoning.summary"))
}

/// The request body. `summaries` asks for reasoning summaries (see the module comment).
pub(crate) fn request_body(
    model: &str,
    options: CallOptions,
    messages: &[Message],
    tools: &[ToolSpec],
    summaries: bool,
) -> Value {
    let mut system: Vec<&str> = Vec::new();
    let mut input: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            Message::System(text) => system.push(text),
            Message::User(user) if user.files.is_empty() => {
                input.push(json!({ "role": "user", "content": user.text }));
            }
            Message::User(user) => {
                let content: Vec<Value> = files::parts(user)
                    .into_iter()
                    .map(|part| match part {
                        Part::Text(text) => json!({ "type": "input_text", "text": text }),
                        Part::Image { media_type, data } => json!({
                            "type": "input_image",
                            "image_url": files::data_url(media_type, &data),
                        }),
                        Part::Pdf { name, data } => json!({
                            "type": "input_file",
                            "filename": name,
                            "file_data": files::data_url("application/pdf", &data),
                        }),
                    })
                    .collect();
                input.push(json!({ "role": "user", "content": content }));
            }
            Message::Assistant {
                native: Some(Native::OpenAi(output)),
                ..
            } => input.extend(replayed(output)),
            Message::Assistant {
                text, tool_calls, ..
            } => {
                if let Some(text) = text.as_deref().filter(|text| !text.is_empty()) {
                    input.push(json!({ "role": "assistant", "content": text }));
                }
                input.extend(tool_calls.iter().map(|call| {
                    json!({
                        "type": "function_call",
                        "call_id": call.id,
                        "name": call.name,
                        "arguments": object_or_empty(&call.arguments),
                    })
                }));
            }
            Message::Tool {
                tool_call_id,
                content,
            } => input.push(json!({
                "type": "function_call_output",
                "call_id": tool_call_id,
                "output": content,
            })),
        }
    }

    // The system prompt leads `input` as a developer message, not the `instructions` field: from
    // GPT-6.2 on, OpenAI appends `instructions` after `input` and bills them uncached on every call.
    // Its parts (`Message::System`) are joined as they are: OpenAI caches by prefix on its own.
    if !system.is_empty() {
        input.insert(
            0,
            json!({ "role": "developer", "content": system.concat() }),
        );
    }

    let mut body = json!({
        "model": model,
        "input": input,
        // Nothing kept at OpenAI; reasoning comes back encrypted instead (see the module comment).
        "store": false,
        "stream": true,
        "max_output_tokens": options.output_limit(),
    });
    // Caching is automatic; the key routes a conversation's calls to where its prefix is cached.
    if let Some(id) = options.conversation {
        body["prompt_cache_key"] = conversation_key(id).into();
    }
    if summaries {
        // The most detailed summary the model has.
        body["reasoning"] = json!({ "summary": "auto" });
    }
    if let Some(effort) = options.effort {
        body["reasoning"]["effort"] = json!(effort);
    }
    if !tools.is_empty() {
        body["tools"] = tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                    // Left out, strict mode applies wherever the schema allows it, and the model
                    // then sends null for optional parameters, which the tools refuse.
                    "strict": false,
                })
            })
            .collect();
    }
    body
}

/// An OpenAI reply's output as it goes back: as it came, with two exceptions. A function call's
/// arguments that aren't a JSON object go back as `{}`, as on the other wires. Reasoning items at
/// the end (a reply cut off while thinking) are left out: the API refuses a reasoning item without
/// the item that followed it.
fn replayed(output: &[Value]) -> impl Iterator<Item = Value> {
    let end = output
        .iter()
        .rposition(|item| item["type"] != "reasoning")
        .map_or(0, |last| last + 1);
    output[..end].iter().map(|item| {
        let mut item = item.clone();
        if item["type"] == "function_call"
            && let Some(arguments) = item["arguments"].as_str()
            && arguments_object(arguments).is_none()
        {
            item["arguments"] = "{}".into();
        }
        item
    })
}

fn object_or_empty(arguments: &str) -> &str {
    match arguments_object(arguments) {
        Some(_) => arguments,
        None => "{}",
    }
}

#[derive(Deserialize)]
struct WireResponse {
    model: Option<String>,
    status: Option<String>,
    #[serde(default)]
    output: Vec<Value>,
    incomplete_details: Option<WireIncomplete>,
    /// Set (not null) when the response failed; its message is read by `error_message`.
    error: Option<Value>,
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireIncomplete {
    reason: Option<String>,
}

#[derive(Deserialize)]
struct WireUsage {
    /// Every prompt token, cached ones included.
    input_tokens: Option<u64>,
    /// Reasoning tokens included.
    output_tokens: Option<u64>,
    input_tokens_details: Option<WireInputDetails>,
}

#[derive(Deserialize)]
struct WireInputDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireItem {
    Message {
        #[serde(default)]
        content: Vec<WirePart>,
    },
    FunctionCall {
        call_id: String,
        name: String,
        arguments: String,
    },
    /// Its summary is empty when none was given (see the module comment).
    Reasoning {
        #[serde(default)]
        summary: Vec<WireSummary>,
    },
    /// Any item type added later: kept in `native`, not read.
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WirePart {
    OutputText {
        text: String,
    },
    /// Why the model won't answer: shown as its reply.
    Refusal {
        refusal: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct WireSummary {
    #[serde(default)]
    text: String,
}

fn parse_response(body: &[u8], requested_model: &str) -> Result<Completion, ChatError> {
    let response: WireResponse = serde_json::from_slice(body)
        .map_err(|err| ChatError::BadResponse(format!("not a response: {err}")))?;
    response_from(response, requested_model)
}

fn response_from(response: WireResponse, requested_model: &str) -> Result<Completion, ChatError> {
    let bad = |what: String| ChatError::BadResponse(what);
    if let Some(error) = &response.error {
        let message = error["message"].as_str().unwrap_or("no message");
        return Err(ChatError::Unavailable(truncate_chars(message)));
    }
    if response.status.as_deref() == Some("failed") {
        return Err(ChatError::Unavailable(
            "the model failed without saying why".into(),
        ));
    }

    let mut texts: Vec<String> = Vec::new();
    let mut thoughts: Vec<String> = Vec::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    for item in &response.output {
        match WireItem::deserialize(item).map_err(|err| bad(format!("an output item: {err}")))? {
            WireItem::Message { content } => texts.push(
                content
                    .into_iter()
                    .filter_map(|part| match part {
                        WirePart::OutputText { text } => Some(text),
                        WirePart::Refusal { refusal } => Some(refusal),
                        WirePart::Other => None,
                    })
                    .collect(),
            ),
            WireItem::FunctionCall {
                call_id,
                name,
                arguments,
            } => {
                if call_id.is_empty() || name.is_empty() {
                    return Err(bad("a tool call has no id or no name".to_owned()));
                }
                if tool_calls.iter().any(|seen| seen.id == call_id) {
                    return Err(bad("two tool calls share an id".to_owned()));
                }
                tool_calls.push(ToolCall {
                    id: call_id,
                    name,
                    arguments,
                });
            }
            WireItem::Reasoning { summary } => thoughts.extend(
                summary
                    .into_iter()
                    .map(|part| part.text)
                    .filter(|text| !text.trim().is_empty()),
            ),
            WireItem::Other => {}
        }
    }
    let reason = response
        .incomplete_details
        .and_then(|details| details.reason);
    let finish_reason = match (response.status.as_deref(), reason.as_deref()) {
        (Some("completed"), _) if !tool_calls.is_empty() => FinishReason::ToolCalls,
        (Some("completed"), _) => FinishReason::Stop,
        (Some("incomplete"), Some("max_output_tokens")) => FinishReason::Length,
        (Some("incomplete"), Some("content_filter")) => FinishReason::ContentFilter,
        _ => FinishReason::Other,
    };
    let text = texts
        .into_iter()
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let usage = response.usage.as_ref();
    let details = usage.and_then(|usage| usage.input_tokens_details.as_ref());
    Ok(Completion {
        text: Some(text).filter(|text| !text.is_empty()),
        thinking: Some(thoughts.join("\n\n")).filter(|thinking| !thinking.is_empty()),
        tool_calls,
        native: Some(Native::OpenAi(response.output)),
        model: response.model.unwrap_or_else(|| requested_model.to_owned()),
        // OpenAI doesn't report a price; `inference` estimates one.
        cost: None,
        prompt_tokens: tokens(usage.and_then(|usage| usage.input_tokens)),
        completion_tokens: tokens(usage.and_then(|usage| usage.output_tokens)),
        cached_tokens: tokens(details.and_then(|details| details.cached_tokens)),
        cache_write_tokens: tokens(details.and_then(|details| details.cache_write_tokens)),
        finish_reason,
        call_ms: None,
    })
}

#[cfg(test)]
mod tests {
    use axum::http::Method;

    use super::*;
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::chat_completions::{ApiKey, Effort, http_client, ignore_delta};
    use crate::secret::Secret;

    const KEY_VAR: &str = "OPENAI_API_KEY";

    fn endpoint(fake: &FakeEndpoint) -> Endpoint<'_> {
        Endpoint {
            base: &fake.base,
            key: Some(ApiKey {
                slot: KEY_VAR,
                secret: Secret::for_test("sk-oai-test"),
            }),
            headers: Vec::new(),
        }
    }

    async fn call_with(
        fake: &FakeEndpoint,
        options: CallOptions,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<Completion, ChatError> {
        streamed(fake, options, messages, tools, &ignore_delta).await
    }

    async fn streamed(
        fake: &FakeEndpoint,
        options: CallOptions,
        messages: &[Message],
        tools: &[ToolSpec],
        on_delta: OnDelta<'_>,
    ) -> Result<Completion, ChatError> {
        let call = Call {
            model: "gpt-x",
            options,
            messages,
            tools,
            on_delta,
        };
        complete(&http_client(), &endpoint(fake), &call).await
    }

    async fn call(fake: &FakeEndpoint, messages: &[Message]) -> Result<Completion, ChatError> {
        call_with(fake, CallOptions::default(), messages, &[]).await
    }

    /// Thinking level `effort` and the default limit.
    fn at(effort: Effort) -> CallOptions {
        CallOptions {
            effort: Some(effort),
            max_output_tokens: None,
            conversation: None,
            native_pdfs: false,
        }
    }

    fn user(text: &str) -> Message {
        Message::User(text.into())
    }

    /// A Responses API reply with `output`, as OpenAI sends it.
    fn response(status: &str, output: Value, incomplete: Option<&str>) -> Value {
        json!({
            "id": "resp_1",
            "object": "response",
            "created_at": 1_763_000_000,
            "status": status,
            "error": null,
            "incomplete_details": incomplete.map(|reason| json!({ "reason": reason })),
            "model": "gpt-x-2026-01-01",
            "output": output,
            "usage": {
                "input_tokens": 1200,
                "input_tokens_details": { "cached_tokens": 1000 },
                "output_tokens": 90,
                "output_tokens_details": { "reasoning_tokens": 64 },
                "total_tokens": 1290,
            },
        })
    }

    fn reply(output: Value) -> Reply {
        Reply::json(200, response("completed", output, None))
    }

    fn done() -> Reply {
        reply(json!([message("msg_1", "ok", "final_answer")]))
    }

    fn reasoning(id: &str) -> Value {
        json!({ "id": id, "type": "reasoning", "summary": [], "encrypted_content": format!("enc-{id}") })
    }

    fn message(id: &str, text: &str, phase: &str) -> Value {
        json!({
            "id": id, "type": "message", "status": "completed", "role": "assistant", "phase": phase,
            "content": [{ "type": "output_text", "text": text, "annotations": [] }],
        })
    }

    fn function_call(id: &str, call_id: &str, arguments: &str) -> Value {
        json!({
            "id": id, "type": "function_call", "status": "completed",
            "call_id": call_id, "name": "list_projects", "arguments": arguments,
        })
    }

    /// An OpenAI reply as the history holds it: its output, and what was read from it.
    fn openai_reply(output: Vec<Value>, tool_calls: Vec<ToolCall>) -> Message {
        Message::Assistant {
            text: None,
            tool_calls,
            native: Some(Native::OpenAi(output)),
        }
    }

    fn call_tool(id: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "list_projects".into(),
            arguments: arguments.into(),
        }
    }

    fn result(id: &str) -> Message {
        Message::Tool {
            tool_call_id: id.into(),
            content: "[]".into(),
        }
    }

    /// A message's files go before its text as input parts, each after a line naming it.
    #[test]
    fn files_go_as_input_parts() {
        let messages = [crate::files::tests::sample()];
        let body = request_body("gpt-x", CallOptions::default(), &messages, &[], false);
        assert_eq!(
            body["input"],
            json!([{ "role": "user", "content": [
                { "type": "input_text", "text": "Attached: a.png" },
                { "type": "input_image", "image_url": "data:image/png;base64,cG5n" },
                { "type": "input_text", "text": "Attached: b.pdf" },
                { "type": "input_file", "filename": "b.pdf",
                  "file_data": "data:application/pdf;base64,cGRm" },
                { "type": "input_text", "text": "Attached: c.csv\nx,y" },
                { "type": "input_text", "text": "[d.png: an image this model can't read]" },
                { "type": "input_text", "text": "What are these?" },
            ] }])
        );
    }

    /// A system prompt in parts is one developer message, the parts joined as they are.
    #[test]
    fn system_parts_are_one_developer_message() {
        let messages = [
            Message::System("Fixed.\n\n".into()),
            Message::System("Yours.\n\n".into()),
            Message::System("Chat.".into()),
            Message::User("hi".into()),
        ];
        let body = request_body("gpt-x", CallOptions::default(), &messages, &[], false);
        assert_eq!(
            body["input"],
            json!([
                { "role": "developer", "content": "Fixed.\n\nYours.\n\nChat." },
                { "role": "user", "content": "hi" },
            ])
        );
    }

    #[tokio::test]
    async fn sends_a_leading_developer_message_flat_tools_and_the_bearer_key() {
        let fake = FakeEndpoint::start(vec![done()]).await;
        let history = vec![
            Message::System("be brief".into()),
            user("hi"),
            openai_reply(
                vec![reasoning("rs_1"), function_call("fc_1", "call_1", "{}")],
                vec![call_tool("call_1", "{}")],
            ),
            result("call_1"),
            // From another provider: rebuilt, without ids, arguments that aren't an object as `{}`.
            Message::Assistant {
                text: Some("Looking.".into()),
                tool_calls: vec![call_tool("toolu_1", "[1]")],
                native: Some(Native::Anthropic(vec![json!({ "type": "thinking" })])),
            },
            result("toolu_1"),
        ];
        let tools = [ToolSpec {
            name: "list_projects".into(),
            description: "Lists projects.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }];
        let options = CallOptions {
            effort: Some(Effort::Low),
            max_output_tokens: Some(16_384),
            conversation: Some(7),
            native_pdfs: false,
        };
        call_with(&fake, options, &history, &tools).await.unwrap();

        let seen = fake.seen();
        assert_eq!(
            (&seen[0].method, seen[0].path.as_str()),
            (&Method::POST, "/responses")
        );
        assert_eq!(seen[0].authorization.as_deref(), Some("Bearer sk-oai-test"));
        assert_eq!(
            seen[0].body,
            json!({
                "model": "gpt-x",
                "store": false,
                "stream": true,
                "max_output_tokens": 16_384,
                "prompt_cache_key": "director-session-7",
                "reasoning": { "summary": "auto", "effort": "low" },
                "input": [
                    { "role": "developer", "content": "be brief" },
                    { "role": "user", "content": "hi" },
                    reasoning("rs_1"),
                    function_call("fc_1", "call_1", "{}"),
                    { "type": "function_call_output", "call_id": "call_1", "output": "[]" },
                    { "role": "assistant", "content": "Looking." },
                    { "type": "function_call", "call_id": "toolu_1", "name": "list_projects", "arguments": "{}" },
                    { "type": "function_call_output", "call_id": "toolu_1", "output": "[]" },
                ],
                "tools": [{
                    "type": "function",
                    "name": "list_projects",
                    "description": "Lists projects.",
                    "parameters": { "type": "object", "properties": {} },
                    "strict": false,
                }],
            })
        );
    }

    #[tokio::test]
    async fn without_a_level_tools_or_system_prompt_only_summaries_are_asked_for() {
        let fake = FakeEndpoint::start(vec![done()]).await;
        call(&fake, &[user("hi")]).await.unwrap();
        let body = &fake.seen()[0].body;
        assert_eq!(body["reasoning"], json!({ "summary": "auto" }));
        for field in ["tools", "instructions"] {
            assert_eq!(body.get(field), None, "{field}");
        }
    }

    #[tokio::test]
    async fn a_refused_summary_is_asked_for_once_and_the_call_sent_again_without_it() {
        let refused = |param: &str, message: &str| {
            Reply::json(
                400,
                json!({ "error": {
                    "message": message, "type": "invalid_request_error",
                    "param": param, "code": "unsupported_value",
                } }),
            )
        };
        let unverified = || {
            refused(
                "reasoning.summary",
                "Your organization must be verified to generate reasoning summaries.",
            )
        };
        let fake = FakeEndpoint::start(vec![
            unverified(),
            done(),
            unverified(),
            unverified(),
            refused("reasoning.effort", "Unsupported value: 'reasoning.effort'."),
        ])
        .await;
        let hi = [user("hi")];
        let got = call_with(&fake, at(Effort::High), &hi, &[]).await.unwrap();
        assert_eq!(got.text.as_deref(), Some("ok"));
        // Only once: a second refusal is the call's error.
        assert_eq!(
            call(&fake, &hi).await.unwrap_err(),
            ChatError::Refused {
                status: 400,
                message: "Your organization must be verified to generate reasoning summaries."
                    .into()
            }
        );
        // Another parameter's refusal is not about summaries: not sent again.
        assert!(matches!(
            call_with(&fake, at(Effort::Max), &hi, &[]).await,
            Err(ChatError::Refused { status: 400, .. })
        ));

        let seen = fake.seen();
        assert_eq!(seen.len(), 5);
        assert_eq!(
            seen[0].body["reasoning"],
            json!({ "summary": "auto", "effort": "high" })
        );
        // The second try keeps the level and drops only the summary.
        assert_eq!(seen[1].body["reasoning"], json!({ "effort": "high" }));
        assert_eq!(seen[3].body.get("reasoning"), None);
    }

    #[tokio::test]
    async fn openai_output_goes_back_as_it_came_in_every_turn() {
        let fake = FakeEndpoint::start(vec![done()]).await;
        let history = vec![
            user("first"),
            openai_reply(
                vec![reasoning("rs_a"), message("msg_a", "one", "final_answer")],
                vec![],
            ),
            user("second"),
            openai_reply(
                vec![
                    reasoning("rs_b"),
                    message("msg_b", "Checking.", "commentary"),
                    function_call("fc_b", "call_b", "{\"name\":"),
                ],
                vec![call_tool("call_b", "{\"name\":")],
            ),
            result("call_b"),
            // Cut off while thinking again: the trailing reasoning has nothing after it.
            openai_reply(
                vec![
                    reasoning("rs_c"),
                    message("msg_c", "partial", "final_answer"),
                    reasoning("rs_d"),
                ],
                vec![],
            ),
        ];
        call(&fake, &history).await.unwrap();

        let input = fake.seen()[0].body["input"].clone();
        assert_eq!(
            input,
            json!([
                { "role": "user", "content": "first" },
                // An earlier turn keeps its reasoning, ids and phase.
                reasoning("rs_a"),
                message("msg_a", "one", "final_answer"),
                { "role": "user", "content": "second" },
                reasoning("rs_b"),
                message("msg_b", "Checking.", "commentary"),
                // Arguments that aren't a JSON object go back as `{}`.
                function_call("fc_b", "call_b", "{}"),
                { "type": "function_call_output", "call_id": "call_b", "output": "[]" },
                reasoning("rs_c"),
                message("msg_c", "partial", "final_answer"),
            ])
        );
    }

    #[tokio::test]
    async fn parses_text_calls_summaries_usage_and_keeps_the_whole_output() {
        let output = json!([
            {
                "id": "rs_1", "type": "reasoning", "encrypted_content": "enc",
                "summary": [
                    { "type": "summary_text", "text": "Need the list." },
                    { "type": "summary_text", "text": " " },
                ],
            },
            message("msg_1", "Checking ", "commentary"),
            {
                "id": "msg_2", "type": "message", "role": "assistant", "status": "completed",
                "content": [
                    { "type": "output_text", "text": "now", "annotations": [] },
                    { "type": "output_text", "text": ".", "annotations": [] },
                ],
            },
            function_call("fc_1", "call_1", "{\"name\":\"X\"}"),
            { "id": "ws_1", "type": "web_search_call", "status": "completed" },
        ]);
        let fake = FakeEndpoint::start(vec![reply(output.clone())]).await;
        let got = call(&fake, &[user("hi")]).await.unwrap();
        // One message's parts run together; separate messages are paragraphs.
        assert_eq!(got.text.as_deref(), Some("Checking \n\nnow."));
        assert_eq!(got.thinking.as_deref(), Some("Need the list."));
        assert_eq!(got.tool_calls, [call_tool("call_1", r#"{"name":"X"}"#)]);
        assert_eq!(
            got.native,
            Some(Native::OpenAi(output.as_array().unwrap().clone()))
        );
        assert_eq!(got.model, "gpt-x-2026-01-01");
        assert_eq!(got.finish_reason, FinishReason::ToolCalls);
        assert_eq!(got.cost, None);
        assert_eq!(
            (
                got.prompt_tokens,
                got.completion_tokens,
                got.cached_tokens,
                got.cache_write_tokens
            ),
            (Some(1_200), Some(90), Some(1_000), None)
        );
    }

    #[tokio::test]
    async fn a_refusal_is_the_reply_and_nothing_said_is_no_text() {
        let refused = json!([{
            "id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
            "content": [{ "type": "refusal", "refusal": "I can't help with that." }],
        }]);
        let fake =
            FakeEndpoint::start(vec![reply(refused), reply(json!([reasoning("rs_1")]))]).await;
        let got = call(&fake, &[user("hi")]).await.unwrap();
        assert_eq!(got.text.as_deref(), Some("I can't help with that."));
        let empty = call(&fake, &[user("hi")]).await.unwrap();
        assert_eq!(
            (empty.text, empty.thinking, empty.tool_calls.len()),
            (None, None, 0)
        );
    }

    #[tokio::test]
    async fn statuses_map_to_finish_reasons() {
        let text = || json!([message("msg_1", "x", "final_answer")]);
        let cases = [
            (response("completed", text(), None), FinishReason::Stop),
            (
                response(
                    "completed",
                    json!([function_call("fc_1", "call_1", "{}")]),
                    None,
                ),
                FinishReason::ToolCalls,
            ),
            (
                response("incomplete", text(), Some("max_output_tokens")),
                FinishReason::Length,
            ),
            (
                response("incomplete", text(), Some("content_filter")),
                FinishReason::ContentFilter,
            ),
            (response("in_progress", text(), None), FinishReason::Other),
        ];
        let fake = FakeEndpoint::start(
            cases
                .iter()
                .map(|(body, _)| Reply::json(200, body.clone()))
                .collect(),
        )
        .await;
        for (body, expected) in cases {
            let got = call(&fake, &[user("hi")]).await.unwrap();
            assert_eq!(got.finish_reason, expected, "{}", body["status"]);
        }
    }

    #[tokio::test]
    async fn errors_map_like_any_model_call_and_name_the_key() {
        let error = |message: &str| json!({ "error": { "message": message, "type": "invalid_request_error", "param": null, "code": null } });
        let mut failed = response("failed", json!([]), None);
        failed["error"] = json!({ "code": "server_error", "message": "The model crashed." });
        let fake = FakeEndpoint::start(vec![
            Reply::json(401, error("Incorrect API key provided")),
            Reply::json(429, error("Rate limit reached")),
            Reply::json(400, error("Unsupported value: 'reasoning.effort'")),
            Reply::json(200, failed),
            Reply::json(200, response("failed", json!([]), None)),
        ])
        .await;
        let hi = [user("hi")];
        assert_eq!(
            call(&fake, &hi).await.unwrap_err().to_string(),
            "OpenAI rejected OPENAI_API_KEY: Incorrect API key provided"
        );
        assert_eq!(
            call(&fake, &hi).await.unwrap_err(),
            ChatError::RateLimited {
                message: "Rate limit reached".into(),
                retry_after: None
            }
        );
        assert_eq!(
            call(&fake, &hi).await.unwrap_err(),
            ChatError::Refused {
                status: 400,
                message: "Unsupported value: 'reasoning.effort'".into()
            }
        );
        assert_eq!(
            call(&fake, &hi).await.unwrap_err(),
            ChatError::Unavailable("The model crashed.".into())
        );
        assert_eq!(
            call(&fake, &hi).await.unwrap_err(),
            ChatError::Unavailable("the model failed without saying why".into())
        );
    }

    #[tokio::test]
    async fn malformed_replies_are_bad_responses() {
        let fake = FakeEndpoint::start(vec![
            Reply::raw(200, b"not json".to_vec()),
            reply(json!([function_call("fc_1", "", "{}")])),
            reply(json!([
                function_call("fc_1", "a", "{}"),
                function_call("fc_2", "a", "{}")
            ])),
            reply(json!([{ "type": "function_call", "call_id": "a", "name": "n" }])),
            reply(json!([{ "type": "message", "content": [{ "type": "output_text" }] }])),
        ])
        .await;
        for _ in 0..5 {
            let err = call(&fake, &[user("hi")]).await.unwrap_err();
            assert!(matches!(err, ChatError::BadResponse(_)), "{err:?}");
        }
    }

    #[tokio::test]
    async fn a_streamed_response_shows_summaries_and_text_as_they_come_and_keeps_the_last_events() {
        let mut thought = reasoning("rs_1");
        thought["summary"] = json!([
            { "type": "summary_text", "text": "Plan it." },
            { "type": "summary_text", "text": "Then act." },
        ]);
        let output = json!([
            thought,
            message("msg_1", "Done.", "final_answer"),
            function_call("fc_1", "call_1", "{}")
        ]);
        let event = |kind: &str, fields: Value| {
            let mut event = fields;
            event["type"] = kind.into();
            event
        };
        let summary = |index: u64, delta: &str| {
            event(
                "response.reasoning_summary_text.delta",
                json!({ "item_id": "rs_1", "output_index": 0, "summary_index": index, "delta": delta }),
            )
        };
        let text = |delta: &str| {
            event(
                "response.output_text.delta",
                json!({ "item_id": "msg_1", "output_index": 1, "content_index": 0, "delta": delta }),
            )
        };
        let stream = Reply::sse(&[
            event(
                "response.created",
                json!({ "response": response("in_progress", json!([]), None) }),
            ),
            event(
                "response.output_item.added",
                json!({ "output_index": 0, "item": reasoning("rs_1") }),
            ),
            summary(0, "Plan "),
            summary(0, "it."),
            summary(1, "Then act."),
            text("Do"),
            text("ne."),
            event(
                "response.function_call_arguments.delta",
                json!({ "item_id": "fc_1", "output_index": 2, "delta": "{}" }),
            ),
            event(
                "response.completed",
                json!({ "response": response("completed", output.clone(), None) }),
            ),
        ]);
        let fake = FakeEndpoint::start(vec![stream, reply(output)]).await;
        let deltas = std::sync::Mutex::new(Vec::new());
        let on_delta = |delta: Delta<'_>| deltas.lock().unwrap().push(format!("{delta:?}"));
        let streamed = streamed(&fake, CallOptions::default(), &[user("hi")], &[], &on_delta)
            .await
            .unwrap();
        let in_one_piece = call(&fake, &[user("hi")]).await.unwrap();

        assert_eq!(streamed, in_one_piece);
        assert_eq!(streamed.thinking.as_deref(), Some("Plan it.\n\nThen act."));
        assert_eq!(
            deltas.into_inner().unwrap(),
            [
                r#"Thinking("Plan ")"#,
                r#"Thinking("it.")"#,
                r#"Thinking("\n\n")"#,
                r#"Thinking("Then act.")"#,
                r#"Text("Do")"#,
                r#"Text("ne.")"#,
            ]
        );
        assert_eq!(fake.seen()[0].body["stream"], true);
    }

    #[tokio::test]
    async fn a_stream_that_errors_or_ends_early_is_no_reply() {
        let fake = FakeEndpoint::start(vec![
            Reply::sse(&[
                json!({ "type": "response.output_text.delta", "output_index": 0, "delta": "Hal" }),
                json!({ "type": "error", "code": "server_error", "message": "The server had an error" }),
            ]),
            Reply::sse(&[json!({ "type": "response.output_text.delta", "output_index": 0, "delta": "Hal" })]),
            Reply::sse(&[json!({ "type": "response.failed", "response": {
                "status": "failed", "error": { "code": "server_error", "message": "It broke" }, "output": [] } })]),
        ])
        .await;
        assert_eq!(
            call(&fake, &[user("hi")]).await.unwrap_err(),
            ChatError::Unavailable("The server had an error".into())
        );
        assert_eq!(
            call(&fake, &[user("hi")]).await.unwrap_err(),
            ChatError::BadResponse("the stream ended before the response did".into())
        );
        assert_eq!(
            call(&fake, &[user("hi")]).await.unwrap_err(),
            ChatError::Unavailable("It broke".into())
        );
    }
}
