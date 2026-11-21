# Hire asks: a manager's notes without asking, asks worded for the hirer, work that goes on after a deny

Status: approved 2026-11-21 with its picks (managers only; the user's deny of a hire goes on
too); steps 1-3 built on branch `hire-asks`; the free end-to-end check passed; the paid re-run
(2026-11-21) showed problems 1 and 2 fixed, and one ask from another cause; merged, pushed and
deployed 2026-11-21 01:46 UTC as director-0.1.0-008e447889 (Progress).

## Goal

Fix the three problems the unified Director's paid check found (plans/unified-director.md,
Progress, "Paid check"), each where it starts:

1. A manager reading its own notes had to ask.
2. The ask's reason misled the Director into denying the call.
3. The denial ended the manager's turn, so the Director had to brief it again.

## What happened

Run 2 of `unified/paid.mjs`: a QA daemon with no OpenRouter key; the Director (Haiku) hired
manager #2 in the notes-app folder.

1. The manager's first turn called `files_list` and
   `shell_run {"command":"if exist .director\\notes.md type .director\\notes.md"}`. Its type
   (`agent_types/manager.md`) says: "Keep what later work here needs to know in .director/notes.md
   in your first folder, and read it when a brief arrives". That line names no tool, and the file
   doesn't exist yet. `shell_run`'s own description already says "Prefer the file tools for
   reading and editing files", and Haiku still guarded the read with cmd's `if exist`, which
   PowerShell, the shell `shell_run` uses on Windows, doesn't even run.
2. Every `shell_run` is reviewed by the sentinel. With no key there was no review (`Stage::Unreviewed`,
   `Verdict::AskUser`, reason `sentinel::NO_KEY`), so the ask went to the hirer
   (`agents::wait`). `agents::ask_text` wrote: "Why it asks: the sentinel left it to the user: it
   wasn't reviewed: this chat's team has no OpenRouter key, which the sentinel needs." The same
   message tells the hirer to pass anything "touching secrets". The Director denied the call: "the
   reason it gave mentioned a sentinel and an OpenRouter key. I didn't want key-related content
   read into its context or reports."
3. `Chat::decide_for`'s deny (`chat/hiring.rs`) gave the call its error, wrote "Stopped: a tool
   call was denied by …", ended the manager's turn and sent its report up with nothing done. The
   Director re-briefed it: "Do not open, list or read anything under .director", which cut the
   manager off from its notes for good.

Found while tracing, the same class as problem 3: a Claude Code or Codex worker's next turn starts
from `harness_turn::unseen`, which passes on only "Denied by the user." and "not run…" results.
So a hirer's denial (`denied by …`) never reaches the CLI at all.

## Problem 1: the manager's notes

**Cause:** the type tells the manager to fetch a file on every brief, and leaves the tool to it.
`files_read` would have read the file without asking (`.director/notes.md` isn't a protected name,
`fs_scope::PROTECTED_NAMES`); the model reached for the shell anyway, past the hint that already
says not to.

**Options:**

- **A. Name the tool in the type:** "read it with files_read when a brief arrives (no file means
  no notes yet)". One line. It relies on the model following a hint like the one it just ignored,
  and it still costs a call per brief.
- **B. Tell a manager its notes in its prompt** (pick). At each checkpoint, read
  `.director/notes.md` in its first folder with `Op::ReadText`. Every machine already has that op,
  so no machine update. The notes go in the chat's part, as the Director's notes do in the
  account's. The type then says only to keep them current with `files_write` or `files_edit`.
  - Gains: nothing to read per brief, so no tool to pick wrong. It's the unified Director's own
    rule: prompt data is read at checkpoints.
  - Costs:
    - a second machine round trip at a manager's checkpoints (not per message: those happen only
      at checkpoints now);
    - a snapshot field and its "Reloaded" name;
    - a Prompt-tab piece;
    - about 200 lines with tests.
  - The manager's own edits wait for its next checkpoint, as an AGENTS.md edit does. It knows what
    it wrote, and a compaction tells it the file as it is then.
- **C. Keep a manager's notes on the server,** as a wiki page per project. Rejected: a folder has
  no project id that survives a move or a second machine, and the notes would leave the
  repository they're about.

**Open question:** told to managers only, in the chat's part (pick), or to every agent in that
folder, in the project's part? The second lets workers read the project's notes too, and keeps the
project part the same for the manager and its workers, so the cache serves them all. But it reads
the file for every chat with folders, and goes beyond the fix.

**Details of B:**

- Cut at `notes::MAX_NOTE_CHARS` (6,000) with a marker, as a long note is.
- No file: "none yet, keep them in …".
- Another refusal (binary, not UTF-8): its reason, in one line.
- The machine offline: what `load_folders` does now (the branch keeps what it had).
- **Assumption to check in step 3:** a manager running as Claude Code or Codex reads its folder
  itself, so it isn't told the notes in its prompt; if the type text reaches such a manager, its
  wording must still hold for it.

## Problem 2: the ask's reason

**Cause:** `agents::ask_text` words "Why it asks" for the user, wherever the ask goes:
- "the sentinel left it to the user", when the hirer decides it;
- the unreviewed reasons name the cause (no key, no team, an error), which only the user can fix.

**Fix:** word it by the review's stage, for the hirer:

| Review | "Why it asks:" |
| --- | --- |
| `Stage::Unreviewed` | "shell_run calls are reviewed first, and no review could be made." The cause is left out. |
| `Stage::Review`, left to a person | "the sentinel's reviewer didn't decide it: {reason}." |
| none (the tool's policy) | unchanged: "its tool settings ask before each {tool}." |

**Unchanged:**
- The user's ask card (`HeldAsk.review` on the Agents page) keeps the review and its full reason,
  since the user can add the key.
- `NO_KEY` itself stays, for the same reason.

## Problem 3: a deny ends a hire's turn

**Cause:** `decide_for`'s deny copies the user's deny in their own chat (`Chat::decide`). There,
ending the turn is right: the user is in the chat to say what next. A hirer isn't in its hire's
chat, so it gets an empty report and has to brief again. The sentinel's own deny already lets the
turn go on (three in a row end it).

**Fix:** a hire's denied call gets the denial as its result, and its turn goes on:

- **The call's result:** "Denied by {who}: {note}. Don't work around this: take another approach,
  or say why in your report." This has the shape of `tool_calls::denial`, and one function writes
  it for both deny paths.
- **The reply's later calls:** "not run: an earlier call was denied", unchanged.
- **The hire's chat** gets the notice "Denied by {who}: {note}", as an allow writes "Allowed by …".
- **The hire's turn starts again** from those results (`Start::Message`, whose doc changes to "a
  message, or a denial's results, just stored"). It counts toward the agent-turn limit as an
  allowed call does.
  - If the hire is paused, or its tree has run its 100 turns (by default) since you last wrote,
    the turn ends and it reports, as today.
  - Nothing goes to you, since a deny needs no one's OK.
- **The hirer's result:** "Denied: {asker} has your note as the call's error and goes on; its
  report comes back as usual."
- **A Claude Code or Codex hire:** its turn ended when it asked. `unseen` now passes on the
  denial's result too ("Your call X wasn't made: Denied by …"), so the restarted turn tells the
  CLI.

**Open question:** does your own deny of a hire's call (on the Agents page) also let it go on?

- **Pick: yes.** You aren't in the hire's chat either, and otherwise its hirer re-briefs. To stop
  a hire, use Stop or Pause.
- Your deny in a chat you started still ends its turn.

**Loops:** a hire that asks again after a deny waits for its hirer again each time. The agent-turn
limit and the budgets bound that, as they do for allows.

## Interfaces

- `agents::ask_text(conn, asker, call) -> String`: the same signature; "Why it asks" by stage.
- `tools::Ruling::Deny`'s doc and `agents_decide`'s description: "deny gives the call an error
  result with your note, and the agent's turn goes on from it".
- `chat::denied(by: &str, note: Option<&str>) -> String`: the denied call's result, for both
  deny paths and `harness_turn::unseen`.
- `Chat::decide` (a hire's call) and `Chat::decide_for` (`Ruling::Deny`): write the results and
  the notice, then start the hire's turn, or end it as today when it is paused or over the limit.
- `ContextSnapshot::manager_notes: Option<ManagerNotes>` (its path and whether it was cut; serde
  default, so older entries read as none) and `ChatContext::manager_notes_text: Option<String>`.
  The chat's part tells them, and `context::reloaded` names the file ("notes in …").
- `agent_types/manager.md`: the notes line says they're told at checkpoints and to keep them
  current with `files_write` or `files_edit`.

No schema migration (the snapshot is JSON in the system entry), no new dependency, and no machine
update.

## Tests

Each test lives in the file it tests and fails on revert:

1. **`agents.rs`**
   - New: an unreviewed ask's "Why it asks" says no review could be made, and doesn't say "key",
     "OpenRouter" or "the user".
   - `an_ask_quotes_the_sentinel_s_reason_with_one_period` gets the new wording for a reviewed
     ask (an agreed change).
2. **`chat/hiring.rs`**
   - New: a hirer's deny gives the hire the note as the call's error, and its turn goes on to an
     answer. It reports once, and the hirer's result says it goes on.
   - The test that expects "Stopped: a tool call was denied by director #1 (test)" changes with
     it (an agreed change).
   - New: a paused hire's deny ends its turn and it reports, as before.
3. **`chat/messages.rs`**
   - New: your deny of a hire's call lets its turn go on.
   - Unchanged: `denying_a_waiting_call_answers_it_and_the_rest_without_a_model_call`, your
     deny in your own chat.
4. **`chat/harness_turn.rs`**
   - New: `unseen` passes on an agent's denial.
5. **`chat/prompt.rs`**
   - New: a manager is told its first folder's `.director/notes.md` in the chat's part, and a
     worker in the same folder isn't.
   - New: a missing file tells "none yet".
   - New: a changed file waits for the next checkpoint and is named when reloaded.

**End to end, free:** the QA daemon on 7797 with the fake model, as `unified/e2e.mjs` runs.
- A manager hires a worker whose `shell_run` asks. The manager denies it with `agents_decide`.
  The worker's turn goes on and reports once.
- The ask's text has the new wording.
- A manager started with a `.director/notes.md` in its folder shows the notes in its Prompt tab
  and in its system entry.

**End to end, paid** (~$0.01 on Haiku, with your OK): run 2 of `unified/paid.mjs` again. The
manager should make no call to read its notes, and nothing should ask.

## Steps

Each step leaves `pnpm check` green, and each is about 200 lines or less.

1. **The ask's reason, by stage** (problem 2): `agents.rs`, its tests, and the manual's Asks
   section if it quotes the reason.
2. **A hire goes on after a deny** (problem 3):
   - `chat.rs`, `chat/hiring.rs`, `chat/messages.rs`, `chat/harness_turn.rs`, `tools.rs`, with
     their tests;
   - `docs/manual/roles-and-hiring.md` (deny: "its turn goes on");
   - `docs/ARCHITECTURE.md` (Ask, Asks go up).
3. **A manager is told its notes** (problem 1): `context.rs`, `chat/prompt.rs`,
   `chat/prompt_view.rs` (the Prompt tab's piece), `agent_types/manager.md`, with their tests,
   and the docs on prompt parts.
4. **The free end-to-end check**, then the paid one with your OK. The results go in Progress.

Pushing and deploying wait for your OK, as always.

## Risks, rollback and what you'll see

- **A hire that goes on after a deny may try a workaround.** Its result says not to, as the
  sentinel's does. The agent-turn limit and its budget bound the rest.
- **Your deny of a hire no longer stops it** (if you pick yes above): use Stop or Pause for that.
- **Frozen tools keep the old wording.** A chat's system entry freezes its tools, so an existing
  hiring chat keeps the old `agents_decide` description ("its turn ends") until its next
  checkpoint. The behavior is the new one either way.
- **A manager's checkpoint makes one more machine round trip.** An offline machine is handled as
  today.
- **What you'll see:**
  - the hirer's ask message and its result text;
  - "Denied by …" notices in a hire's chat, where "Stopped: a tool call was denied by …" was;
  - hires that go on after a deny;
  - a manager's Prompt tab listing its notes.
- **Rollback:** revert the commits. Nothing is stored that an older build can't read: the new
  snapshot field is skipped by older builds, as other added fields are.

## Progress

- **Step 1** (c414e01): "Why it asks" by the review's stage. One wording change from the plan:
  "the call is reviewed before it runs, and no review could be made", not "shell_run calls are
  reviewed first", since Autopilot and protected writes send other tools to the sentinel too.
- **Step 2** (ef4f360): a hire's turn goes on after a deny, from its hirer or the user.
  - `tool_calls::denied` writes the result; the hirer's deny reserves the hire's slot first, as
    an allow does ("busy; decide once its turn ends" while its turn ends).
  - A paused hire, or one past the unattended turns, ends as before; the hirer's result says why.
  - The planned `messages.rs` test already existed in `wake.rs`
    (`a_worker_whose_waiting_call_is_denied_reports_and_wakes_its_foreman`): it changed with the
    agreed behavior instead of a new one.
- **Step 3** (7914e63): a manager is told its notes.
  - Read with `Op::ReadText` after the folders' read succeeds; when that fails, the branch keeps
    the notes it had, as it keeps the instruction files.
  - One change from the plan: a file that can't be read, a missing one included, shows the
    machine's own reason (".director/notes.md does not exist") rather than a "none yet" of the
    server's, which would mean matching the machine's error text.
  - Assumption checked: harnesses run only workers (`harness_hire`), and a CLI chat isn't told a
    type's text unless hired, so no CLI manager gets the notes line.
- `pnpm check` passed after each step (957, 959, 962 Rust tests; 93 web tests; both builds).
- **Step 4, free end to end** (2026-11-21): a QA daemon on 7797 with a fresh data folder, the
  fake model as Ollama and no OpenRouter key (scratchpad `hire-asks/`: `e2e.mjs`,
  `fake-model.mjs`, `qa-daemon.ps1`). Four checks passed:
  - A manager started in a folder with `.director/notes.md` gets the notes in its chat's part,
    and the type's new line. The Prompt tab lists `.director/notes.md` (up to 6,000
    characters) among each chat's pieces.
  - It hires a worker, whose `shell_run` can't be reviewed. The ask reads "Why it asks: the call
    is reviewed before it runs, and no review could be made." with no key named.
  - The manager denies it with a note. The worker's call gets "Denied by manager #1 (Hello.):
    Not with the shell. Don't work around this: take another approach, or say why in your
    report.", with the notice "Denied by manager #1 (Hello.): Not with the shell."
  - The worker's turn goes on to an answer and one report. The manager's result reads "Denied:
    worker #2 (List the files) has your note as the call's error and goes on; its report comes
    back as usual."
- **Step 4, paid re-run** (2026-11-21, with your OK): run 2 of `unified/paid.mjs` with three
  more checks (scratchpad `hire-asks/paid.mjs`, log `hire-asks/paid.log`). Claude Haiku 5.5, a
  QA daemon on 7797 with no OpenRouter key, the QA machine qa-desk. $0.0051 over 10 calls.
  10 checks passed, 1 failed:
  - Problem 1, fixed: manager #2 was told "Your notes, .director/notes.md in your first folder,
    weren't read: .director/notes.md does not exist." and made no call to read them.
  - Problem 2, fixed: its one ask read "Why it asks: the call is reviewed before it runs, and no
    review could be made." The Director allowed it: "Read-only recursive listing of the
    notes-app folder, which your brief asks you to survey before writing README.md."
  - Problem 3 wasn't exercised (nothing was denied); the tests and the free walk cover it.
  - **Failed, "nothing asks":** the ask came from another call. In its first turn, beside
    `files_list {"path":"."}`, the manager called `shell_run {"command":"dir /s /b"}`, cmd's
    recursive listing, though `shell_run`'s description says PowerShell on Windows and the
    prompt lists qa-desk as windows. With no OpenRouter key the call couldn't be reviewed, so it
    asked; once allowed, PowerShell refused it ("Cannot find path 'C:\s'"). The manager went on
    with `files_read` and wrote README.md, and the Director answered.
  - Not fixed here: `files_list` lists one directory, so a model that wants the whole tree
    reaches for the shell. On a team with an OpenRouter key the sentinel reviews such a call
    instead of asking.
- **Merged** (2026-11-21, with your OK): `direct-providers` fast-forwarded from f9974d9 to
  eab3212, the tree step 3's `pnpm check` passed on plus this plan.
- **Deployed** (your "Push and deploy", 2026-11-21). Pushed f9974d9..008e447. Release
  director-0.1.0-008e447889, whose binary has the new ask, deny and notes texts. Before: schema
  58, 21 chats, none running or waiting, nothing queued, no timers, every shell job ended.
  `upgrade.sh` at 01:46:25 UTC, snapshot `/var/backups/director/pre-upgrade-20261121T014625Z.db`.
  After: both units active, schema 58, `integrity_check` ok, `foreign_key_check` empty, 21
  chats, 474 entries, 1,181,460 bytes, both machines linked again, no warning in the log, the
  public health check 200. No migration and no machine update (`Op::ReadText` was already on
  every machine). Rollback: point `/opt/director/current` at director-0.1.0-2fc313afc3 and
  restart; the schema is the same.
