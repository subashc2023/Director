//! Client for OpenAI's Responses API (`POST /v1/responses`), non-streaming, over plain HTTP. It
//! speaks `chat_completions`' `Message`, `Completion` and `ChatError`, so a session can move
//! between providers in the middle of a conversation. OpenAI's chat completions refuse function
//! tools while a current reasoning model thinks; on this API its models do both.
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
    self, CallOptions, ChatError, Completion, Endpoint, FinishReason, Message, Native, ToolCall,
    ToolSpec, arguments_object, error_for_status, error_message, tokens,
};

/// Sends `model` the conversation and returns its reply. One attempt, plus one more without
/// summaries if OpenAI refused to give them (see the module comment); that refusal comes before
/// any output, so nothing is billed twice. No `tools` field is sent when `tools` is empty, and no
/// thinking level without `options.effort` (the model's default applies).
pub async fn complete(
    http: &Client,
    endpoint: &Endpoint<'_>,
    model: &str,
    options: CallOptions,
    messages: &[Message],
    tools: &[ToolSpec],
) -> Result<Completion, ChatError> {
    let body = |summaries| request_body(model, options, messages, tools, summaries);
    let timeout = options.timeout();
    let (mut status, mut bytes) = post(http, endpoint, &body(true), timeout).await?;
    if refuses_summaries(status, &bytes) {
        tracing::warn!(
            refusal = %error_message(&bytes),
            "OpenAI refused reasoning summaries; sending the call without them"
        );
        (status, bytes) = post(http, endpoint, &body(false), timeout).await?;
    }
    if (200..300).contains(&status) {
        parse_response(&bytes, model)
    } else {
        Err(error_for_status(
            status,
            error_message(&bytes),
            endpoint.slot(),
        ))
    }
}

async fn post(
    http: &Client,
    endpoint: &Endpoint<'_>,
    body: &Value,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), ChatError> {
    let request = http
        .post(endpoint.url("responses"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    chat_completions::send(endpoint.bearer(request)?, timeout).await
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
fn request_body(
    model: &str,
    options: CallOptions,
    messages: &[Message],
    tools: &[ToolSpec],
    summaries: bool,
) -> Value {
    let mut instructions: Vec<&str> = Vec::new();
    let mut input: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            Message::System(text) => instructions.push(text),
            Message::User(text) => input.push(json!({ "role": "user", "content": text })),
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

    let mut body = json!({
        "model": model,
        "input": input,
        // Nothing kept at OpenAI; reasoning comes back encrypted instead (see the module comment).
        "store": false,
        "max_output_tokens": options.output_limit(),
    });
    if !instructions.is_empty() {
        body["instructions"] = instructions.join("\n\n").into();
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
    let bad = |what: String| ChatError::BadResponse(what);
    let response: WireResponse =
        serde_json::from_slice(body).map_err(|err| bad(format!("not a response: {err}")))?;
    if response.error.is_some() {
        return Err(ChatError::Unavailable(error_message(body)));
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
    })
}

#[cfg(test)]
mod tests {
    use axum::http::Method;

    use super::*;
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::chat_completions::{ApiKey, Effort, http_client};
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
        complete(
            &http_client(),
            &endpoint(fake),
            "gpt-x",
            options,
            messages,
            tools,
        )
        .await
    }

    async fn call(fake: &FakeEndpoint, messages: &[Message]) -> Result<Completion, ChatError> {
        call_with(fake, CallOptions::default(), messages, &[]).await
    }

    /// Thinking level `effort` and the default limit.
    fn at(effort: Effort) -> CallOptions {
        CallOptions {
            effort: Some(effort),
            max_output_tokens: None,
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

    #[tokio::test]
    async fn sends_instructions_input_level_flat_tools_and_the_bearer_key() {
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
            name: "list_projects",
            description: "Lists projects.",
            parameters: json!({ "type": "object", "properties": {} }),
        }];
        let options = CallOptions {
            effort: Some(Effort::Low),
            max_output_tokens: Some(16_384),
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
                "max_output_tokens": 16_384,
                "instructions": "be brief",
                "reasoning": { "summary": "auto", "effort": "low" },
                "input": [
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
            ChatError::Unavailable("Rate limit reached".into())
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
}
