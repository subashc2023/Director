# Append-only requests: the tools freeze with the system prompt

Status: **approved, built** (2f9a85e, 98eb94e, dafd103) **and the paid check passed**, with both
open questions answered as proposed. Pushed, and deployed to TOWER's 7777 on 2026-11-15. Follows phase A
(`plans/harness-core.md`) and d125de3 (Claude's thinking goes back in every turn).

## Progress

- **Built as planned, with these differences:**
  - `ToolSpec` owns `String`s, not `Cow`s: nothing measurable is saved by borrowing.
  - `ToolSpec` itself serializes, so there is no separate `FrozenTool`; the stored JSON has the
    same shape.
  - The field is `ChatContext::tool_specs`: the flattened snapshot's `tools` flag already has
    the `tools` key.
  - `History` holds `frozen: Option<Frozen>` (`{ system, tools }`), and `chat_store::frozen`
    replaces `system_prompt`. One helper, `chat.rs`'s `request_head`, applies the fallbacks for
    the turn, the request view, the estimate and the context panel.
  - The re-freeze test un-hides a toolset, and a second test adds a chat's first folder.
  - A compaction's fresh system entry freezes this build's tools that are on, so it picks up a
    deploy's new wording and drops the tools that are off.
- **Steps:** 1 is 2f9a85e; 2 and 4 are 98eb94e, since freezing without the re-freeze would
  break turning a tool on; 3 is dafd103. The docs went with each.
- **Proof:** 510 tests pass; fmt and clippy are clean. Each of 8 mutants, one per part
  (frozen tools sent, the fallback, re-freeze, the thinking boundary, the compaction's freeze,
  tools off recorded, told, and cleared by a compaction), fails at least one test.
- **End to end, free** (`e2e-append-only.ps1`, a fake Ollama logging bodies):
  - calls 1 to 3 sent identical tools (1,023 characters) and system prompts, though `usage` was
    hidden before call 2;
  - call 2's message began "Tools off now, so calls to them are refused: get_budget";
  - adding a first folder before call 4 wrote one fresh system entry, with the file tools and
    without `get_budget`;
  - call 4's messages differ from call 3's only where the fresh prompt now holds the change.
- **Paid check, passed ($0.0018, session 5, Haiku 5.5 at effort high).** Session 4's turns 2 to 4
  without its first turn and compaction (`paid-check.ps1 -Short`), to stay under $0.01:
  - the call after hiding `calculator` read 11,669 tokens from the cache and wrote 51, where
    session 4's wrote 12,798 and read none;
  - the next request still sends `calculate`, and both earlier replies keep their thinking;
  - no warnings in the daemon log. The account doesn't enforce Claude's thinking check, so this
    shows the cache, not the check.

## Goal

Every model call of a branch sends what the call before it sent, plus what happened since. Then
two things never break:
- **Prompt caching** on every provider, since the tools come first in the cached prefix
  everywhere.
- **Claude's thinking.** Each block is bound to the system prompt, the tools and the messages
  before it.

Today only two things break that rule:
- **The tools array**, rebuilt on every call from the session's settings and this build's tool
  text. Hiding a toolset, adding a chat's first folder, or a deploy that rewords any tool changes
  it.
- **Compaction**, which is deliberate, explicit and rare.

Measured in the paid check (session 4, Haiku 5.5): hiding one toolset between turns made the next
call re-write all 12,798 tokens of its prompt, against 332 for the turn before. On an account that
enforces Claude's check (created from 2026-08-31), every call after a tools change is refused once
and resent without thinking, until the next compaction. The user's account doesn't enforce it,
which the same run showed.

## Assumptions and open questions

- **A deploy's new tool text waits.** Old chats keep the tool text frozen in their system entry
  until their next system entry (a compaction, or a tool turned on; see below), as the base
  prompt already does. Calls are still parsed and run by this build: arguments in an old shape
  get an error result the model can act on. *Question 1:* is that right, or should a deploy that
  changes tool text re-freeze each chat on its next message (one cache break per chat per
  deploy)?
- **A toolset hidden in the middle of a chat stays in that chat's request.** Calls to it are
  refused (they already are), and the model is told. It saves no tokens there until the next
  system entry. New chats, and branches that start after the hide, don't get it. *Question 2:*
  acceptable?
- **No new dependency, no migration.** The frozen tools go in the system entry's `context_json`.

## Options

1. **Freeze the tools in the system entry (pick).** Turning a tool off is told, and its calls are
   refused. Turning a tool on that isn't frozen writes a fresh system entry: one explicit break,
   as a compaction is. This works the same on every provider.
2. **Freeze the whole catalog from a branch's start.** Every tool is always sent and refused
   when off, so a re-freeze happens only when a build adds a tool. Rejected:
   - hidden toolsets would be shown to the model anyway, though hiding exists to keep them from
     it;
   - a chat without folders would offer file tools that can only fail.
3. **Claude's betas for append-only changes:**
   - `inline-tools-2026-09-15` appends a `tool_addition` or `tool_removal` message;
   - `compact-2026-09-04` is a server-side compaction whose kept turns keep their thinking.

   Not now: they help Claude only, need a Claude-specific history shape, and are betas. Option 1
   doesn't rule them out: a `tool_addition` could later replace the re-freeze on Claude.
4. **`prefix_mismatch_behavior: "drop_block"`**: the API drops stale blocks instead of refusing.
   Rejected: Anthropic's docs call it a stopgap, and it doesn't save the cache.

## Interfaces

```rust
// context.rs
pub struct ChatContext {
    #[serde(flatten)]
    pub snapshot: ContextSnapshot,
    pub texts: Vec<String>,
    /// On a system entry: the tools every call sends until the next system entry, as they were
    /// offered when it was written. Empty on a context entry, and on a system entry from before
    /// this change, whose calls send the tools offered now.
    #[serde(default)]
    pub tools: Vec<FrozenTool>,
}

/// A tool as a request sends it, kept word for word.
pub struct FrozenTool { pub name: String, pub description: String, pub parameters: Value }

pub struct ContextSnapshot {
    // ...as now, plus:
    /// Tools in the system prompt's frozen set that are off now: their toolset hidden, or no
    /// folder for them. Told to the model in the next message: "Tools off now: …".
    #[serde(default)]
    pub tools_off: Vec<String>,
}

// chat_completions.rs: a spec can now come from a stored system entry as well as from this build.
pub struct ToolSpec { pub name: Cow<'static, str>, pub description: Cow<'static, str>, pub parameters: Value }

// chat_store.rs
pub struct History {
    pub system: Option<String>,
    /// The newest system entry's frozen tools; `None` for one from before this change.
    pub tools: Option<Vec<ToolSpec>>,
    pub messages: Vec<Message>,
}
```

- **One request path.** The five places that call `tools::offered_specs` for a request
  (`chat.rs`: the turn, the request view, the estimate, the context panel, and new sessions) take
  the history's frozen tools, else the offered ones.
- **Claude's thinking boundary moves** from the newest compaction to the newest system entry,
  which covers both compaction and a re-freeze. `Native::after_compaction` is renamed for that.

## Tests

- **Tools off:** hiding a toolset between turns leaves the next request's `tools` byte-identical,
  and that request's user message says the tool is off. A call to it is refused, as now.
- **Tool on:** adding the first folder to a chat writes a fresh system entry whose tools include
  the file tools. Replies before it lose Claude's thinking, and replies after keep it.
- **Old data:** a branch whose system entry has no frozen tools sends the tools offered now.
- **A deploy's text:** a system entry with older tool text is sent as stored.
- Each test is watched failing with its step reverted.

**End to end, free.** A fake Ollama logs request bodies over three turns with a toolset hidden in
between. Check that the `tools` array is identical, the off note arrives, and adding a folder
re-freezes once.

**Paid, with your approval at the time (under $0.01).** Repeat session 4's turn 4 on Haiku 5.5:
the call after hiding a toolset should read the cache, where today it re-writes 12,798 tokens.

## Steps

1. **Structural:** `ToolSpec` owns its text (`Cow`), with tests unchanged.
2. **System entries freeze the tools,** and every call sends the newest system entry's tools.
3. **A tool turned off is told, not removed** (`tools_off`, the change text).
4. **A tool turned on that isn't frozen writes a fresh system entry,** and the thinking boundary
   moves to the newest system entry.
5. **Docs:** `ARCHITECTURE.md` and the module comments.

## Risks, rollback, observable changes

- **Size:** each system entry grows by the tools' JSON, about 2,300 tokens' worth (estimated
  from the paid check's first call). System entries are rare: a branch's start, compactions and
  re-freezes.
- **Rollback:** revert the commits. Older builds ignore the extra JSON fields, since neither type
  denies unknown fields, so stored entries stay readable.
- **Observable changes:**
  - the next-request view shows the frozen tools;
  - a hidden toolset stays in an open chat's request, refused;
  - the transcript gets a "System prompt" row when a tool is turned on;
  - `ContextSnapshot` gains `tools_off` (TS binding).
