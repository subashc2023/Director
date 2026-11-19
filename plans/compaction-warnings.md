# Compaction warnings: when a chat is told its context is filling up, and when it compacts

Status: approved 2026-11-19 with changes (below); building on branch `compaction-warnings`.

## Goal

In your words (2026-11-19):
- A 1M-token model only compacts by itself at 872K. It should start getting warnings at 300K
  (X), and again every 100K (Y) after that, saying it should compact soon, since performance
  falls off past about 30% of the context window. X and Y should be configurable.
- On approval: configurable because the percentage should differ for smaller models. A 128K
  model should get its first warning at 64K and compact by itself at about 96K. A 256K model
  should warn at 128K and compact at about 180K. The exact numbers depend on what the compaction
  needs, and on whether it runs as a cache hit on the same model or on a much cheaper model.

Done means:
- a chat that can compact itself (`context_compact`) is told how full its context is at each
  warning level, once per level, until compaction;
- the levels and the point where it compacts by itself depend on the model's window, with
  defaults that give your numbers, and the account can change them;
- nothing already sent to a model changes, so prompt caching and Claude's thinking hold.

## What exists today

- **The forced point.** `compaction::threshold(window, output_limit)`
  ([compaction.rs:69](../crates/directord/src/compaction.rs)) is the window less the larger of the
  reply limit and `MIN_RESERVE_TOKENS` (16,384). The turn compacts before any call whose estimate
  passes it ([chat/turn.rs:266-313](../crates/directord/src/chat/turn.rs)).
  - **872K** is a 1M window with a 128,000-token reply limit. With the limit unset (8,192), the
    same model would compact at 983,616.
- **The compaction call** ([chat/turn_call.rs:223-361](../crates/directord/src/chat/turn_call.rs))
  is neither a cache hit nor a cheaper model:
  - it goes to the chat's own model, with the chat's reply limit and effort;
  - its system prompt is `SUMMARY_PROMPT` and its one user message is the transcript as text,
    with each tool result cut to 2,000 characters, so no provider cache covers it;
  - `compaction::request` cuts the oldest part to fit the window, so it never needs room beyond
    what the next reply needs. The forced point is about room for the reply, not for the summary.
- **The estimate** (`chat_store::context_estimate`): the newest reported call's prompt plus
  completion tokens since the last compaction, plus characters ÷ 4 of every entry after it.
- **The window** (`Inference::context_window`; `window_of`, [chat/turn_call.rs:390](../crates/directord/src/chat/turn_call.rs)):
  the provider's list or catalog, a machine's `--window`, or 128,000 assumed (`UNKNOWN_WINDOW`).
- **The note today** (`compaction::context_note`, [compaction.rs:240](../crates/directord/src/compaction.rs)):
  - measured against the forced point, not the window: from 50% of it, firmer from 75%, so a 1M
    chat is first told at 436K;
  - on **every step** past half, on that step's first tool result, only when `context_compact` is
    offered ([chat/turn.rs:427-432](../crates/directord/src/chat/turn.rs));
  - handed over through `temp.step_notes` (`chat_store::set_step_note`, made in `Db::init`) and
    appended by `insert_tool_result`, so it is stored once and sent verbatim: append-only already.
- **`context_compact`** is its own toolset, `context`. Hiding it already turns the notes off.
- **The manual** ([docs/manual/compaction-and-recall.md](../docs/manual/compaction-and-recall.md))
  line 5 describes today's note; [wiki.rs:1630-1643](../crates/directord/src/wiki.rs) holds the
  page's numbers to their constants.
- **Harness workers** (Codex, Claude Code) don't run `drive_turn`: out of scope by construction.

## Decisions (your answers, 2026-11-19)

1. **Different by window size.** One rule for every model, whose result depends on the window:
   - **First warning:** the smaller of a token count and a share of the window (300K and 50%).
     A big window warns at the absolute count, where quality falls off on any model. A small one
     warns at half, so it has room to work before compacting.
   - **Then every:** a share of the window (10%).
   - **Compacts by itself:** at a share of the window (75%), or sooner when the reply needs the
     room (`threshold`, as today).
2. **The forced point becomes configurable** (the third and fourth settings), as you asked. The
   room ceiling stays: it can only move earlier.
3. **One setting per account**, in Settings → Director, for every chat of the account, hires
   included, read before each model call. A per-model override can sit on top later if a model
   needs it.
4. **A level crossed by a step without tool calls waits** until the next step with tool calls
   (unchanged from the draft). A chat that only talks still compacts at the forced point.

| Window | Reply limit | Compacts by itself | Warns at (once each; the last is firm) |
|---|---|---|---|
| 128K (assumed: Ollama) | 8,192 | 96,000 (75%) | 64k, 76.8k, 89.6k |
| 200K | 64,000 | 136,000 (the reply's room; 75% would be 150k) | 100k, 120k |
| 256K | 32,000 | 192,000 (75%) | 128k, 153.6k, 179.2k |
| 400K | 128,000 | 272,000 (the reply's room) | 200k, 240k |
| 1M | 128,000 | 750,000 (75%; today 872,000) | 300k, 400k, 500k, 600k, 700k |

A window whose first level is at or past its forced point gets no notes.

**Two points, soft and hard.** The setting's point is soft: it is where the turn compacts first.
The room ceiling (`threshold`) is hard: past it, no call is made. When compacting can't bring a
conversation under the soft point (its newest part alone is that long, or the summary call
failed), the turn goes on as long as it is under the hard one, instead of stopping as it does
today past the hard one. A failed soft compaction isn't tried again in the same turn, so a failing
summary call isn't paid for on every step.

**Rejected:**
- **Percent of the window only** (the draft): gives 300K on 1M but 38K on 128K, earlier than you
  want there.
- **Absolute tokens only:** never warns on a window whose forced point is below X.
- **A table of window sizes:** nine numbers for what one rule says.
- **Per model:** set once for every model you use; no measurement per model yet.
- **Changing how the compaction call is made** (a cache hit on the same model, or a cheaper
  model): a separate change with its own costs and risks; see Follow-ups.

## The wording

One line, in brackets as today, so it doesn't read as the tool's output:

- `[Context: 312k of a 1000k-token window (31%); it compacts by itself at 750k. Quality drops as it fills: compact at a natural break with context_compact.]`
- the last level: `[Context: 712k of a 1000k-token window (71%); it compacts by itself at 750k, wherever that falls. Finish the step you're on, then compact with context_compact.]`

**Prompt caching and append-only requests** (`plans/append-only-requests.md`): the note is written
into the newest tool result as it is stored, as today, and sent verbatim from then on. A settings
change applies from the next level crossed and rewrites nothing. The tools and system prompt don't
change.

## Interfaces

```rust
// compaction.rs
/// When a chat that can compact itself is warned that its context is filling up, and when it
/// compacts by itself, by its model's window: first at the smaller of `warn_tokens` and
/// `warn_percent` of the window, then every `warn_every_percent` of it, each level once, below
/// the point where it compacts by itself: `compact_percent` of the window, or sooner when the
/// reply needs the room (`threshold`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextLimits { pub warn_tokens: u32, pub warn_percent: u8, pub warn_every_percent: u8, pub compact_percent: u8 }
impl ContextLimits {
    pub const DEFAULT: ContextLimits; // 300,000, 50, 10, 75
    /// Where a call to a model with `window` and a reply limit of `output_limit` compacts first.
    pub fn compact_at(self, window: u32, output_limit: u32) -> u32;
    /// The warning levels, in tokens, below `compact_at`, lowest first.
    pub fn levels(self, window: u32, compact_at: u32) -> Vec<u32>;
}
/// What an account may set; migration 51's checks say the same.
pub const WARN_TOKENS: RangeInclusive<u32> = 10_000..=10_000_000;
pub const WARN_PERCENT: RangeInclusive<u8> = 10..=90;
pub const WARN_EVERY_PERCENT: RangeInclusive<u8> = 5..=50;
pub const COMPACT_PERCENT: RangeInclusive<u8> = 50..=100;

/// The note for a step whose request was `estimate` tokens, and the level it reports: the
/// highest level at or below `estimate`, when it is above `told` (the highest told since the
/// newest compaction). Replaces today's `context_note(estimate, limit)`.
pub fn context_note(estimate: u32, window: u32, compact_at: u32, levels: &[u32], told: Option<u32>) -> Option<(String, u32)>;

// chat_store.rs
/// Takes the level too, which `insert_tool_result` stores in `context_note_tokens`.
pub fn set_step_note(conn: &Connection, session: i64, note: Option<(&str, u32)>) -> rusqlite::Result<()>;
/// The highest `context_note_tokens` on the branch on screen since its newest compaction.
pub fn context_told(conn: &Connection, session: i64) -> rusqlite::Result<Option<u32>>;

// director.rs
pub fn context_limits(conn: &Connection, user: UserId) -> rusqlite::Result<ContextLimits>;
pub struct DirectorSettings { /* as now, plus */ pub context_warn_tokens: u32, pub context_warn_percent: u8,
                              pub context_warn_every_percent: u8, pub context_compact_percent: u8 }
pub struct DirectorUpdate  { /* as now, plus the same four as Option */ }

// sessions.rs
pub struct Settings { /* as now, plus */ pub context: ContextLimits } // the account's, or DEFAULT
pub struct SessionContext { /* as now, plus */ pub warn_at_tokens: Vec<u32> } // compact_at_tokens: the soft point
```

- **API.** `GET`/`PATCH /api/director` gain the four fields. A value outside its range is a 400
  that names the range, and nothing changes. The TS bindings come from `cargo test`.
- **Migration 51** (if `plans/storage-limits.md` lands first, this takes the one after). Only adds:

  ```sql
  ALTER TABLE director_settings ADD COLUMN context_warn_tokens INTEGER NOT NULL DEFAULT 300000
      CHECK (context_warn_tokens BETWEEN 10000 AND 10000000);
  ALTER TABLE director_settings ADD COLUMN context_warn_percent INTEGER NOT NULL DEFAULT 50
      CHECK (context_warn_percent BETWEEN 10 AND 90);
  ALTER TABLE director_settings ADD COLUMN context_warn_every_percent INTEGER NOT NULL DEFAULT 10
      CHECK (context_warn_every_percent BETWEEN 5 AND 50);
  ALTER TABLE director_settings ADD COLUMN context_compact_percent INTEGER NOT NULL DEFAULT 75
      CHECK (context_compact_percent BETWEEN 50 AND 100);
  ALTER TABLE chat_entries ADD COLUMN context_note_tokens INTEGER
      CHECK (context_note_tokens IS NULL OR (kind = 'tool_result' AND context_note_tokens > 0));
  ```

  `temp.step_notes`, made in `Db::init` rather than a migration, gains a `tokens` column.
- **UI** (local rule: a few words):
  - Settings → Director gets "Context": "First warning at [300]k tokens or [50]% of the window",
    "Then every [10]%", "Compact by itself at [75]%".
  - The context panel's compact row reads "Warns from 64k, every 13k · Compacts at 96k".

## Tests

All in `mod tests` of the files they test; every wait has a time limit, as the turn harness does.

- **compaction.rs (pure):**
  - The table above, row by row: the forced point and the levels.
  - No note below the first level, none for a level already told, and the firm one last.
  - A window too small for any level gets none; the edges 0 and `u32::MAX`.
  - A reference walk: estimates from 0 to the forced point in 1,000-token steps for the five
    windows, feeding back the level told. Each level is reported exactly once, in rising order.
- **chat_store.rs:** `context_told` follows the branch on screen and starts over after a
  compaction; `insert_tool_result` stores the level with the note and clears it.
- **chat/turn_call.rs (the fake model harness),** replacing
  `past_half_of_what_fits_the_steps_first_result_ends_with_a_context_note`:
  - Crossing 50% of the assumed 128K window puts the note on the step's first result only; the
    next step at the same level gets none; crossing the next level gets the next note.
  - Past the soft point the turn compacts first; a conversation still past it after compacting,
    but under the hard point, goes on.
  - A chat without the `context` toolset gets no note.
  - The account's settings apply from the next call.
- **director.rs:** the defaults before any change, a `PATCH` of each field, a 400 just outside
  each range, and another account's settings untouched.
- **db.rs:** migration 51 gives existing rows `ContextLimits::DEFAULT`; the checks refuse values
  just outside the Rust ranges, and `context_note_tokens` on a non-result entry.
- **wiki.rs:** the manual-limits test holds the manual's numbers to the defaults.
- **Web:** `pnpm --filter @director/web check`; the panel's sentence from a small pure function,
  with a case in `apps/web/test/`.

**End to end, free.**
- **Setup:** a QA daemon on 127.0.0.1:7799 with its data folder under the scratchpad's
  `compaction/`, paid keys removed from its environment. A fake OpenAI-compatible model on 11538
  serves as Ollama (window assumed 128K).
- **The run:** the fake calls `wiki_list` on every step and reports `prompt_tokens` rising by
  6,000 a call from 50,000, then answers. It logs every request body.
- **Checks:**
  - The stored tool results carry notes at 64k, 76.8k and 89.6k (firm), each once, on the first
    step past each level; the turn compacts before the call past 96k.
  - Each logged request before the compaction repeats the previous one byte for byte, plus what
    came after.
  - After `PATCH /api/director {"context_warn_percent": 60}`, a second chat's first note is at
    76.8k.
  - `GET /api/sessions/:id/context` returns `compact_at_tokens` 96,000 and `warn_at_tokens`
    [64000, 76800, 89600].
- Stop everything started; never 7777.

**Paid, optional, only with your go-ahead at the time (under $0.25):** one chat on Claude Haiku
5.5 filled past 100k, to see that the note arrives once and whether the model then compacts at its
next natural break. It doesn't prove the 30% claim about quality.

## Steps

Each leaves `pnpm check` green, and is about 200 lines of diff or less.

1. **Schema (structural):** migration 51; `temp.step_notes.tokens`; `insert_tool_result` stores
   the level (today's note passes its estimate); the migration test. Behaviour unchanged.
2. **Levels by window, once each, and the soft forced point (behavioural):** `ContextLimits` with
   the defaults, the new `context_note` and `context_told`; the turn uses them; the pure, store
   and turn tests; the manual's line 5 and the wiki.rs check.
3. **The account's settings (behavioural):** `director::context_limits`, the four fields with
   validation, `Settings::context` read by the turn; `SessionContext::warn_at_tokens`; the API
   tests and the regenerated bindings.
4. **Web:** Settings → Director's fields and the context panel's sentence, with its test.
5. **Docs:** ARCHITECTURE.md's `context` entry and compaction paragraph; the module comments.

## Risks, rollback, observable changes

- **Earlier compactions.** The defaults compact every window at 75% or sooner: 1M chats at 750K
  instead of 872K, 128K chats at 96K instead of 111.6K. More summary calls, each counted in the
  spend; each is cheaper, being shorter. The settings tune it (100% restores today's point).
- **The 30% figure** is your premise, not measured here. The paid check only shows whether
  models act on the note.
- **Coordination:** `plans/ui-system.md` may restyle Settings → Director and the context panel;
  `plans/storage-limits.md` may take migration 51 first.
- **Rollback:** revert the commits. A build older than schema 51 refuses a database this build
  migrated, so rolling back on the box means a forward fix or the backup taken before the deploy.
- **Observable changes:**
  - **For the model:** the note's wording, and when it comes: once per level from the first
    level, not on every step past half of the forced point.
  - **Turns:** compact earlier; go on past the soft point when compacting can't help, instead of
    stopping, while under the hard one.
  - **API:** `/api/director` gains four fields, `/api/sessions/:id/context` gains
    `warn_at_tokens`, and its `compact_at_tokens` is the soft point.
  - **Code:** new TS bindings and migration 51. **UI:** Settings → Director's Context fields and
    the panel's sentence. **Manual:** the page's text. **Tests:** the replaced turn test.

## Follow-ups

- **A cheaper compaction call** (its own plan): send the chat's own request plus one message
  asking for the summary, so the provider's cache covers everything before it (Anthropic's cache
  read is a tenth of the input price). Or summarize on a cheaper model, at full price per token
  but a lower price. Either changes the forced point's room: a cache hit needs the summary's
  output to fit beside the whole context.

## Progress

- 2026-11-19: plan revised with your answers; building.
- 2026-11-19: steps 1-5 built on branch `compaction-warnings` (56b503f..f892f24, migration 51), not
  merged, pushed or deployed.
  - **Found and fixed on the way:** a chat whose `context` toolset is turned off after its branch
    froze its tools still sends `context_compact`, but can't run it; it was still told to compact.
    The note now needs the tool both sent and offered (test: watched it fail without the check).
  - **The settings UI** became a grid after the first screenshot showed the four rows cramped and
    wrapping on a phone (f4e64f8).
  - **Checks:** `pnpm check` passed (876 server tests). The free e2e passed on a QA daemon on 7799
    with a fake model on 11538, no paid keys:
    - chat 1 (defaults): notes at levels 64,000, 76,800 and 89,600, once each, the last firm;
      compacted before the call past 96k; the nine requests before it each the one before plus
      what came after; `/context` gave 96,000 and [64000, 76800, 89600];
    - `PATCH /api/director {"context_warn_percent": 60}`: chat 2's notes at 76,800 and 89,600; 101%
      refused with "context_compact_percent must be 50 to 100".
  - **Not run:** the optional paid check (needs your go-ahead).
