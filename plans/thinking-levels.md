# Thinking levels per session

Status: built (2026-11-13) on branch `direct-providers`, after message actions (3a33fae); now the default branch.
The user asked
"Did we remember to make the thinking levels available in the UI to change? Is that thinking level
based on the provider? Some have 3 levels, some have 5". Nothing was missed (it was never asked
before), but the question is the request; this file records the decisions for review before merge.

## What the providers say (checked 2026-11-13)

- **Levels are per model, not per provider.** OpenRouter's catalog (`GET /api/v1/models`, 472
  models) gives each model `reasoning: {mandatory, default_enabled?, supported_efforts?,
  default_effort?}`. Claude Sonnet/Opus 5.5: max, xhigh, high, medium, low (default high). Claude
  Haiku 5.5: the same plus none. GPT-5.6: max to low plus none. Qwen and DeepSeek models: 3 or 4
  levels. About 90 models only switch thinking on or off (no `supported_efforts`); 122 don't
  think. The vocabulary is none, minimal, low, medium, high, xhigh, max.
- **OpenRouter** takes `reasoning: {effort}` and maps a level the model lacks to the nearest one
  it has.
- **Anthropic** takes `output_config: {effort}` (low to max). Its Models API reports the levels
  per model: `capabilities.effort.<level>.supported`. It doesn't report the default (Opus 5.5:
  medium, Sonnet 5.5: high; OpenRouter's catalog says high for both, so its default isn't
  Anthropic's). Turning thinking off is model-specific (Opus 5.5 can't; Sonnet 5.5 refuses
  `disabled`; Haiku 5.5 and Opus 5 only at effort high or lower), so direct Claude sessions get
  the effort levels only.
- **OpenAI** takes `reasoning_effort` on chat completions; its model list says nothing about
  levels. Its chat completions refuse function tools with any effort but `none` from GPT-5.4 on
  ("Function tools with reasoning_effort are not supported for gpt-5.6-sol in
  /v1/chat/completions. To use function tools, use /v1/responses or set reasoning_effort to
  'none'."), and the reasoning guide says GPT-6 Astra and GPT-6.1 Sol support no function calling
  there at all. Director always offers tools, so levels on newer OpenAI models need the Responses
  API (a follow-up, not this change; since built, `plans/openai-responses.md`). The live check
  found it worse: the default fails too (see below).
- **Ollama** (0.32.14) accepts `reasoning_effort`, but `/api/show` reports only `thinking` as a
  capability, not levels: gpt-oss's template takes low/medium/high, other thinking models only
  on/off (every level means "on").

## Decisions

1. **Where a model's levels come from.**
   (a) One fixed list per provider: wrong, levels differ per model.
   (b) Any level, and let the provider refuse: the picker would offer levels most models lack.
   (c) **Each model's own list, from the provider's metadata.** Picked. OpenRouter: the catalog.
   Anthropic: the Models API. OpenAI: the OpenRouter catalog entry the model is priced as (the
   same match as its prices). Ollama: none yet.
2. **Default.** A session starts with no level: requests carry none, and the model uses its
   default. The picker names the default only where the provider states it (OpenRouter).
3. **Off is a level** where the model lists `none`. Models that only switch thinking on or off get
   no picker in this change.
4. **The daemon checks the level's name, not that the model has it.** Checking would mean listing
   the provider's models on every settings change (network, keys). OpenRouter maps a missing level
   to the nearest; Anthropic and OpenAI refuse with a message the transcript shows. The UI offers
   only the model's levels and resets to the default when a newly picked model lacks the
   current one.
5. **Stored** in `chat_sessions.effort`, NULL for the default, with a CHECK on the vocabulary.
   Read before every model call, like the model, so a change applies from the next call.

## Interfaces

```sql
-- migration 11
ALTER TABLE chat_sessions ADD COLUMN effort TEXT
    CHECK (effort IN ('none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'));
```

```ts
type Effort = "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max";
type Session = { ...; effort: Effort | null };          // null: the model's default
type NewSession = { ...; effort: Effort | null };
type SessionUpdate = { ...; effort?: Effort | null };   // left out: unchanged; null: default
type ProviderModel = { ...;
  efforts: Effort[];                 // the levels a session can pick, strongest first; [] none
  default_effort: Effort | null };   // what no level means, when the provider says
type ModelSummary = { ...; efforts: Effort[]; default_effort: Effort | null };  // the catalog
```

Requests: OpenRouter `reasoning: {effort}`; OpenAI and Ollama `reasoning_effort`; Anthropic
`output_config: {effort}`. Nothing is sent without a level.

## Tests

- Catalog: `supported_efforts` and `default_effort` parsed; unknown level names dropped; entries
  without them have none.
- Anthropic model list: levels from `capabilities.effort`, strongest first.
- Requests: each dialect's field carries the level; no field without one.
- Sessions: create and update store the level, `null` clears it, a field left out keeps it, an
  unknown name is a 422 (like any malformed field), and the next call carries the change.
- Migration 11: existing sessions get no level; the CHECK refuses an unknown one.
- Live, on the database copy (one paid call per provider, approved): OpenRouter with a level,
  OpenAI with a level (expected refusal, see above) and without, Anthropic if the key allows.

## What the live check found (2026-11-13, a copy of the database, port 7787)

One paid call per provider, approved by the user.

- **Model lists:** OpenRouter 472 models, 228 with levels (Claude Haiku 5.5: max to none, default
  medium; Opus 5.5: max to low, default high; Qwen 3.8 2.4T: xhigh, medium, low). OpenAI 96, 35
  with levels from the catalog. Anthropic refused the key (all-workspaces key, see
  `plans/direct-providers.md`), so it got no paid call.
- **OpenRouter, paid:** Claude Haiku 5.5 at `low` answered "ok": 705 prompt and 4 completion tokens,
  $0.0000725 as reported.
- **OpenAI, paid:** `gpt-6-luna` with tools offered refused `low`, and also refused the default
  (no `reasoning_effort` sent) with the same 400, both before generating, so neither was billed.
  At `none` it answered "ok": 317 prompt and 4 completion tokens, estimated at $0.0000337 (317 ×
  $0.10/M + 4 × $0.50/M). So **direct OpenAI sessions on current reasoning models work only at
  "Off"** until the daemon speaks the Responses API. The refusal names the fix, and the picker
  offers Off.
- **UI:** the picker follows the model (Haiku 5.5 shows Default (medium) and six levels, Opus 5.5
  five without Off, Nemotron Lightning none). A level carries over to a model that has it and
  resets to the default otherwise. A new chat started at a picked level (free Nemotron Ultra at
  medium, which answered with its thinking).

## Risks and rollback

- Migration 11 adds a nullable column. Older builds refuse the newer schema; rollback needs the
  pre-upgrade copy of `director.db`.
- A level the provider refuses fails that model call with the provider's message; picking the
  default again fixes it.
