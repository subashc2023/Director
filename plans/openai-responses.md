# OpenAI sessions over the Responses API

Status: built (2026-11-13) on branch `direct-providers` (5d6edbe), now the default branch. The user answered "Go
ahead with the responses API" to the follow-up of `plans/thinking-levels.md`; their instruction
to build overrides waiting for plan approval, and this file records the decisions for review.

## Goal

A session on OpenAI can think (any thinking level the model has, or its default) while it is
offered tools. Today every such call to a current OpenAI reasoning model is refused.

## Findings that shaped it (checked 2026-11-13)

- **Chat completions refuse tools with reasoning.** Live: `gpt-6-luna` refused tools at `low` and
  at its default; only `none` worked. The reasoning guide: "Use the Responses API for function
  calling"; chat completions support no function calling at all with GPT-6 Astra or GPT-6.1 Sol.
- **Stateless use.** With `store: false` the response isn't kept by OpenAI, and each reasoning
  item comes back with `encrypted_content` by default (the `include: ["reasoning.encrypted_content"]`
  value is "legacy", accepted but not required). Passing the response's `output` items back in
  the next request's `input`, unchanged and in order, carries the reasoning across tool calls.
  A reasoning item sent without the item that followed it is refused ("was provided without its
  required following item").
- **Earlier turns.** Models before GPT-5.6 don't use reasoning from earlier turns; the GPT-5.6
  family and GPT-6.1 Sol do by default (`reasoning.context`: `auto` | `current_turn` |
  `all_turns`). Reasoning from another model family is omitted by the API, not refused, and
  changing history before a reasoning item can make the API drop that reasoning. Assistant
  messages must keep their `phase` (`commentary` | `final_answer`): without it, preambles are
  taken for final answers.
- **Tools.** Function tools are flat: `{type: "function", name, description, parameters,
  strict}`. With `strict` left out, Responses turns strict mode on when the schema allows it,
  which requires every property and makes optional ones nullable; chat completions default to
  non-strict.
- **Limits and status.** `max_output_tokens` counts reasoning tokens too. A response is
  `completed`, `incomplete` (`incomplete_details.reason`: `max_output_tokens` or
  `content_filter`), or `failed` (`error`). Usage: `input_tokens` (all of them),
  `input_tokens_details.cached_tokens`, `output_tokens` (reasoning included).
- **Summaries** (`reasoning.summary: "auto"`) give readable reasoning, but "may require
  organization verification". Without asking, none come.

## Decisions (options considered, pick last)

1. **Which API OpenAI calls use.** (a) Chat completions, switching to Responses only when a call
   both thinks and offers tools: two paths for one provider. (b) **Responses for every OpenAI
   call**, as OpenAI recommends. Picked (b). `Dialect::OpenAi` goes; chat completions keep
   OpenRouter and Ollama.
2. **Conversation state.** (a) `store: true` and `previous_response_id`: OpenAI keeps every turn
   for 30 days, and the chain breaks whenever the session changes provider, edits a message or
   drops old turns from its window. (b) **Stateless: `store: false`, the whole conversation on
   every call**, as every other wire does. Picked (b).
3. **Replaying OpenAI's output.** (a) The current turn verbatim and earlier turns without
   reasoning, as for Claude: GPT-5.6+ would lose the earlier reasoning it is built to use, and
   rebuilt messages lose their `phase`. (b) **Every OpenAI reply's whole `output` sent back
   verbatim, in every turn.** Picked (b): it is OpenAI's documented way, and what goes stale
   (another model family, a changed history) is dropped by the API rather than refused, so
   Claude's retry isn't needed. Replies from other providers are rebuilt as an assistant message
   and `function_call` items without ids. As on the other wires, arguments that aren't a JSON
   object go back as `{}`.
4. **Strict tools.** Send `strict: false`: strict mode would make the model send `null` for
   optional parameters, which the tools refuse. Same behaviour as chat completions.
5. **Summaries** (added after the first commit, at the user's request: "Yes, add them"). Every
   call asks for `reasoning.summary: "auto"`, and the summaries are the reply's thinking. OpenAI
   refuses that with a 400 naming `param: "reasoning.summary"` when the organization isn't
   verified (reported, e.g. LiteLLM #16032); models that don't reason were reported to refuse
   reasoning settings, but `gpt-4o-mini` accepted it live. (a) Ask only for models known to
   reason: needs the catalog before every
   call, which can be down. (b) A setting: one more thing to configure. (c) **Ask always; on that
   refusal, which comes before the model runs and isn't billed, send the call once more without
   summaries.** Picked (c). An unverified organization then pays a round trip per call.
6. **`include`.** Not sent: encrypted reasoning comes by default with `store: false`.

## Interfaces

No HTTP API, binding or schema change.

```rust
// providers.rs
pub enum Wire { ChatCompletions(Dialect), OpenAiResponses, AnthropicMessages }
pub enum Dialect { OpenRouter, Ollama }           // OpenAi removed

// chat_completions.rs
pub enum Native { OpenRouter(Vec<Value>), Anthropic(Vec<Value>), OpenAi(Vec<Value>) /* `output` */ }

// openai.rs (new)
pub async fn complete(http: &Client, endpoint: &Endpoint<'_>, model: &str, effort: Option<Effort>,
                      messages: &[Message], tools: &[ToolSpec]) -> Result<Completion, ChatError>;
```

Request: `POST {base}/responses`, bearer key.

```json
{ "model": "gpt-6-luna", "store": false, "max_output_tokens": 8192,
  "instructions": "<system prompt>",
  "input": [ {"role": "user", "content": "hi"},
             /* an OpenAI reply: its output items as returned */
             {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "…"},
             {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "list_projects", "arguments": "{}"},
             {"type": "function_call_output", "call_id": "call_1", "output": "[]"},
             /* another provider's reply */
             {"role": "assistant", "content": "text"},
             {"type": "function_call", "call_id": "toolu_1", "name": "…", "arguments": "{}"} ],
  "reasoning": {"summary": "auto", "effort": "low"},   // effort only with a level; summary
                                                       // left out on the second try
  "tools": [{"type": "function", "name": "…", "description": "…", "parameters": {…}, "strict": false}] }
```

Stored: an OpenAI reply's `chat_entries.reasoning_details` holds its `output` array (earlier
OpenAI rows hold NULL, since chat completions returned nothing to keep).

## Tests

- `openai.rs`: request shape (instructions, store, limit, level, flat non-strict tools, bearer
  key, path); replay (OpenAI output verbatim across turns, other providers rebuilt, bad
  arguments as `{}`); parsing (text across messages, refusal text, function calls with
  `call_id`, summaries as thinking, usage, the whole output kept); summaries asked for, and a
  refusal naming `reasoning.summary` sent again once without them (no other refusal is); status →
  finish reason;
  errors (HTTP statuses, `failed` with an error); malformed replies.
- `inference.rs`: OpenAI calls go to `/responses` with its key and are priced from the catalog.
- `chat_store.rs`: OpenAI rows' native content comes back as `Native::OpenAi`.
- Live, on a copy of the database (paid, needs the user's approval): a turn on `gpt-6-luna` at
  a thinking level that calls a tool and answers, then a second turn on top of it.

## Steps

1. This plan.
2. `openai.rs`, the wire, the stored kind, tests; chat completions lose the OpenAI dialect.
3. Docs (README, ARCHITECTURE, earlier plans' notes).
4. `pnpm check`; live check if approved (both done).

## What the live check found (2026-11-13, a copy of the database, port 7787)

Six paid calls on `gpt-6-luna`, approved by the user (4, then 2 more), with every tool offered:

- **At `low`** (the level chat completions refused with tools): a turn called `list_projects`
  and answered "You have 3 projects."; a second turn answered "No". 3 calls, estimated
  $0.000108. The model did no reasoning at `low` (no reasoning items), so these calls checked the
  replay of `function_call` and `message` items with their ids and `phase` under `store: false`.
- **At `high`:** a turn called the tool, then answered after reasoning (its output: a reasoning
  item with 2,360 characters of `encrypted_content`, then the message). A second turn's call sent
  that reasoning item back as stored and was accepted ("Approval", correct). 3 calls, estimated
  $0.000182.
- No summaries come without asking, so OpenAI replies showed no thinking.

With summaries (3 more paid calls, approved; estimated $0.000198):

- `gpt-6-luna` at `high`: the reply after the tool call came with a 408-character summary, shown
  as its thinking, and stored in its reasoning item next to the encrypted content. Nothing was
  refused, so this organization is verified; the second try is checked by tests only.
- The same session moved to `gpt-4o-mini` (doesn't reason): its call carried the earlier
  reasoning item and `reasoning.summary` and was accepted ("Approval."). So a non-reasoning model
  neither refuses the summary request nor the replayed reasoning (a 2025 report said it refused
  reasoning items; not so now).

## Risks and rollback

- No migration; reverting the commit restores chat completions for OpenAI. Replies stored by this
  build keep their output in `reasoning_details`; an older build ignores it for OpenAI.
- Encrypted reasoning makes stored OpenAI replies larger (a few KB each); the history window
  counts it, so it reaches back a little less far.
- `max_output_tokens` stays 8192 for every provider, reasoning included; at high levels a reply
  can run out before it answers (the transcript says so). OpenAI suggests reserving 25,000.
  (Since: a session can set its own limit, `plans/reply-length.md`.)
