# Reply length per session

Status: built (2026-11-13) on branch `direct-providers` (6dfadb5), now the default branch. The user asked "we can't
choose model response length and stuff like that?" among UI fixes. The question is the request
(as with thinking levels); this file records the decisions.

## What the providers say (checked 2026-11-13)

- **Every provider takes a limit on the reply's tokens, thinking included:** OpenRouter
  `max_completion_tokens`, Ollama `max_tokens`, Anthropic `max_tokens`, OpenAI Responses
  `max_output_tokens`. Director sent 8,192 everywhere. The model never sees the limit: a reply
  that reaches it is cut off (`FinishReason::Length`, and the transcript says so).
- **Each model has its own most.** OpenRouter's catalog: `top_provider.max_completion_tokens`
  (466 of 472 models; 2,048 to 1.8M; Claude Haiku 5.5 and gpt-6-luna 128,000, gpt-4o-mini
  16,384). Anthropic's Models API: `max_tokens`. OpenAI's model list says nothing (the catalog
  entry it is priced as does). Ollama's says nothing.
- **Long replies want streaming.** Director's calls aren't streamed and had a 120 s timeout.
  Anthropic's SDKs refuse non-streaming requests expected to run past about 10 minutes, because
  idle connections get dropped.
- **"Stuff like that".** Temperature and top_p are refused or ignored by the reasoning models the
  user runs: the catalog lists neither for Claude Haiku 5.5 or gpt-6-luna (gpt-4o-mini has both),
  and newer Claude models reject non-default sampling parameters. Not built; see Follow-ups.

## Decisions

1. **What "length" is.** (a) A style knob (OpenAI's `verbosity`): only some models. (b) **The
   token limit, per session.** Picked: every provider has it, and it is what was fixed at 8,192.
2. **Default.** Unset means 8,192, as before, so nothing changes for existing sessions.
3. **Where a model's most comes from:** as for thinking levels, each listed model carries it
   (`ProviderModel::max_output_tokens`), and the UI offers limits up to it. The daemon checks only
   that a limit is at least 1 (the column's CHECK keeps it to a `u32`); a provider refuses one its
   model can't take, with a message the transcript shows.
4. **Picker.** A select, not a number field: the default, then 4,096 / 16,384 / 32,768 / 65,536 /
   131,072 below the model's most, then the most itself ("(most)"). A model change keeps the
   limit if the new model takes it, else goes back to the default (as for levels).
5. **Timeout.** (a) Keep 120 s: long replies would time out. (b) Stream: the real fix, a larger
   change to all three wires. (c) **Grow the timeout with the limit: 120 s per 8,192 tokens, at
   least 120 s, at most 30 minutes.** Picked (c) for now; `ChatError::Timeout` names the time
   that passed.
6. **Shape.** `CallOptions { effort, max_output_tokens }` travels from the session row to each
   wire, replacing the bare `effort` (another argument would pass clippy's argument limit).

## Interfaces

```sql
-- migration 12
ALTER TABLE chat_sessions ADD COLUMN max_output_tokens INTEGER
    CHECK (max_output_tokens BETWEEN 1 AND 4294967295);
```

```ts
type Session = { ...; max_output_tokens: number | null };          // null: 8,192
type NewSession = { ...; max_output_tokens?: number | null };
type SessionUpdate = { ...; max_output_tokens?: number | null };   // left out: unchanged
type ProviderModel = { ...; max_output_tokens: number | null };    // the model's most, if known
type ModelSummary = { ...; max_output_tokens: number | null };     // the catalog's
// SessionContext.output_reserve_tokens is now the session's limit.
```

## Tests

- Each wire sends the session's limit in its own field (chat completions both dialects,
  Anthropic, OpenAI); the timeout grows with the limit within its bounds; a timeout names its
  duration.
- Model lists carry each model's most from the right source (OpenRouter, Anthropic, OpenAI via the
  catalog, none for Ollama); the catalog reads `top_provider`.
- Sessions store, keep and clear the limit; an update tells a left-out limit from `null`; 0 and
  non-integers are refused; migration 12 leaves earlier sessions at the default.
- The API: a change applies from the next call, the context's reserve follows it, 0 is a 400, and
  a new session can start with a limit.
- In the browser on a copy of the database: the picker's options per model, carry-over and reset
  on a model change, the reserve in the context tab, and a draft's request.

## Risks and rollback

- Migration 12 makes the database unreadable to older builds (as every migration does).
- A reply that runs past about 10 minutes may be dropped by the network before the timeout,
  since replies aren't streamed.
- Stop takes effect between calls, so a long reply in flight runs to its end (or its timeout).
