# Unified Director: no folder for the Director, a manager per project, prompt data at checkpoints, the Agents page as cards

Status: approved 2026-11-20 with every pick as written; being built.

## Goal

From the request, four changes and one review:

1. **The Director works only without a folder.** A chat you start that gets a folder becomes that
   project's manager.
2. **Each agent's AGENTS.md comes from its own folder,** as a part of the prompt of its own.
3. **Prompt data reloads only at checkpoints.** Instruction files, notes, the wiki's index, skills,
   agent types and the machines' About lines are read when a system prompt is written (a
   compaction, or a change you make to the chat), never between two of them.
4. **The Agents page becomes one card per manager:** the full width, colour, and more on each card.
5. **A review of the cache, prompt, conversation and transcript setup,** with what to change.

## One correction to the premise

Today a changed AGENTS.md doesn't miss the cache. `chat_store::refresh_context` appends a "The
chat's context changed" entry ahead of the next message and leaves the system prompt as it was.

Your rule still pays, for three other reasons:

- **Double text:** the whole changed file is sent a second time and stays in the conversation
  until the next compaction.
- **A round trip on every message:** each message and each wake (a report, a timer) first asks
  the machine for the folders' files (`Op::LoadContext`), before its turn can start.
- **One rule:** "the prompt changes at checkpoints" is easier to reason about than a system prompt
  plus a trail of corrections.

## What's there now

### Right already

- **Append-only requests.** Each system entry freezes the system prompt and the tools, word for
  word, so a conversation's request only grows (`plans/append-only-requests.md`).
- **Three cached parts on Claude.** The system prompt goes as three parts, most stable first:
  Director's, the account's, the chat's (`context::system_parts`). On Anthropic and OpenRouter's
  Claude, the end of each but the last is a cache breakpoint, plus the top-level one for the
  conversation.
- **A cache key per conversation:** OpenRouter's `session_id` and OpenAI's `prompt_cache_key`.
- **Cached compaction.** The summary call is the turn's next request plus one message, so it reads
  the cache (`plans/cheap-compaction.md`).
- **Nothing is cut.** `history_search` and `history_read` reach what came before a summary.

### Wrong, or not measured

1. **Every message and wake reads the prompt data** and appends any change in full (above). Part 1
   fixes this.
2. **The chat's part starts with lines unique to the chat.** `context::chat_blocks` puts "Hired by:
   agent #id" and the date first, then the folders' instruction files. So a second agent in the
   same folder can't read those files from the cache: its prefix differs before them. Part 3 fixes
   this.
3. **The cache lives 5 minutes.**
   - When you reply after 5 to 60 minutes, the next call writes the whole conversation again at
     1.25× the input price.
   - A 1-hour lifetime costs 2× on every write instead. On Fable 5.x, a keep-alive request is
     cheaper than either (`claude-api` skill, prompt caching).
   - How often your gaps fall in that window, and what the re-writes cost, is unmeasured. Each
     call stores `cached_tokens` and `cache_write_tokens`, so it can be measured. Part 5 does that.
4. **Some changes re-read the whole conversation, silently.**
   - Changing a chat's model or thinking level mid-chat re-reads it: caches are per model, and on
     Claude a top-level effort change invalidates the messages' cache.
   - Nothing on screen says so. This is a follow-up.
5. **A fresh system prompt also drops the earlier replies' thinking**
   (`Native::after_prefix_change`). So checkpoints should stay rare, and come from deliberate acts.

### The Agents page, as it renders on director.subash.us

- **Narrow:** a 760 px column (`main:not([data-fill]) > *`) on a 1512 px window, so two thirds of
  the page is empty.
- **Tags broken mid-word,** into "Directo/r", "papercut-/fixer" and "worke/r". The row wraps
  anywhere (`.board-row { overflow-wrap: anywhere }`) and the title takes the width.
- **Long titles.** Titles are the briefs' first lines, cut mid-word with "…": the Director seldom
  gives `agents_delegate` a `title`.
- **All grey.**
  - A status shows only as a word in the meta line.
  - A report shows one line, cut, as raw markdown (`**Review: …**`).
- **Facts missing:** no project or folder on a row, and no context or cache figures.

## Assumptions

- **A project is a folder.** A manager's project is its first folder on its machine. Two chats on
  one folder are two managers with the same project colour.
- **Your agents note stays everywhere.** It is your standing instructions, like a global
  CLAUDE.md, and stays in every agent's account part. The folder's AGENTS.md is the project part
  and wins where they differ, as the prompt says today.
- **A manager you start uses your tool settings,** the Director's, as every chat you start does
  today.
- **A manager you start is told what a hire is told:** the agents and environment notes. The
  notes tools, and the soul, user and memory notes, stay the Director's.
- **An edit to AGENTS.md mid-chat waits.** The agent sees it at its next checkpoint, and Compact
  reloads it now.
- **A change you make to a chat's role, machine, folders or tools is a checkpoint.** It writes a
  fresh system prompt with everything reloaded: one cache miss, which you chose.
  - Today a later folder change is appended instead.
  - This is simpler, and with the Director folderless, a folder change is rare.

## Open questions (my pick first)

1. **What does adding a folder do?**
   - **The chat itself becomes the project's manager** (my pick).
   - Or the Director chat stays and hires a manager into the folder, and you're taken to its chat
     (option 1B below).
2. **What does removing a manager's last folder do?**
   - **It makes it the Director again** (my pick).
   - Or it is refused.
3. **What happens to today's Director chats with folders?**
   - **They become managers at the migration** (my pick). Their next message writes them a
     manager's prompt, and they lose the memory notes.
   - Or they stay as they are until their folders change.
4. **How long should the cache live?**
   - **Measure first** (Part 5, my pick).
   - Or switch the chats you start on Claude to the 1-hour lifetime now.
5. **May the Director brief a manager you started?** Not in this plan (my pick). It crosses trees:
   whose allowance pays, and where the report goes.

## Options and picks

### 1. What a folder does to a chat you start

- **A. The role follows the folders (my pick).** No folder: the Director. Folders: a manager, top
  of its own tree, with an allowance per message as every chat you start has.
  - **Cost: a schema rebuild.** Migration 30's CHECK says a top-level chat is the Director or a
    plain chat: `(parent_id IS NULL) = (role IS NULL OR role = 'foreman')`. SQLite can't alter a
    CHECK, so `chat_sessions` is rebuilt (step 4).
  - **Most top-level rules already read `parent_id IS NULL`,** not the role: the allowance
    (`budget::own`), star and archive, Autopilot, and the tool settings (`sessions.rs:576`).
- **B. The folder hires a manager.** The Director chat keeps no folder and hires a manager into
  it, and the app opens the manager's chat.
  - No schema change.
  - But every project chat is two chats, the manager's lifetime budget runs out on a long project,
    and its asks go to a Director chat you never use.
- **C. Keep `foreman` stored, and act as a manager when there are folders.** No schema change, but
  the stored role would then be wrong, and every check would have to read two fields. Rejected.

### 2. When prompt data reloads

- **A. At checkpoints (my pick).** A checkpoint is anything that writes a system entry:
  - a branch's first message;
  - a compaction, whether automatic, by hand or by `context_compact`;
  - a change you made to the chat's role, machine, folders or tools on.

  Between checkpoints, only the date and tools turned off arrive, as one-line context entries.
  Neither needs a read.
- **B. As today:** read at every message and wake, and append any change.
- **C. A also when the cache has gone cold** (idle past its lifetime), since the next call pays for
  a full write anyway. Rejected:
  - a fresh prefix also drops the earlier thinking;
  - providers' lifetimes differ and aren't reported, so "cold" would be a guess.

### 3. Where AGENTS.md goes in the prompt

- **A. Four parts (my pick):** Director's | the account's | the project's | the chat's.
  - The project's part holds the folders' instruction files, their skills and their agent types.
  - The chat's part holds this chat's lines (computer, folders, hirer, date), the team wiki's
    index, and the team's skills and types: those whose names the folders' don't take, as today.
  - Claude allows four cache breakpoints, so the three part ends plus the conversation's fit
    exactly.
  - A worker of one type hired twice into one folder then reads the project's files from the
    cache. The first is cached apart from the per-chat lines that follow.
- **B. Keep three parts, and only move the chat's lines after the files.** One breakpoint fewer.
  But then the team's index and skills sit between the files and the per-chat lines, and a change
  to the index misses the files' cache too.

### 4. The cache's lifetime

**Measure first (my pick).** With your OK, run a scratch query over a copy of the box's database
(TOWER's nightly snapshot; it is your data, outside the repo). For each chat you started, over 30
days, it counts:

- the gaps of 5 to 60 minutes between one call and the next;
- the `cache_write_tokens` of the call after each gap.

Then decide here:

- **The 1-hour lifetime on Claude, for chats you start.** Both the system markers and the
  conversation's would take it, as the API requires longer lifetimes first. Pick this if the
  re-writes cost more than the extra 0.75× on every write.
- **Or a keep-alive on Fable models,** as the API docs advise.
- **Or neither.**

Hires run back to back, so 5 minutes suits them either way.

### 5. The Agents page

- **A. Cards in a grid (my pick).**
  - One card per manager, yours or hired, and one per Director chat with agents. Workers are rows
    inside their hirer's card.
  - The full width, with "Needs you" first.
- **B. Keep the tree, and fix the width and the wrapping.** Smaller, but not what you asked for.

A card, wide:

```
┃ Director                             ■ Working
┃ C:\dev\Director · TOWER
┃ Fix the flaky kernel test
┃ manager · claude-haiku-5.5 · yours
┃ $0.04 of $2.00 ▕██░░░░░░░░▏
┃ context 31% ▕▓▓▓░░░░░░░▏   cache 94%
┃ ─ 3 agents ─────────────────────────────
┃ ■ reviewer  Review the CRLF fix   $0.003
┃ □ worker    Run the test suite    $0.010
┃ The fix is up as a draft pull request: …
┃ (the last report, three lines, as markdown)
┃ 17 min ago
```

- **Colour, inside the UI system's rules** (`plans/ui-system.md`):
  - Status tones stay as they are: `info` for Working, the accent for Needs you, muted for paused
    and waiting.
  - The left edge is the project's colour: one of the four `glow-*` tokens, picked by a hash of
    the folder's path. The theme test then holds each `glow-*` at 3:1 or more against `surface`,
    the bar for a non-text mark.
  - The budget meter is `success`, and `danger` once spent.
  - The context meter uses the Config tab's `seg-*` colours.
  - Square, no radius, the one monospace face, as everywhere else.
- **Wrapping:**
  - Titles end after two lines, with an ellipsis.
  - Paths wrap anywhere.
  - Tags never wrap (`white-space: nowrap; flex: none`).
  - Reports show three lines, rendered by the markdown view replies use.
- **Width:** a grid of `repeat(auto-fill, minmax(min(100%, 24rem), 1fr))` with the page's 16 px
  gutter. That is one column on a phone.
- **Short titles:**
  - `agents_delegate`'s `title` becomes required: a few words, at most 60 characters.
  - A call from an older frozen tool list without one gets the brief's first line, cut at a word
    boundary before 48 characters.

## Interfaces

```rust
// sessions.rs
/// The role of a chat you start: the Director without folders, its project's manager with them.
pub fn top_role(folders: &[String]) -> Role;

// context.rs
pub struct SystemParts {
    pub fixed: String,
    pub yours: String,
    /// The folders' instruction files, skills and agent types: the same for every agent of one
    /// kind in that folder.
    pub project: String,
    pub chat: String,
}

impl ChatContext {
    /// Takes `earlier`'s prompt data in place of this one's, which wasn't read: its instruction
    /// files, notes, the wiki's index, the machines, skills and agent types. Between checkpoints
    /// only the settings reach the model.
    pub fn carry_from(&mut self, earlier: ChatContext);
}

pub struct ChatContext {
    // …as now, plus:
    /// On a system entry: what changed since the branch's previous one, by name ("AGENTS.md in
    /// C:\dev\Director", "the memory note"), for the transcript. Never sent to the model.
    #[serde(default)]
    pub reloaded: Vec<String>,
}

// chat_store.rs
/// Whether `now` (the chat as its settings give it, read from nothing) makes the branch's next
/// message a checkpoint: it has no system entry yet; `now`'s role, computer or folders differ from
/// its newest system or context entry's; or `now` offers a tool its newest system entry didn't
/// freeze. `refresh_context` makes the same decision with the same function.
pub fn is_checkpoint(conn: &Connection, session: i64, now: &ChatContext) -> rusqlite::Result<bool>;

pub struct NewCompaction {
    // …as now, plus the prompt data read for the fresh system entry, and why the folders
    // couldn't be read, if they couldn't (then the branch keeps the files it had, as today):
    pub context: ChatContext,
    pub unread: Option<String>,
}

// agents.rs
pub struct BoardAgent {
    // …as now, plus:
    pub folders: Vec<String>,
    /// The prompt tokens of its newest call since its last compaction, and its model's window
    /// (filled by the handler, as the context panel finds it); `null` before any call.
    pub context: Option<BoardContext>,
    /// The share of its last 20 calls' prompt tokens read from the cache; `null` before any call.
    pub cache_share: Option<f32>,
    // `last_report`: its first paragraph, cut at 600 characters (was the first line, 200).
}
```

`GET /api/agents` lists every manager you started, even one with no agents, and every Director
chat with agents, as it lists them now.

**Migration 57** rebuilds `chat_sessions` with the role rule:

- `foreman` only at the top;
- `manager` at the top or hired;
- `worker` only hired.

Every other column, CHECK, index and trigger stays as it is. To do it safely:

- The runner runs migrations with foreign keys off, as SQLite's documented table rebuild requires.
  With them on, dropping the old table would cascade-delete every entry.
- `PRAGMA foreign_key_check` must come back empty before the commit, and foreign keys go back on
  after.

**Migration 58** turns each chat at the top with folders into a manager. It is in step 5, with the
code that reads it.

Web:

- `agents.tsx` gains `AgentCard`.
- A pure `projects.ts` holds `projectHue(path): 1 | 2 | 3 | 4` and `cards(board): Card[]`, with
  `node --test` tests, as `status.ts` has.

## Tests and the end-to-end check

### Part 1 (prompt data at checkpoints)

**New tests:**

- **AGENTS.md waits for a compaction.** A changed AGENTS.md, then a message: no context entry, and
  the fake machine is asked for no folders. Then a compaction: the fresh system entry holds the new
  text, and its `reloaded` names the file.
  - This fails on revert: the old code appends the change and makes the call.
- **The same for a note, the wiki's index and a machine's About line,** in one test.
- **An offline machine at a compaction:** the fresh system entry keeps the old files and says why.
- **A folder change is a checkpoint:** the next message writes a fresh system entry with the new
  folder's files.

**Tests whose expected result changes** (agreed behavior changes):

- `a_folders_instructions_and_skills_are_in_the_prompt_and_a_change_comes_later`;
- `a_chat_is_told_its_teams_wiki_index_and_its_changes`;
- `a_note_is_in_every_chats_prompt_and_its_change_reaches_each_at_its_next_message`;
- `the_users_machines_are_in_a_chats_prompt_and_an_about_change_reaches_it`.

  Each now asserts the change arrives with the next compaction's system prompt, not the next
  message.
- `a_folder_change_reaches_the_model_with_the_next_message_and_the_prompt_stays`. The prompt no
  longer stays: a fresh system entry comes instead.
- The `chat_store` tests that append a file as a context entry (around `chat_store.rs:2795`).

### Part 2 (the Director has no folder)

- **The migration test.** Start from a database at 56 with a top-level chat with folders and a
  hire under it, and one without folders. After 57 and 58:
  - every table keeps its row count;
  - `foreign_key_check` and `integrity_check` are clean;
  - the roles are as above;
  - the CHECK refuses a hired `foreman` and a top-level `worker`.
- **A chat started with a folder is a manager:**
  - its system prompt has the manager's text and none of the Director's;
  - it is told the agents and environment notes;
  - it is offered the agents tools and not the notes tools;
  - its allowance renews with each message.
- **The first folder makes a Director chat a manager,** with a fresh system entry. Removing the
  folders makes it the Director again.
- **Asks:** a manager's own asks go to you, and its hires' asks go to it.

### Part 3 (the project part)

- **The parts and their breaks.**
- **Two workers of one type in one folder** send identical bytes up to the project's breakpoint.
  This is checked on the request bodies the fake endpoint records: three system blocks, cached at
  their ends.

### Part 4 (the Agents page)

- **The board:** its new fields, and a manager you started with no agents listed.
- **`agents_delegate`'s title:** required, and the frozen-spec fallback.
- **Web:** the hue and card tests, and the theme test's contrast check for `glow-*`.

### End to end (free)

**Setup:**

- A QA daemon on port 7797 with its own data folder; never 7777, never the real data.
- The scripted fake model, as `autopilot/paid-model.mjs` was.
- Scratch folders on this computer.

**The walk:**

1. Start a chat with no folder: the Director.
2. Start one in a scratch folder with an AGENTS.md: a manager whose prompt shows the file.
3. Edit the file and send: no reload.
4. Compact by hand: the compaction's row says "Reloaded: AGENTS.md".
5. Hire a worker from the manager.

**Screenshots:** the Agents page at 1512 and 375 px, dark and light, in headless Edge.

**Paid check, asked for when step 6 is done:** one Director turn asking for work in a folder, to
see it hire a manager with a machine and folders. About $0.05 on Haiku.

## Steps

Each step leaves `pnpm check` green, and each part can ship on its own. Part 1 needs no schema
change.

**Part 1: prompt data at checkpoints**

1. **Structural:** `ChatContext::carry_from`, and `chat_store::is_checkpoint` taken out of
   `refresh_context`'s match. No behavior change, no test changes.
2. **Behavior:** send, Run anyway and wakes read the prompt data only at a checkpoint; otherwise
   they carry the newest entry's. A folder or machine change becomes a checkpoint. Tests as
   listed.
3. **Behavior:** a compaction reads the prompt data and writes the fresh system entry from it, with
   `reloaded`. The transcript's folded system row shows "Reloaded: …". The docs change with it:
   ARCHITECTURE (The chat), and `docs/manual/compaction-and-recall.md`.

**Part 2: the Director has no folder**

4. **Schema only:** migration 57 and the runner's foreign-key procedure, with the migration test.
   No code uses the wider rule yet.
5. **Behavior:** the role of a chat you start follows its folders (`top_role`, in create and
   update), with migration 58.
   - A manager you started gets its own lines: you hired it, its asks go to you, and it answers
     you rather than reporting.
   - The two allowance checks that still say `Role::Foreman` say "at the top" instead:
     `turn_call.rs:200` (the notice when it's short) and `hiring.rs:788` (`agents_overview`'s
     "renews with each message").
   - `agents::board`'s account scope lists every manager you started.
6. **Behavior:** the Director's prompt says it has no folder, so each hire names a machine and
   folders. `agents_overview` lists each machine's shared folders and the projects' managers.
   - In the app, a chat with folders is tagged Manager with its project's name, in the list and in
     its header.
   - The folder menu on a Director chat says "Becomes a manager".
   - Docs: ARCHITECTURE (Agents), and `docs/manual/roles-and-hiring.md`.

**Part 3: the project part**

7. **Behavior:** four parts; skills and types split into the folders' and the team's; three system
   breakpoints on Anthropic and OpenRouter's Claude; the Prompt tab shows the project part.

**Part 4: the Agents page**

8. **Server:** the board's new fields, managers you started listed, and `agents_delegate`'s
   required title with its fallback. Bindings regenerated.
9. **Web:** the cards, the grid, colour, clamps and tests.
10. **The end-to-end walk and the screenshots,** and the docs: ARCHITECTURE (Agents, The web app).

**Part 5: the cache's lifetime**

11. **Measure** on the snapshot, with your OK. Write the numbers and the decision in Progress. If a
    change wins, it gets a step of its own.

## Risks, rollback, what you'll see

- **Migration 57 rebuilds the table every chat hangs on.** A wrong copy would lose chats.
  - Before any deploy, the migration test runs on a copy of the box's snapshot: row counts per
    table equal, and `foreign_key_check` and `integrity_check` clean.
  - `upgrade.sh` snapshots the database first.
  - Rollback: point `current` at the old release first, then `restore.sh` with that snapshot. The
    old build refuses schema 57.
- **Stale instructions.** An AGENTS.md you edit mid-chat isn't seen until a compaction. A memory
  note one Director chat writes reaches your other running Director chats at their next
  compaction, not their next message. Compact reloads now.
- **A race.** If a settings change lands between a send's check and its transaction, it writes a
  fresh system prompt with the earlier data. The next checkpoint reloads.
- **Managers lose things.** A manager you start has no notes tools and no memory notes. Today's
  Director chats with folders lose them at the conversion (question 3).
- **A compaction now asks the machine for the folders.** When the machine is offline, the files
  are kept, as at a message today, and the system entry says why.
- **What you'll see:**
  - the Agents page;
  - Manager tags in the chat list;
  - Director chats never offer file tools, and hand file work to managers;
  - "Reloaded" on compaction rows;
  - the Prompt tab's project part;
  - `agents_delegate` asks for a title.
- **No machine update:** `Op::LoadContext` is unchanged, so the machines' protocol stays the same.

## Not in this plan

- The Director briefing a manager you started (question 5).
- Tool settings per project.
- A warning when a model or thinking-level change will re-read the whole chat (finding 4).
- Grouping the chat list by project.

## Progress

On branch `unified-director`, one commit per step:

- **Steps 1-3 (Part 1)**: 5db5a5b, 1828cd1, 7b606b4. Prompt data is read only at a checkpoint (no
  system entry yet; a role, computer or folder change; a newly offered tool; a compaction);
  between checkpoints the branch's data is carried and only tools-off and the date are told. A
  compaction reads it and names what changed ("Reloaded: …").
- **Step 4**: fee53d7. Migration 57 rebuilds `chat_sessions` with the role rule; the runner turns
  foreign keys off around migrations and checks `foreign_key_check` before the commit. Tested on a
  synthetic database, then on a copy of the box's snapshot (below).
- **Step 5**: a62f654. `top_role` at create and on a folder change, migration 58, the started
  manager's own lines (`STARTED_MANAGER_PROMPT`), allowance by `parent_id IS NULL`, the board's
  account scope lists managers you started.
- **Step 6**: 28c9951. The Director's prompt says it has no folder; the overview and board list
  each agent's folders; the app tags a manager you started with its project in the list and the
  top bar; the folder menu says a folder makes a chat a manager.
- **Step 7 (Part 3)**: four parts. The project's holds the folders' instruction files and the
  skills and types read from them (`Skill::in_wiki`, `TypeRef::in_folders`); the chat's keeps
  its lines, the wiki's index and the team's skills and types. The providers already cached every
  part but the last, so Claude now gets three system breakpoints plus the conversation's. Checked
  on recorded request bodies: two reviewers hired into one folder send identical first three
  blocks (fails on the old layout). The Prompt tab names the project's pieces; none for the
  Director.
- **Step 8 (Part 4, server)**: the board's `context` (the newest call's prompt and reply tokens
  since the last compaction, as compaction's estimate starts from it, rather than the prompt
  alone; the window filled by `GET /api/agents`, once per model) and `cache_percent` (a whole
  percent rather than an `f32`, so the board keeps `Eq` and the page shows it as is);
  `last_report` is the first paragraph, 600 characters, in `agents_overview` too. `agents_delegate`
  needs a title of at most 60 characters; a chat whose frozen spec has the old title wording gets
  the brief's first line cut before 48 characters (`tools::title_needed`, `fallback_title`).
  3356073 adds the handler's test (each model's window filled).
- **Step 9 (Part 4, web)**: b8f2558. Cards in a grid the page's width, what needs you first;
  `projects.ts` (`projectHue`, `cards`, `share`) with node tests. The theme test already holds
  every `glow-*` at 4.5:1 against every surface, stricter than the 3:1 planned, so it needed no
  new rule. A card lists at most 8 hires and counts the rest.
- **Step 10 (end to end, free)**: QA daemon on 7797 with its own data folder, the fake model as
  Ollama, scratch folders (scratchpad `unified/`: `e2e.mjs`, `shots.mjs`). 8 API checks passed:
  a folderless chat is the Director; one started in a folder is its manager, told the AGENTS.md
  in the project's part; an edit waits through three messages; Compact reloads it and names it
  ("AGENTS.md in …"); the manager hires a titled reviewer whose report comes back; the Director
  hires a manager into another folder; the board's folders, context (3,020 tokens), cache share
  (80%) and report paragraph; the Prompt tab's project pieces. Headless Edge, light and dark, 1512
  and 375 px: 2 columns wide and 1 on a phone, no sideways scroll, each card's edge its project's
  colour, titles at most 2 lines, reports 3, the chat's "Reloaded" row and Manager tags, no page
  errors. Ollama lists no window, so the context bar was drawn with a window added to the page's
  own fetch. A compaction needs more than it keeps, so the walk sends a long answer first. Found
  and fixed: the report's list margin made a fourth line (zeroed inside cards).
- **Snapshot run of migrations 57 and 58** (your OK, 2026-11-21): a scratch test (deleted after)
  on a copy of `director-20261120T100002Z.db`, TOWER's pull of the box's 10:00 UTC snapshot at
  schema 55, brought to 56 first as the box is. 21 chats and 474 entries. Every table's row count
  is equal. `foreign_key_check` finds nothing and `integrity_check` says ok; foreign keys are on
  after. Every other table, index and trigger is unchanged, and so is `chat_sessions` but its
  CHECK. Every chat's columns are equal except the role of the 4 converted chats (7, 9, 10 and 11,
  Director chats with folders, now managers). The account's stored bytes stay at 1,181,460. It
  took 13 ms. The snapshot predates the afternoon's Autopilot deploy and runs, so the box now has
  a few more chats.
- **Part 5, measured** (your OK, 2026-11-21) on another copy of the same snapshot, a week of
  calls (2026-11-13 to 11-20); scratchpad `unified/snap/cache_gaps.py`. A call starts when the
  entry it answers was written (`duration_ms` is empty on every call), and gaps run start to
  start.
  - Chats you started: 70 Claude calls in 8 chats. 56 gaps are under 5 minutes, 6 are 5 to 60
    minutes (all in one Haiku chat), and none is longer. Those 6 re-wrote 101,174 tokens the
    1-hour lifetime would have read: it saves $0.0116, and costs $0.1052 more on the other writes
    (Opus $0.0822, Sonnet $0.0184, Haiku $0.0046).
  - Hires: 97 calls, one 7-minute gap: it saves $0.0036 and costs $0.0122.
  - Prices from the claude-api reference: input $4 (Opus 5.5), $2 (Sonnet 5.5), $0.10 (Haiku 5.5);
    reads at 0.05×, 0.05× and 0.1× of input; writes at 1.25× (5 minutes) and 2× (1 hour).
  - **Decision: neither.** The 1-hour lifetime costs about nine times what it saves. There are
    no Fable calls, so no keep-alive. The week is mostly test runs; measure again after a month
    of real use.
- **Paid check** (your OK, 2026-11-21; $0.009 in all), scratchpad `unified/paid.mjs`. A QA
  directord on 7797 with only `ANTHROPIC_API_KEY` and its workspace id. A QA director-machine,
  qa-desk, shares one scratch folder. The allowance is $0.20 a message, on Claude Haiku 5.5.
  - Attempt 0: refused before any spend, because the script left out `ANTHROPIC_WORKSPACE_ID`.
  - Run 1 ($0.0032) asked "The notes-app project on my machine qa-desk needs a README.md … Please
    get it done." The Director hired a worker on qa-desk, titled, in the share's root (the
    overview lists no folder below a share), with a brief to find notes-app. The prompt gives
    one job to a worker, so the check expected the wrong role for that ask.
  - Run 2 ($0.0058) asked it to take on the project in a named folder from now on, and every
    check passed.
    - The Director hired a manager on qa-desk in the notes-app folder ("notes-app project owner",
      $0.10).
    - The manager was told the folder's AGENTS.md in the project's part.
    - The Director decided the manager's one ask itself with `agents_decide`.
    - The README was written and the report came back.
    - The Director's first call read 7,454 of its 8,070 prompt tokens from the cache. Run 1's
      Director wrote them 90 seconds earlier: the parts every chat shares.
  - Seen, outside this plan:
    - The manager reached for `.director\notes.md` with `shell_run`, which asked: with no
      OpenRouter key, nothing could review it.
    - The ask's reason ("this chat's team has no OpenRouter key, which the sentinel needs") led
      the Director to take the file for a key file and deny the call.
    - A denial ends the hire's turn, so the Director re-briefed it.
- **Deployed** (your "Merge and deploy", 2026-11-21). Migrations 57 and 58 ran again first, on a
  copy of the box's 00:00 UTC hourly snapshot (schema 56, 21 chats, 474 entries): the same 4
  chats converted, everything else equal, 24 ms. `pnpm check` passed on the merged tree.
  `direct-providers` fast-forwarded and pushed (af7070c..2fc313a). Release
  director-0.1.0-2fc313afc3; `upgrade.sh` at 00:39:15 UTC, snapshot
  `/var/backups/director/pre-upgrade-20261121T003915Z.db`, with no chat running, queued or
  waiting. After: schema 58, `integrity_check` ok, `foreign_key_check` empty, chats 7, 9, 10
  and 11 managers, 474 entries, 1,181,460 bytes, both machines linked again, no warning in the
  log, the public health check 200, and the Agents page shows the cards. Machines need no
  update. Rollback: point `/opt/director/current` at director-0.1.0-97df016dff first, then
  `restore.sh` with that snapshot.
