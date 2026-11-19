# Streaming replies, thinking on OpenRouter, prompt caching

Status: built on branch `direct-providers` (2026-11-13), now the default branch. The user asked for this list before
leaving for the day and will review afterwards; they also asked for the latest docs to be checked
for "parity with each provider". Built here without a separate approval round, on an unmerged
branch, each part in its own commits.

Already done in the same batch: the calculator tool (ff64873) and the Anthropic workspace ID
(83c5acb). Model visibility, a larger settings dialog, price notes and the tool group outline are
built in a worktree in parallel (`plans/model-visibility.md`).

## Requests

- "It's also not streaming responses, but rather just waiting and posting once the entire
  response is through."
- "I don't think openrouter is getting thinking tokens, I tried with a few models."
- "idk if we're explicitly caching for those that don't, like Anthropic (Openrouter lets you
  cache for their anthropic provider implementation as well)… max it out feature wise to have all
  the parity with each provider."
- Copy, edit and retry as icons (two squares, a pen, a circle arrow).

## What the docs say (checked 2026-11-13 by four research agents, then spot-checked live)

OpenRouter (`/chat/completions`):
- Stream: `stream: true`. SSE `data:` lines, `: OPENROUTER PROCESSING` comments, `data: [DONE]`.
- Deltas carry `delta.content`, `delta.reasoning` and `delta.reasoning_details` (append in order,
  by `index`), and `delta.tool_calls` fragments by `index` (`id` and `name` arrive first, then
  `arguments` fragments).
- Usage and cost are always in the last chunk before `[DONE]`, no flag needed.
- A mid-stream error is a chunk with a top-level `error` and `finish_reason: "error"`.
- Reasoning is per model in the catalog: `reasoning.{supported_efforts, default_effort,
  default_enabled, mandatory}`. Without a `reasoning` field, models with `default_enabled` false
  or absent don't think.
  - Live check, free models: Gemma 4 sends no reasoning without the field, and does with it.
    Nemotron 3 Ultra (`default_enabled: true`) reasons either way.
  - Claude Haiku 5.5's entry has `default_effort: "medium"` and no `default_enabled`. Our picker
    said "Default (medium)" while sending nothing, so it didn't think.
- `reasoning_details` types: `reasoning.text` (text), `reasoning.summary` (summary),
  `reasoning.encrypted` (data, never shown). `message.reasoning` isn't guaranteed to be filled
  when details are.
- Caching:
  - Automatic for OpenAI, DeepSeek, Gemini 2.5+, Grok, Moonshot, Groq.
  - Anthropic needs `cache_control`: a top-level `cache_control: {"type":"ephemeral"}` moves the
    breakpoint to the last block, as on Anthropic's own API. Qwen needs it too.
  - `session_id` (body, ≤256 characters) keeps a conversation on one provider, so it hits its
    cache.

Anthropic (`/v1/messages`):
- Stream events:
  - `message_start` carries input usage, with cache reads and writes.
  - Then per block: `content_block_start`, then `content_block_delta` (`text_delta`,
    `thinking_delta`, `signature_delta`, `input_json_delta`), then `content_block_stop`.
  - Then `message_delta`, with `stop_reason` and cumulative usage, which overwrites; then
    `message_stop`.
  - `ping` events can come anywhere. Mid-stream errors are an `error` event.
  - `redacted_thinking` blocks arrive whole in their `content_block_start`.
  - Tool input is the concatenated `partial_json`, parsed at the block's stop; `""` means `{}`.
- Already caching: requests carry top-level automatic `cache_control` (since 262683c).
- Workspace: `anthropic-workspace-id: wrkspc_…` on every request for a key not scoped to a
  workspace. Live: with no header the API refuses ("not scoped to a workspace"); a made-up ID
  gets 404. The user's ID first got 503 "credential validation failed" twice, then, an hour
  later, the model list (free) answered 200 with 15 models, both directly and through the daemon.
- Claude 5.5 models think by default but omit the thinking text unless `thinking: {type:
  "adaptive", display: "summarized"}` is sent. Which models take that is in the model list's
  `capabilities.thinking.types`; live: Haiku, Sonnet and Opus 5.5 have `adaptive`, Haiku 4.5
  has only `enabled` (a budget). Built afterwards; see "Claude's thinking on Anthropic's API"
  below.

OpenAI (`/v1/responses`):
- Stream: `stream: true`; SSE with `event:` and `data:`, dispatch on `data.type`.
  - Display events: `response.output_text.delta`, `response.reasoning_summary_text.delta`,
    `response.function_call_arguments.delta`.
  - The terminal events `response.completed`, `response.incomplete` and `response.failed` carry
    the whole `response` object: the same `output` and `usage` as a non-streaming reply, so
    replay is unchanged.
  - `error` events can come mid-stream. Closing the connection cancels a synchronous response.
- Caching is automatic from 1,024 tokens. `prompt_cache_key` is a routing hint for models before
  GPT-5.6, and harmless after.

Ollama (`/v1/chat/completions`):
- OpenAI-compatible chunks: `delta.reasoning`, `delta.tool_calls` delivered whole with `index`,
  then a finish chunk.
- With `stream_options: {include_usage: true}`, a usage chunk with `choices: []` comes last.
- The KV cache is reused automatically for a shared prefix; nothing to send.

## Decisions

1. **Each wire streams, and the reply is rebuilt into the response it would have been.**
   - Chat completions rebuild `{choices:[{message, finish_reason}], usage, model}`; Anthropic
     rebuilds the message `{content, stop_reason, usage, model}`; OpenAI takes the terminal
     event's `response`.
   - The existing parsers then run unchanged, so validation, replay and costs stay in one place,
     and every existing parser test still holds.
   - A 200 that comes back as `application/json` is parsed as before. Errors are JSON, and some
     tests' fakes answer that way.
   - Rejected: separate streaming parsers, which would duplicate every check.
2. **Text appears as it arrives through a long-poll**, not SSE: `GET
   /api/sessions/:id/live?call=&thinking=&text=`.
   - The turn keeps the call in flight in a `tokio::sync::watch` (`Live { call, thinking, text,
     entry }`).
   - The route waits until there is more than the client has, the call changes, or the turn ends
     (or 25 s), then answers with what's new. The client echoes back the offsets it was given.
   - Durable entries still come from the existing poll; when a call's entry is stored, `entry`
     names it and the client polls at once and drops the live text.
   - Why not SSE: axum's SSE needs a `Stream`, which would mean a new dependency. A long-poll is
     a dozen lines on each side, goes through the existing `api()` helper, and on loopback is as
     immediate.
3. **The call timeout stays** (120 s per 8,192 tokens, at most 30 minutes, covering the whole
   stream). No idle timeout: OpenAI can be silent for minutes while it reasons.
4. **OpenRouter thinks by default where the model can.**
   - A session that picks no level sends `reasoning: {"enabled": true}` for a model whose catalog
     entry has a `reasoning` object, so "Default (medium)" is what happens.
   - A model that can think but lists no levels and isn't `mandatory` gets "Off" (`none`) as its
     one level, so it can be turned off.
   - Thinking text is read from `reasoning_details` (text and summary) when `reasoning` is empty.
5. **Caching**:
   - OpenRouter requests for `anthropic/…` models carry top-level `cache_control`. Qwen's explicit
     caching takes breakpoints on content parts, not the top-level field, so it isn't done.
   - Every OpenRouter request carries `session_id: "director-session-<id>"`.
   - OpenAI requests carry `prompt_cache_key` with the same value.
   - The session id travels in `CallOptions::conversation`.
6. **Stop still waits for the call in flight.** Cancelling mid-stream would leave a partial reply
   with no usage and possibly half a tool call; it needs its own design (follow-up). Superseded
   2026-11-13 by `plans/stop-cancels-the-call.md`: Stop now cuts the call and keeps its streamed
   text and thinking, unpriced.

## Interfaces

- `chat_completions::Delta<'a> { Thinking(&'a str), Text(&'a str) }`; each wire's `complete`
  takes `on_delta: &(dyn Fn(Delta<'_>) + Send + Sync)`.
- `chat_completions::sse::Lines`: a byte-chunk → SSE event parser (`event`, `data`), shared by the
  three wires.
- `CallOptions { effort, max_output_tokens, conversation: Option<i64> }` (still `Copy`).
- `GET /api/sessions/:id/live?call=<u64>&thinking=<byte offset>&text=<byte offset>` →
  `LiveUpdate { running, call, reset, thinking, text, thinking_end, text_end, entry }` (ts-rs).

## Tests

- Per wire, a streamed reply split into odd byte chunks rebuilds the same `Completion` as its
  JSON twin. Text and thinking deltas arrive in order; a mid-stream error is an error; a stream
  that ends without its terminal event is `BadResponse`; tool arguments in fragments join.
- SSE parser: CRLF and LF, comments, multi-line data, an event split across chunks, UTF-8 split
  across chunks.
- Chat: while a call streams, `/live` returns its text so far; then `entry` names the stored
  reply; a stale offset resets; another account's session is 404.
- Request shapes: `stream: true` on every wire; OpenRouter `reasoning.enabled`, `session_id` and
  `cache_control` (anthropic models only); OpenAI `prompt_cache_key`; Ollama `stream_options`.

## Results (2026-11-13)

Checked live without spending, on a QA daemon (port 7787, database copy):
- Gemma 4 (free, OpenRouter) streamed its thinking then its answer. The streamed text and
  thinking equal the stored reply exactly.
- At the default level it thought, which it didn't before.
- A turn with a tool call streamed the call in fragments; `calculate` ran, and the next call (with
  the reasoning details replayed) answered from its result.
- In the browser: the reply grew in about 40 updates, thinking open until the answer started,
  then the streamed copy gave way to the stored reply. The thinking picker for Gemma offers
  Default and Off.

Paid check, approved by the user (2026-11-13, "about a cent"): 8 calls, $0.0018 in all, on the
QA daemon.
- Each route ran one tool turn with only the calculator offered. Each first message was about
  1,900 tokens, over Haiku 5.5's 512-token cache minimum.
- Every route called `calculate`, got 10292 (the right sum), and answered from it. The answer's
  streamed text equals the stored reply on every route.
  - **Claude Haiku 5.5 on OpenRouter**, thinking at Default ($0.00059).
    - Call 1 thought: 228 characters stored, 1,774 characters of `reasoning_details` kept.
    - Call 2 was accepted with those details replayed.
    - Caching works: call 1 wrote 1,918 tokens to the cache, and call 2 read 1,918.
  - **Claude Haiku 5.5 on Anthropic's API**, with the workspace header ($0.00057).
    - The thinking block (no text, signature only) was replayed across the tool call and
      accepted.
    - Caching works: call 1 wrote 1,918 tokens to the cache, and call 2 read 1,918.
  - **gpt-6-luna on OpenAI at high** ($0.00026). No reasoning summary this time. Caching works:
    call 1 wrote 1,056 tokens to the cache, and call 2 read 1,056.
- One call each with no tools, on a question that needs thought:
  - Claude on OpenRouter streamed 370 characters of thinking, equal to what was stored, in 5
    `/live` updates ($0.00028).
  - gpt-6-luna streamed a 441-character summary, equal to what was stored, in 44 updates
    ($0.00013).
  - Both answered 400 and 200003, which is correct.
- Finding: OpenRouter sends Claude's thinking in one or two bursts, not a steady stream. In the
  tool turn, call 1's thinking and tool call came in one burst and the next call started within
  the 40 ms batch, so `/live` went straight from call 1 (empty) to call 2. The stored entry shows
  that thinking as soon as it is stored. Nothing is lost, it just isn't shown live.

Not checked live: Ollama (not running).

## Parity: what each provider offers that isn't used yet

Built: streaming, thinking on OpenRouter by default, Claude caching on OpenRouter, conversation
keys (OpenRouter `session_id`, OpenAI `prompt_cache_key`), the Anthropic workspace header, and
Claude's thinking text on Anthropic's own API (below).

### Claude's thinking on Anthropic's API (built 2026-11-13, approved: "Yes, add it")

- The request: models that take adaptive thinking are sent `thinking: {type: "adaptive",
  display: "summarized"}`.
  - Claude 5 models think by default but leave the text out without it.
  - Opus/Sonnet 4.6 to Opus 4.8 don't think unless asked, so at Default they now think, as
    they do through OpenRouter.
- Facts checked:
  - Anthropic's model list (free) carries `capabilities.thinking.types.{adaptive, enabled,
    disabled, between_tools}`, and nothing about `display`.
  - `adaptive` is listed from Opus/Sonnet 4.6 on. Haiku 4.5, Opus 4.5 and Sonnet 4.5 lack it, and
    Haiku 4.5 refuses it live: 400 "adaptive thinking is not supported on this model".
  - The docs date `display` from Opus 4.7, but Sonnet 4.6 accepted `display: "summarized"` live,
    so the `adaptive` flag alone decides.
- Options:
  - (a) Read the capability from the model list. **Picked.**
    - `Inference` keeps a map from model id to whether it takes adaptive thinking.
    - The map is filled from the list the first time a call's model isn't in it; a model the fresh
      list doesn't name either counts as no.
    - There is no expiry: a model's capabilities don't change, and a restart re-reads.
    - When the read fails, the call is logged and goes without asking, as before, and the next
      call reads again.
  - (b) Send it to every model and retry without on a 400. Rejected: a fallback that runs after a
    failure, and two requests per call forever on older models.
  - (c) A rule on the model id. Rejected: guesses what the list already says.
- Interfaces:
  - `anthropic::ListedModel::adaptive_thinking`;
  - `anthropic::complete(http, endpoint, call, adaptive_thinking)`;
  - `request_body(call, adaptive_thinking, keep_thinking)`.
- Live, $0.0011 in all:
  - Sonnet 4.6 and Haiku 4.5 probes.
  - A Haiku 5.5 tool turn ($0.00065). Call 1 stored 231 characters of thinking, equal to what
    streamed; call 2 was accepted with that block replayed, and read 1,918 cached tokens.
  - A no-tool call ($0.00037). It streamed 645 characters of thinking in 5 updates, equal to what
    was stored.

Left, roughly by value:
- **Stop that cancels the call in flight.** Closing the stream cancels on OpenAI and on
  OpenRouter's supported providers. It needs a decision on what a cut reply stores (text without
  usage, never half a tool call). Built in `plans/stop-cancels-the-call.md`.
- **Tool choice and parallel calls** (`tool_choice`, OpenAI `parallel_tool_calls`, Anthropic
  `disable_parallel_tool_use`). Not needed while every tool is cheap.
- **Server-side tools**: web search and fetch on Anthropic, OpenAI and OpenRouter. Each is a new
  tool kind with its own result blocks to replay.
- **Context management**: Anthropic's tool-result clearing and compaction, OpenAI's `truncation`
  and compaction. These compete with the daemon's own history window.
- **Cache lifetimes**: Anthropic's 1-hour TTL, and OpenAI's `prompt_cache_options.ttl` (GPT-5.6+).
  The defaults suit a chat.
- **Ollama's context length**: the compatible API can't set `num_ctx` (default 4,096); the native
  `/api/chat` can.
- **OpenRouter `provider.require_parameters`**, to avoid upstreams that silently drop `tools` or
  `reasoning`.

## Risks and rollback

- Streams parse differently from JSON in small ways (e.g. Ollama's usage chunk). Unit tests use
  the documented shapes. OpenRouter, Anthropic and OpenAI streams were checked live (see
  Results); Ollama's wasn't.
- Revert the streaming commits to go back to whole replies; nothing is stored differently.
