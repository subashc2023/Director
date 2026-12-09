# Providers and models

Where a chat's model calls go, how each API is spoken, and what the daemon knows about each
model. Part of the [architecture map](../ARCHITECTURE.md). What a call costs and who pays is in
[spend](spend.md); a machine's model server and harnesses in [machines](machines.md).

## Provider and model

Each session has its own provider and model, and can change both mid-conversation.

- **The provider** (`providers.rs`, a static registry) is where calls go and whose key pays:
  - OpenRouter, Anthropic and OpenAI, on the team's key ([accounts](accounts.md#keys));
  - Ollama: any OpenAI-compatible model server the server's owner points `DIRECTOR_OLLAMA_URL`
    at (Ollama, llama.cpp, vLLM; it may sit on their tailnet). Unset, it is off: no team lists it,
    and no session can pick it. Set, only the owner's teams (`Team::deployment_keys`) list or use
    it; another team is told it is the owner's (`Inference::base_for`). Its calls carry no key and
    cost nothing;
  - `machine`: a machine's model server, over its link ([machines](machines.md#shared-models));
  - for workers only, a harness on a machine: `codex` or `claude-code`
    ([machines](machines.md#harness-workers)).
- **Base URLs are fixed,** besides Ollama's. The daemon ignores the SDKs' variables such as
  `ANTHROPIC_BASE_URL` ([security](security.md#what-the-server-fetches)).
- **The model list** (`GET /api/providers/:id/models`) is every model the provider has:
  OpenRouter's public catalog, or the provider's own list priced from that catalog. Each model
  carries a family (`families.rs`: "GPT 6.1", "Claude 5.5") and, on OpenRouter, a group (its
  author). Each also carries the thinking levels it takes, its reply limit, its window and what
  files it reads, where the provider says (below).

## The wires

`inference.rs` makes each call over its provider's API:

| Module | API | Used for |
| --- | --- | --- |
| `chat_completions.rs` | OpenAI-compatible chat completions | OpenRouter's and Ollama's dialects, and machines' model servers |
| `openai.rs` | OpenAI's Responses API, stateless (`store: false`) | OpenAI |
| `anthropic.rs` | Anthropic's Messages API | Anthropic |

- **Native content.** Each reply's provider-specific content (OpenRouter's reasoning details,
  OpenAI's whole output with its encrypted reasoning, Claude's whole content with its thinking)
  is stored with the reply and sent back only to the same kind of API.
- **Thinking shown.** A reply's reasoning text, when the provider returns one, is stored and shown
  with it. It is never sent back as text; only the provider's own form is.
- **Why the Responses API for OpenAI:** its chat completions refuse tools with any thinking level
  but `none` on current reasoning models.
- **Anthropic's workspace.** A key that isn't scoped to one workspace needs every request to name
  one: `ANTHROPIC_WORKSPACE_ID` (or Settings) goes in `anthropic-workspace-id`.
- **No retries here.** The wire modules never retry on their own, so no attempt is billed unseen;
  the turn retries, visibly ([turns](turns.md#retries-and-limits)).

## Streaming

- Every call streams; `sse.rs` reads the events.
- Each wire puts the events back together into the response a call without streaming returns, and
  parses that, so validation, replay and costs have one path. Thinking and text go to the turn as
  they arrive.
- A stream that ends before its reply does is an error, not a short reply.
- The call's timeout covers the whole stream; there is no limit on silence between chunks.

## Prompt caching

- **Claude** caches the conversation up to its last block: a top-level `cache_control`, on
  Anthropic's API and on OpenRouter's `anthropic/` models.
- **The system prompt's parts.** It goes to Claude as its parts ([context](context.md#the-system-entry)),
  each but the last a text block cached at its end, so a new chat whose tools and leading parts
  match another's from the last few minutes reads them from the cache. With the conversation's
  breakpoint, that makes the four a request may have. Other providers get the parts joined, and
  cache on their own.
- **OpenAI** gets the system prompt as the first `developer` message of `input`, not
  `instructions`, which from GPT-6.2 on it appends after `input` and bills uncached on every call.
- **Session names.** Each call names its session (`director-session-<id>`): OpenRouter's
  `session_id` keeps a conversation on one upstream provider and so on its cache, and OpenAI's
  `prompt_cache_key` routes it to where its prefix is cached.
- **Append only.** Every call sends the system entry and frozen tools as they were written, so the
  request only grows and the cached prefix holds ([context](context.md)).

## Thinking

- **Claude's thinking** is replayed verbatim in every turn, so the history only grows and each
  call reads the one before it from the cache.
  - Only replies from before a compaction or a fresh system entry lose theirs, since their
    signatures are bound to the conversation, system prompt and tools that changed. If a signature
    still stops matching, the call is sent once more without thinking.
  - A model whose list entry takes adaptive thinking is asked for it with summaries
    (`thinking: {type: "adaptive", display: "summarized"}`). Claude 5 models otherwise think
    without showing it, and Opus/Sonnet 4.6 to Opus 4.8 don't think. Older models refuse
    `adaptive` and get no `thinking` field.
  - The daemon reads Anthropic's model list once per model it hasn't seen (`inference.rs`); if
    the read fails, the call goes without asking.
- **OpenAI's reasoning** is replayed verbatim in every turn, encrypted. Newer models use earlier
  turns' reasoning, and the API drops what it can no longer use (another model family, a changed
  history) instead of refusing it. What a reply shows as its thinking is the reasoning summary
  each call asks for; if OpenAI refuses summaries (an unverified organization), the call is sent
  once more without.
- **The thinking level** (`effort`: none, minimal, low, medium, high, xhigh, max) is the
  session's, or unset for the model's default.
  - Levels belong to models, not providers: each listed model carries the ones it takes
    (OpenRouter's catalog; Anthropic's model list; for OpenAI, the catalog entry it is priced
    as), and the UI offers only those. A model that thinks with no levels to pick is offered off
    (`none`).
  - The daemon checks only the name; a provider that can't take a level refuses the call with its
    own message.
  - Unset on OpenRouter still asks the model to think (`reasoning.enabled`), at its own default
    level: many of its models, Claude among them, don't think unless asked. Anthropic's own API
    does the same through adaptive thinking.

## Reply length

- **`max_output_tokens`** is the session's. Thinking counts toward it. Unset, it is 32,768, or
  less where the model takes fewer or an eighth of its window is less, and never under 8,192
  (`turn_call::default_reply_limit`, as a summary call's); 8,192 where the model's own most isn't
  known (a machine's model, Ollama), since a provider refuses a limit its model can't take. It
  is resolved where a turn reads its session, so the compaction point, the hold and the context
  endpoint use it too.
- Like levels, each listed model carries its own limit where the provider says.
- The web app has no setting for it: choosing a model, and a new chat's first message, set the
  session's limit to the model's own, or unset where the provider doesn't say (Ollama). A chat
  keeps the limit it has until a model is chosen.
- The daemon checks only that it is at least 1.
- A call's timeout grows with it: 120 s per 8,192 tokens, at most 30 minutes.

## Files in a call

A message's files ([chat](chat.md#files)) go in its content, in order, before its text, each after
a text part naming it (`Attached: a.pdf`). A text file is that part with its contents.

| Kind | Anthropic | OpenAI (Responses) | Chat completions |
| --- | --- | --- | --- |
| Image | `image` block, base64 | `input_image`, a `data:` URL | `image_url`, a `data:` URL |
| PDF | `document` block, base64 | `input_file`, a `data:` URL | `file` part |

- **PDFs on OpenRouter.** A call carrying a PDF names OpenRouter's PDF engine: `native` for a
  model its catalog says reads files, else the free `cloudflare-ai` text extraction, never the
  paid OCR it would fall back to.
- **Caching holds.** A message without files is sent exactly as before, so cached prefixes hold.
- **What a model reads** (`reads`): OpenRouter's from its catalog's input modalities (PDFs
  always), Anthropic's and OpenAI's from the catalog entry they're priced as. Ollama's and
  machines' models read no PDFs and aren't known to read images; harnesses read neither.

## The account's model settings

Settings → Models. Each is a list the account keeps; clients apply it, and the model list stays
complete.

- **Pins** (`pins.rs`). A short list of models (provider and model id), in the order pinned, that
  the web app's model dropdown lists first; its More models lists the rest. `GET` and
  `PUT /api/models/pins` read and replace it. The daemon checks each id's shape, not that the
  provider still lists it.
- **Visibility** (`visibility.rs`). Rules that hide or show models in the picker, by provider,
  group, family or model; the most specific rule wins, and no rule means shown. `GET` and
  `PUT /api/models/visibility` read and replace them. The daemon only stores and checks them; the
  web app applies them.
- **Tiers** (`tiers.rs`). A model for each of `fast`, `standard` and `strong`
  (`GET`/`PUT /api/models/tiers`): a pinned model or a machine's. A hire names a caliber with
  `agents_delegate`'s `tier` ([agents](agents.md#hiring)), and compaction's fast summaries use the
  fast tier ([context](context.md#compaction)).

## Cost

- OpenRouter reports each call's cost, including what a BYOK provider billed the team's own key.
- Anthropic and OpenAI calls are estimated from OpenRouter's price list (`pricing.rs`, read at
  most hourly), cache and long-prompt prices included. A model it doesn't list is unpriced, never
  free.
- Ollama, machines' model servers and harnesses cost nothing here.

The rest, budgets and the ledger, is in [spend](spend.md).

## OpenRouter's panel

`openrouter.rs`; one panel in Settings → Providers. Read-only, read live, with nothing stored:

- the credit balance (`GET /api/openrouter/balance`, which needs the management key);
- this key's spend, limit and budgets (`GET /api/openrouter/key`, which needs the inference key).

Each is its own route, so one failure doesn't blank the other. The same credits are also read once
a minute for the teams due one, into the team's key's balance ([spend](spend.md#keys-balances)). OpenRouter's activity, its BYOK
keys, the model catalog page and the per-model provider pages were removed: the ledger has
activity for every supply. The catalog's parsing stays, since pricing reads it.

## Supply

Supply is three different things, each in its own unit:

- **Metered APIs** (OpenRouter with or without BYOK, direct providers) cost money per token.
- **Subscription harnesses** (Claude Code, Codex) use up quota windows rather than money. Each is
  tied to an account holder and the vendor's terms, which must allow the use; they are never
  shared across customers.
- **Local models** (Ollama, llama.cpp, vLLM) are limited by capacity rather than cost.

Plans: `plans/direct-providers.md`, `plans/openai-responses.md`, `plans/streaming-and-parity.md`,
`plans/thinking-levels.md`, `plans/reply-length.md`, `plans/model-visibility.md`,
`plans/model-picker.md`, `plans/openrouter-supply.md`, `plans/append-only-requests.md`,
`plans/chat-attachments.md`, `plans/providers-and-tool-policy.md`.
