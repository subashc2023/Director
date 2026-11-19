# Direct providers and full model lists

Status: built (2026-11-13) on branch `direct-providers`, which is now the default branch (the plan
is c59135a; git history shows no later review step). The user asked to
"begin on the direct providers now" and asked why the model picker only offers two Anthropic
models when any model should be usable. Their instruction to start overrides waiting for plan
approval; this file records the decisions.

Changed while building, at the user's direction: per-session routes (OpenRouter upstream
sorting and pinning) were removed entirely ("completely unasked for"), and the picker is two
plain matching dropdowns (provider, model) instead of a table. Migration 8 drops the route
column; the provider column moved to migration 9.

## Goal

1. A session can call **Anthropic, OpenAI or a local Ollama** directly with the business's own
   key, besides OpenRouter. Each call is recorded with its provider, tokens and cost.
2. Every provider **lists all its models**, and the Config tab lets the user search and sort them
   (by price or context) instead of the `<datalist>` that showed only ids containing what was
   already typed — which is why only two `anthropic/claude-haiku-*` ids appeared.

## Findings that shaped it

- **The two-model picker is a UI bug.** `/api/openrouter/models` already returns the whole
  catalog (470 models, ~300 with tools). A `<datalist>` filters by the input's current value, and
  the input holds the current model id, so only matching ids show.
- **Direct APIs don't report cost.** OpenRouter's public catalog has every first-party model's
  price, cache prices and prompt-size tiers (`overrides`), so a direct call's cost can be computed
  from its token counts. Ids map mechanically: Anthropic `claude-haiku-5-5` →
  `anthropic/claude-haiku-5.5` (date suffix dropped, digit-dash-digit → dot); OpenAI `gpt-5.4-mini`
  → `openai/gpt-5.4-mini` (exact, else with the `-YYYY-MM-DD` suffix dropped). Matching on
  `canonical_slug` too was dropped: in the catalog it never found an entry these two didn't.
- **Anthropic's OpenAI-compatible endpoint is for testing, not production**, and has no prompt
  caching; the native Messages API is the supported path. Rust has no official SDK, so raw HTTP
  (`anthropic-version: 2026-10-21`).
- **Claude thinking blocks are bound to the conversation.** Current models (Opus 5.5, Sonnet 5.5,
  Haiku 5.5) reject (400) a replayed thinking block if the system prompt, the tool list or any
  earlier message changed since it was written (enforced for accounts created from 2026-08-31).
  Our system prompt holds the date and the offered tools, and the history window drops old turns,
  so all three can change. Removing a *leading* run of thinking blocks, or all of them, is always
  valid.
- **This shell has `ANTHROPIC_BASE_URL` set** (by the tool host). Honouring the SDKs' base-URL
  variables would send an Anthropic key wherever that points, so the daemon reads none of them.
- **Ollama's OpenAI-compatible API takes `max_tokens`, not `max_completion_tokens`**, ignores the
  `Authorization` header, and has `GET /v1/models`.

## Decisions (options considered, pick last)

1. **Wire format.** (a) Everything through OpenAI-compatible chat completions — Anthropic's compat
   layer isn't production-grade and drops caching. (b) **Two wires: OpenAI-compatible (OpenRouter,
   OpenAI, Ollama) and Anthropic Messages.** Picked (b).
2. **Pricing direct calls.** (a) Leave them unpriced — budgets go blind. (b) A price table in the
   repo (LiteLLM's approach) — rots without upkeep. (c) **OpenRouter's public catalog, cached for an
   hour, matched by id; shown as estimates.** (d) User-entered prices — later, if (c) misses.
   Picked (c). Unmatched models stay unpriced (`≥` in totals, as today). Ollama is free.
3. **Replaying Claude thinking.** (a) Replay every block — any date, tool or window change wedges
   the session with 400s. (b) Never replay — always valid, but the model loses its reasoning
   between tool calls. (c) The beta `drop_block` control — needs explicit adaptive thinking, which
   older models reject, and a beta header. (d) **Replay the current turn's assistant messages
   verbatim (thinking included) and earlier turns without thinking blocks.** Earlier turns are then
   sent identically on every call, and dropping them is a leading run, which stays valid. A change
   to the date, the tools or the history window *during* a turn can still invalidate the turn's
   blocks: Claude refuses that request with a 400 before generating anything, so it is sent once
   more without any thinking blocks (the documented recovery; nothing is billed twice). Picked (d).
4. **Picker.** Two plain dropdowns that look alike: provider, then every model the browsed
   provider lists. Picking a model sends provider and model in one PATCH. Choosing a provider
   alone changes nothing until a model is picked, since model ids differ per provider.
5. **Base URLs.** Constants, except Ollama: `DIRECTOR_OLLAMA_URL` (default
   `http://127.0.0.1:11434/v1`). No SDK variables (see findings).

## Interfaces

Rust (`providers.rs`):

```rust
pub struct ProviderDef {
    pub id, label,
    pub base_url: &'static str,
    pub base_url_var: Option<&'static str>,   // only Ollama: DIRECTOR_OLLAMA_URL
    pub keys: &'static [KeyDef],              // Ollama: none
    pub inference_key: Option<&'static str>,  // None: calls need no key
    pub wire: Wire,                           // ChatCompletions(Dialect) | AnthropicMessages
    pub pricing: Pricing,                     // Reported | Catalog { author, slug } | Free
}
pub fn check_model(provider: &ProviderDef, raw: &str) -> Result<(), String>;
```

`chat_completions::Message::Assistant { text, tool_calls, native: Option<Native> }` where
`Native::OpenRouter(Vec<Value>)` is OpenRouter's `reasoning_details` and `Native::Anthropic(Vec<Value>)`
is Anthropic's whole `content` array. Each wire sends only its own kind back. `ChatError::NotConfigured`
and `Rejected` name the key slot.

`inference::Inference` replaces `ChatCompletions` in `chat.rs`: `complete(provider, model,
messages, tools)`, `ready(provider) -> Result<(), &'static str /* missing key */>`, `models(provider)`.

Schema: migration 8 drops `chat_sessions.route`; migration 9 adds `chat_entries.provider TEXT`
(assistant rows; existing ones backfilled `'openrouter'`). `reasoning_details` keeps holding a
JSON array: OpenRouter's details, or the Anthropic content; the provider says which.

HTTP API (TypeScript as ts-rs generates it):

```ts
type ProviderInfo = { id: string; label: string; base_url: string;
  inference_key: string | null; pricing: ProviderPricing; keys: KeyInfo[] };
type ProviderPricing = "reported" | "estimated" | "free";
// GET /api/providers/{id}/models — 404 unknown provider, 503 no key, 502 upstream error, 504 timeout
type ProviderModels = { models: ProviderModel[]; prices_error: string | null };
type ProviderModel = { id: string; name: string; context_length: number | null;
  prices: TokenPrices | null; supports_tools: boolean | null; priced_as: string | null };
type ModelCall = { /* as today, plus */ provider: string };
```

Session create/PATCH: the resulting provider and model are checked together. OpenRouter
models are `author/slug`; other providers' ids are 1–200 characters of `[A-Za-z0-9._:/@+~-]`.
A new session on a provider other than OpenRouter must name its model (`DIRECTOR_MODEL` is an
OpenRouter id). A missing key is a 503 naming that provider's slot; Ollama needs none.

## Tests

- Registry invariants; `check_model`; Anthropic id normalization.
- OpenAI-compatible dialects: OpenAI sends no `reasoning_details`/`provider`; Ollama sends
  `max_tokens` and no `Authorization`.
- Anthropic: request shape (top-level `system`, `input_schema`, tool results merged into one user
  message, `cache_control`, `x-api-key`, `anthropic-version`), the replay rule (current turn
  verbatim, earlier turns without thinking, foreign tool ids sanitized), response parsing, stop
  reasons, usage, errors, model-list pagination.
- Pricing: tiers, cache reads/writes, unpriced cases, rounding, matching, one fetch per hour.
- Chat: provider-aware create/PATCH validation and key checks, the provider stored per call,
  a session switching providers mid-conversation, migrations 8 and 9.
- End to end, on a copy of the database: OpenRouter with a free model (regression), Ollama with a
  local model (free), the model browser for all four providers (listing is free). Paid Anthropic
  and OpenAI calls only with the user's approval.

## Steps

1. Plan (done, c59135a).
2. UI (parallel agent): model dropdowns, provider switching, Providers tab for the new providers,
   `≈` on estimated costs (done; merged in ce3a4b8 with hand-written bindings).
3. Remove routes, migration 8 (done, 6e781a6).
4. Daemon: registry, wires, pricing, `Inference`, model-list route, chat wiring, migration 9,
   tests, regenerated bindings, docs (done).

## What the live check found (2026-11-13, a copy of the database, port 7787)

- OpenRouter: 472 models listed; a free model's turn with a tool call worked, cost $0.
- OpenAI: 96 models listed, 50 priced from the catalog. No call made (paid; needs approval).
  Later (with thinking levels, `plans/thinking-levels.md`): `gpt-6-luna` refuses every call that
  offers tools on chat completions unless `reasoning_effort` is `none`, its default included.
  With `none` it answered, and the estimate matched the tokens. Current OpenAI reasoning models
  need the Responses API to think while using tools, so OpenAI moved to it
  (`plans/openai-responses.md`).
- Ollama (`gpt-oss` 20B, local): 4 models listed; a turn with a tool call worked, cost $0.
- A live session moved OpenRouter → Ollama → OpenRouter mid-conversation; each call is recorded
  with its own provider.
- Anthropic: the key in this environment is an all-workspaces key, and Anthropic refuses it
  without an `anthropic-workspace-id` header. The daemon passes Anthropic's message through
  (502, shown under the model picker). A workspace-scoped key needs nothing more; supporting
  all-workspaces keys would mean a workspace setting. Not built: the user's call.

## Risks and rollback

- Migrations 8 and 9 drop a column (per-session routes are lost) and add one. Older builds refuse
  any database at a newer schema version, so a rollback needs the pre-upgrade copy of
  `director.db` (as with migrations 3–7).
- Estimated costs can differ from the provider's bill (long-context tiers OpenRouter doesn't
  list, batch or priority pricing). Shown as `≈`, and a missing match is unpriced, not zero.
- A provider or tool change in the middle of a Claude turn drops that turn's thinking for the
  rest of the turn (see decision 3).
