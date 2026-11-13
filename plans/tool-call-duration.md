# How long each tool call took

Status: **built 2026-11-13** as proposed (approved the same day; both open questions taken as
picked). The user asked for a tool call's second line to show "the response and how long the
response took". The two-line rows shipped without it (3056916) because nothing records it.

## Progress

- Step 1, 2bcf12e: migration 14 and `ChatEntry::ToolResult::duration_ms`.
- Step 2, bed3c86: `run_tool` measures; everything that doesn't run stores `None`. Twelve
  deliberate breakages (no time stored or read, a time on each kind of call that didn't run,
  microseconds, no saturation, time since the previous entry) each fail a test.
- Step 3, eeafbe4: the time at the end of the result line (`formatDuration` in `format.ts`).
- Step 4, end-to-end on the QA daemon (a copy of the database, fake Ollama): the copy migrated
  13 → 14 and its 40 older results show no time; a new turn with `calculate` on ask, each call
  allowed after 3 s or more, shows "<1 ms" on all four results, the `1 / 0` error included; the
  times survive a reload, stay on the first line of an opened row, and fit at 375 px.
- Seen in passing: the fake model restarts its call ids at 1, so in an old QA session its new
  calls took the results of earlier calls with the same ids. The page matches results to calls
  by id across the whole transcript. Anthropic, OpenAI and OpenRouter send unique ids; an
  endpoint that reuses them would show the same mismatch. Not part of this change.

## Goal

A tool result says how long the tool ran, and the chat shows it at the end of the result line
("2 ms", "1.4 s"). It survives a reload. A call that never ran (skipped, denied, unknown, cut
by Stop or a crash) shows no time.

## What exists today

- A result is one `chat_entries` row, `kind = 'tool_result'`, written by
  `chat_store::insert_tool_result` (`chat_store.rs:285`). It has `created_at` (SQLite's clock,
  milliseconds) and nothing else about time.
- Tools run in `chat::run_tool` (`chat.rs:1180`): `calculate` in memory, `get_budget` over the
  network, the `projects` tools inside the transaction that stores their result.
- Results that never ran are written by `skip`, `run_tool`'s early returns, `decide` on Deny
  (`chat.rs:619-626`) and `chat_store::repair` (`chat_store.rs:393`).
- The API's `ChatEntry::ToolResult` (`chat_store.rs:63`) has no duration; the web types come from
  ts-rs (`apps/web/app/bindings/ChatEntry.ts`).

## Assumptions

- Only the tool's own run counts: not the wait for the user's approval, not the wait for the
  database connection, not storing the result.
- Milliseconds are fine-grained enough to show. Under 1 ms shows as "<1 ms".
- Rows written before this change have no duration and show none.

## Open questions (my pick first)

1. Unit: whole milliseconds as `u32` (49 days at most; ts-rs maps it to `number`), or
   microseconds (`u32` caps at 71 minutes; `u64` becomes `bigint` in ts-rs, which serde doesn't
   send). **Milliseconds.**
2. Show the time on an error result that ran (`1 / 0`)? **Yes**: it ran.

## Options

**A. A `duration_ms` column on the result row, measured around the run (pick).**
`run_tool` times the tool and passes the time to `insert_tool_result`; every result that didn't
run passes `None`.
- For: exact, survives reloads, one nullable column, no new table, no change for other kinds.
- Against: a migration, so an older build refuses the database afterwards (see Risks).

**B. Derive it in the page from timestamps** (the reply's `created_at` to the result's).
- For: no schema change.
- Against: wrong for most calls. It counts the approval wait, the calls before it in the same
  reply, and database waits. The reply's timestamp is when the reply was stored, not when the
  tool started.

**C. Send it in `/live` only, not stored.**
- For: no schema change.
- Against: gone after a reload or for any earlier turn, and a fast tool runs within one `/live`
  batch (40 ms), so the page often never sees it. That's the same race the thinking fix
  worked around.

## Interfaces

```rust
// db.rs, migration 14. The CHECK from migration 4 can't be altered; a column CHECK can be
// added, and every existing row passes it (NULL).
"ALTER TABLE chat_entries ADD COLUMN duration_ms INTEGER
    CHECK (duration_ms IS NULL OR (kind = 'tool_result' AND duration_ms BETWEEN 0 AND 4294967295));",

// chat_store.rs
ToolResult {
    id: i64,
    tool_call_id: String,
    tool_name: String,
    output: String,
    is_error: bool,
    /// How long the tool ran, in milliseconds: not the wait for approval or for the database.
    /// `None` when it didn't run (skipped, denied, unknown, not approved, interrupted) or the
    /// result is older than this field.
    duration_ms: Option<u32>,
    created_at: String,
}

/// `ran_for`: how long the tool ran; `None` when it didn't.
pub fn insert_tool_result(
    conn: &Connection,
    session: i64,
    call: &ToolCall,
    outcome: &Outcome,
    ran_for: Option<Duration>,
) -> rusqlite::Result<()>
```

- The duration is stored as whole milliseconds, saturating at `u32::MAX`.
- `run_tool` starts a `std::time::Instant` just before each tool runs:
  - before `tools::calculate`;
  - before `tools::get_budget(...).await`;
  - inside the `db.call` closure, before `tool.run(&tx)`, so the wait for the connection doesn't
    count.
- `store_result` gains the same `ran_for` parameter. `skip`, `repair` and `decide` pass `None`.
- Web: `ToolRow` shows `formatDuration(result.duration_ms)` muted at the end of the result line,
  outside the part that's cut to fit, so it always shows.

## Tests

- `db.rs`: `migration_14_adds_tool_durations`. Version-13 rows (a user message, a result) migrate
  with `duration_ms` NULL. The CHECK refuses a duration on a non-result row and a negative one.
- `chat_store.rs`: a result stored with a duration reads back with it in `entries`, and one
  stored with `None` reads back `None`. `repair`'s "not run" results have `None`.
- `chat.rs` (the existing fake-model turn tests):
  - a turn that runs `calculate` stores a result with `Some` duration;
  - a skipped call (hidden toolset), a denied call and an asked-then-denied call store `None`;
  - an approved call's duration excludes the wait: the test waits 200 ms before approving, and
    the stored duration is under 200.
- Web: `typecheck` and the existing checks. No web test runner exists, so the row is checked in
  the browser.

## End-to-end check

On the QA daemon (port 7787, a copy of the database) with the fake Ollama endpoint:
1. Ask "calc".
2. Each `calculate` row shows a time after its result. `list_projects` shows one too.
3. Reload; the times are still there.
4. A session from before the migration shows its old results without a time.
5. With `calculate` on ask, allow after waiting a few seconds; the time stays under a second.

## Steps (each leaves `pnpm check` green)

1. Migration 14, the column read into `ChatEntry::ToolResult` (always NULL so far), the
   regenerated binding, and the migration test.
2. `insert_tool_result`/`store_result` take `ran_for`; `run_tool` measures, the rest pass
   `None`. Store and turn tests.
3. Web: the duration on the result line.
4. Browser check, then docs (`plans/` status).

## Risks, rollback and observable changes

- **The migration is one-way for older builds.** Once a daemon with this change opens a database,
  it is at version 14, and a build without it refuses to open it ("newer than this build's 13").
  Your real data folder migrates the first time your 7777 daemon restarts on this build. To roll
  back the code, revert steps 2 and 3 and keep step 1. Dropping the column instead would need
  migration 15.
- Observable:
  - the API's tool results gain `duration_ms` (number or null);
  - the database is at version 14;
  - the chat shows a time on results that ran.
- No change to what the model is sent, to costs, or to any other entry kind.

## Follow-ups (not in this change)

- A model call's duration (time to first token, total) would follow the same pattern on
  assistant rows, but it's a separate decision.
