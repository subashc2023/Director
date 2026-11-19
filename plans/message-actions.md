# Message actions: copy, edit, retry, versions

Status: built (2026-11-13) on branch `direct-providers`, after the provider work; `direct-providers` is
now the default branch. Daemon in a549359, UI in the commit after it. The user
asked for it directly ("every message should get a copy button…", "we need an edit button on user
messages for retries and forking, so arrows and numbers for the branches", "a retry button on user
messages"); as with direct providers, that request is the go-ahead and this file records the
decisions for review before merge.

## Goal

1. **Copy** on every message. On the Director's reply, a menu: **Copy** (the final answer only)
   and **Copy all** (its thinking too).
2. **Edit** a user message: the edited text becomes a new version of that message, and the
   conversation continues from it as a new branch. The old branch stays.
3. **Retry** a user message: the same text as a new version, so the Director answers again.
4. **Versions**: a user message with several versions shows `‹ 2 / 3 ›`; the arrows switch the
   conversation to that version's branch.

## Assumptions (no answer needed unless one is wrong)

- A "message" in the UI is a user message, or the Director's reply to it: everything between
  two user messages (possibly several model calls with tool calls). One copy control per reply.
- **Copy** copies the reply's last text (the final answer). **Copy all** copies, in order, each
  step's thinking and text; tool calls and results are not included (the request names thinking
  only). A user message gets a plain Copy: there is nothing more to copy.
- Thinking is shown collapsed above the reply's text, so what Copy all adds is visible. (Not asked
  for; without it Copy all would copy text the user has never seen.)
- Thinking is what the provider returns: OpenRouter's and Ollama's `reasoning`, Claude's thinking
  blocks. Many models return none, OpenAI returns none, and Claude 5.5 models return thinking
  text only when asked (`display: "summarized"`), which the daemon doesn't ask for yet: asking
  needs `thinking: {type: "adaptive"}`, which older Claude models reject and which turns thinking
  on for models where it is off by default.
- Retry and edit work on any user message, not only the last. Both are refused while a turn runs
  (409, as for any message). If the session waits for a tool approval, they answer the waiting
  call "not run" first, like a new message does.
- Switching versions is refused while a turn runs or a tool call waits for approval (409).
- Spend and the call list keep counting every branch: all of them cost money.

## Options

1. **Where a branch lives.**
   (a) Copy the conversation up to the edit into a new session ("fork to new chat"). Simple, but
   it is not what was asked: versions with arrows in place.
   (b) Branch rows (`chat_branches`) with entries tagged by branch. Two ways to find the path.
   (c) **A tree: each entry has a `parent_id`, and the session has a `head_id` (the newest entry
   of the branch on screen).** The transcript is the path from the head back to the root. An edit
   is a new user entry whose parent is the edited one's parent. Picked (c): one rule for every
   insert, and a version switch is moving the head.
2. **Keeping `head_id` right.** (a) Every insert function updates it, in a savepoint so a crash
   can't leave the head behind. (b) **An `AFTER INSERT` trigger moves the head to the new entry**;
   each insert names its parent (the head, or the edited message's parent). Picked (b): one
   statement per insert, atomic without a transaction, and no insert can forget it.
3. **Which branch a version switch shows.** The newest entry (highest id) under the chosen
   version, which is the leaf last written there. Remembering the last-viewed leaf per version
   would need more state for little gain.
4. **Thinking.** Stored in its own `thinking` column when the reply arrives, rather than derived
   from the stored native content when read: Ollama's needs no native content, and reading stays
   one column. Existing OpenRouter replies get theirs from their stored `reasoning_details`.

## Interfaces

Schema, migration 10:

```sql
ALTER TABLE chat_entries ADD COLUMN parent_id INTEGER REFERENCES chat_entries(id);
ALTER TABLE chat_entries ADD COLUMN thinking TEXT;
ALTER TABLE chat_sessions ADD COLUMN head_id INTEGER REFERENCES chat_entries(id);
-- Backfill: every existing session is one branch; head = its newest entry; OpenRouter replies'
-- thinking from their reasoning_details (reasoning.text and reasoning.summary items).
CREATE INDEX chat_entries_parent ON chat_entries (session_id, parent_id);
CREATE TRIGGER chat_entries_become_head AFTER INSERT ON chat_entries
BEGIN UPDATE chat_sessions SET head_id = NEW.id WHERE id = NEW.session_id; END;
```

Rust (`chat_store`): every query that reads "the transcript" (history window, entries page,
unanswered calls, repair, the context's last call) reads the path from the head instead of the
whole session.

HTTP API (ts-rs):

```ts
type ChatEntry =
  | { kind: "user"; id: number; text: string; created_at: string;
      versions: number[] }            // this message's versions, oldest first, itself included
  | { kind: "assistant"; ...as today; thinking: string | null }
  | ...;
type NewChatMessage = { text: string;
  version_of: number | null };        // store as a new version of that user message
// POST /api/sessions/:id/branch — show the branch of one version; 409 while running or waiting
type ShowBranch = { entry_id: number };   // a user entry of the session
// → SessionState (the session and the newest page of the new branch)
```

Errors: `version_of` or `entry_id` that isn't a user message of the session is a 400.

## Tests

- Migration 10: a version-9 transcript becomes one branch with the right parents and head;
  thinking backfilled from `reasoning.text`/`reasoning.summary`, not from encrypted details.
- Store: inserts chain and move the head; a version forks from the edited message's parent; the
  history, entries page, window, unanswered calls and repair follow the path only; `versions`
  lists siblings oldest first (roots included).
- Chat: edit and retry start a turn whose request carries the path only; switching shows the
  other branch and its newest leaf; 409s while running and while waiting; bad ids are 400; a
  waiting call is answered "not run" by an edit.
- Clients: `thinking` parsed from chat completions' `reasoning` and from Claude's thinking blocks.
- End to end on the database copy: edit, retry and switch in the UI with a free OpenRouter model
  and Ollama; copy and copy all from the menu; versions survive a reload.

## Steps

1. Daemon: migration 10, path-aware store, `thinking`, `version_of`, the branch route, tests,
   bindings.
2. UI: message actions (copy menu, edit, retry, version arrows), thinking disclosure.
3. Live check on the database copy, docs, commits.

## What the live check found (2026-11-13, a copy of the database, port 7787)

- Migration 10 on five real sessions: every message one version, transcripts unchanged, and 15
  earlier OpenRouter replies got their thinking back from stored reasoning details.
- In the UI, with a free OpenRouter model: Retry made `‹ 2 / 2 ›` with a new answer; Edit of an
  earlier message started a new branch; the arrows switched between both branches (each keeping
  its own nested versions), and the branch on screen survived a reload.
- Copy gave exactly the final answer; Copy all gave both steps' thinking and the answer; the menu
  closes after a choice. A real clipboard write wasn't confirmed: the app's built-in browser
  denies clipboard-write permission (the button then says "Copy failed").
- Ollama (`gpt-oss` 20B) returns its reasoning, which shows as thinking.
- At phone width the actions stay inside the transcript column.

## Touch screens: hold for the actions (added 2026-11-13)

The user asked for this ("we can get rid of the buttons underneath each message, as they will
just hold to open a dropdown").

**What it does.** On a screen with no mouse, `(hover: none) and (pointer: coarse)`:

- **Hiding.** The buttons under messages are visually hidden. They stay for screen readers, and
  show when a keyboard focuses them.
- **Holding.** Holding a message for 500 ms opens its actions in a sheet along the bottom of the
  screen. Moving more than 10 px, or a scroll, cancels the hold.
  - On a user message: Copy, Edit and Retry.
  - On a reply's text or thinking: Copy and Copy all.
  - Tool rows keep the browser's own behaviour.
- **Text selection.** Holding message text no longer selects it, so the sheet shows the text at
  the top, where it can be selected.
- **Version arrows.** They stay visible, since they're the only sign that versions exist.

**Decisions.**

- **Why not by width.** A narrow desktop window still has a mouse, and a tablet has none, so the
  query is about the pointer, not the 720 px breakpoint.
- **Why not a native menu.** Tauri's menus are desktop-only (`#[cfg(desktop)] pub mod menu` in
  tauri 2.12.5). Phones reach Director through a browser, and the desktop window has no IPC
  (ARCHITECTURE decision 5).
- **The sheet.** It's a `<dialog>` shown with `showModal()`, mounted only while open. Each user
  message owns its sheet, because Edit is that message's state. A reply's sheet belongs to its
  turn, like its copy menu.
- **Closing.** Esc, Back and the backdrop call `onClose` directly instead of waiting for the
  dialog's `close` event. In Chromium that event arrived about 900 ms after `close()`. A hold in
  that gap found the sheet still mounted, so it didn't open. That happened in 2 of 3 runs before
  this fix and 0 of 4 after.

**Checked**, in the built-in browser's phone emulation, with synthetic touch pointer events
(a QA daemon on port 7787 with a fresh data folder and a fake Ollama):

- Only a held, still touch opens the sheet. A short tap, a drag, a cancelled touch and a mouse
  hold don't.
- Android's `contextmenu` is suppressed.
- Edit, Retry, Copy, the copy failure path, the backdrop and Esc all work.
- At desktop size nothing changed.

**Not checked:** a real phone. The daemon only listens on loopback. iOS Safari's long-press
behaviour and Android's handling of the suppressed context menu need a device.

## Risks and rollback

- Migration 10 adds columns, an index and a trigger. Older builds refuse the newer schema, so a
  rollback needs the pre-upgrade copy of `director.db`.
- Every transcript read becomes a recursive walk from the head: O(path length), a few hundred to a
  few thousand rows, a few times per model call. Fine at this size; a materialized path or
  closure table is the upgrade if transcripts grow to hundreds of thousands of entries.
- Claude's thinking signatures cover the conversation before them. A branch is a new
  conversation from the fork on, so a new branch never replays thinking written for another.
