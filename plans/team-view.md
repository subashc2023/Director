# Team view: chats by machine and project, the team on a timeline, agents as roles, task lists

Status: approved 2026-11-21 with one change: no one-manager-per-project rule (Decisions). Built
on branch `team-view`; the checks and the paid check passed; merged, pushed and deployed
2026-11-21 04:33 UTC as director-0.1.0-521085334a (Progress). Then, at the user's sketch, the team
view moved to a page of its own, `/team/:id` (Decisions, "Pick 4 reversed"), deployed 05:33 UTC
as director-0.1.0-74833ea788.

## Goal

The user starts chats; agents hire agents under them. Today every hire is a chat in the left
sidebar, the Agents page has a card for each manager, and changing an agent's model means hiring
another one. This plan makes the team something you watch from your own chat:

1. **The sidebar lists only the chats you started**, grouped machine → project → chat, each group
   folding like the Claude app's.
2. **The Agents tab moves left of Prompt** (Chat, Agents, Prompt, Wiki), its "Company" section is
   called "Agents", and a card opens its chat.
3. **A chat whose tree has hires shows its team**:
   - a waterfall of every agent's model calls, tool runs, reviews and waits on one time axis,
     at the top;
   - the agents as cards, with the chosen agent's chat under them, bottom left;
   - the tree's task list and its event stream, bottom right. The stream shows each call's
     sentinel verdict (Jev's score, and when Jev passed it to the reasoning reviewer) and its spend.

   Every way in lands on this same view: from the Director's chat, a manager's, a worker's, or a
   card.
4. **An agent is a role on a project; its model is rented.**
   - A hirer can switch a hire's model when it briefs it again.
   - Any agent can be archived.
5. **Agents keep a task list** that the user and their hirer can see, nested down the tree.

## What's there now

- **Sidebar** (`left-sidebar.tsx` `ChatList`):
  - It lists every chat the user started, each followed by its whole tree of hires, indented.
  - Starred chats come first and archived ones are folded at the end. There are no folder or
    machine groups.
  - The strip's order is Chat, Wiki, Agents, Prompt.
- **Agents page** (`routes/agents.tsx`, `projects.ts` `cards`):
  - "Needs you" lists held asks and paused agents.
  - "Company" has a card for each chat you started that hired someone, and one for each manager.
    A card links to its chat only through its title.
- **Why a project gets a manager per model:**
  - `agents_delegate` with `agent` accepts only `brief` and `budget_usd` ("with agent, give only
    brief and budget_usd", `tools.rs` `DelegateArguments::check`).
  - So a hirer that wants another model for a project must hire a new manager, and nothing stops
    two managers on one folder.
- **Archive and delete** are for chats you started only.
  - `starred_at` and `archived_at` each have a CHECK `parent_id IS NULL` (migration 57's table).
  - `Chat::delete` and `PATCH` refuse a hire with "a hired agent goes with the chat that hired it".
- **What the database knows about time:**
  - A model call's reply entry has `created_at` (when it was stored) but no duration.
  - A tool result has `duration_ms`.
  - A review (`tool_reviews`) has `created_at`, `ms`, `stage`, `screen_p`, `model` and one
    `cost_nanos` that sums Jev's call and the reviewer's.
  - A review whose stage is `review` and whose `screen_p` is set is one Jev scored at or above
    `SCREEN_THRESHOLD` (0.3) and passed on to `REVIEW_MODEL`.
- **Messages between agents** are user entries with `from_session_id`:
  - a brief ("Brief from …") goes down to a hire;
  - a report ("Report from …", or "… stopped without a final answer") goes up to its hirer;
  - an ask ("Ask from ", `agents::ASK`) also goes up to the hirer.
- **Live updates:**
  - The session list stream (`/api/sessions/events`) reads on `list_changed` (a turn starts or
    ends, a mark changes) and every `SESSIONS_CHECK` (5 s).
  - A chat's events stream follows only that chat.
- **Memory:**
  - Notes are already pages of the personal team's wiki under `notes/` (`notes.rs`), reached
    through three `notes_*` tools and told in every chat with the Director.
  - A manager's own notes are `.director/notes.md` in its first folder, read at checkpoints
    (plans/hire-asks.md).
  - There is no task list.

## Part 1: the sidebar and the tabs

**The sidebar lists the chats you started, not hires.** A hire is reached from its chat's team
view or the Agents page. Its asks still count on the Agents tab's badge.

**Groups:**

- **Starred:** your starred chats, flat, as now.
- **Director:** your chats with the Director. They have no folder, so no machine either.
- **One group per machine** with chats you started there, by name. A chat whose folders are on the
  server's own disk goes under "This computer", the name the folder picker already uses.
  - **One group per project inside it:** the chat's first folder. The label is the folder's name,
    with its parent added when two projects on one machine share a name, and the full path shows
    on hover.
    - **The project's chats**, newest first.
- **Archived:** folded at the end, flat, as now.

Machines and projects are sorted by name, so groups don't move as chats update; chats within a
project are newest first. Each group folds. The folded keys are kept in prefs (`collapsed`, in
localStorage), and every group starts open.

**A chat's dot sums up its tree**, since its hires aren't listed any more. The order is:

1. needs you: an ask you hold, or a paused agent waiting for you, anywhere in the tree;
2. working: any turn running in it;
3. an ask an agent holds;
4. paused;
5. waiting.

**The strip** becomes Chat, Agents, Prompt, Wiki. The tabs keep their names.

**The Agents page:**

- "Company" becomes "Agents".
- A whole card opens its chat, through a stretched title link; the hire rows in it keep their own
  links.
- A card's ⋯ menu offers Archive or Unarchive for any agent, and Star and Delete for a chat you
  started (Part 3).
- Archived cards fold under "Archived" at the end.

## Part 2: the team view

### Where it lives

Options:

- **A. A page of its own** (`/team/:root`), linked from each chat. Two places to look, and the
  user's own conversation is a link away from what its agents are doing.
- **B. The chat page itself** (pick). `/chat/:id` shows the tree of `:id` from its root, with `:id`
  chosen. Every entry point is the same URL shape:
  - a Director, manager or worker chat in the sidebar or a link;
  - a card on the Agents page;
  - a card or a row in the team view.

  Choosing another agent navigates to its `/chat/:id`. The team parts stay mounted while the root
  is the same, so only the chat panel changes, and Back works.

**Layout**, when the tree has at least one hire (a chat that never hired looks as it does now):

```
+---------------------------------------------------------------+
| Timeline: a row per agent, time to the right                  |
+---------------------------------+-----------------------------+
| [card] [card] [card] [card] ->  | Tasks | Events              |
| the chosen agent's chat         |                             |
| (transcript and its composer)   |                             |
+---------------------------------+-----------------------------+
```

- **Chat panel:** the existing `Conversation` with its composer, for whichever agent is chosen. The
  right sidebar's Config and Tools follow it, so the user can switch any agent's model there
  (Part 3's "rented" point, with no new control).
- **The Team toggle:** a "Team" button in the top bar (`aria-pressed`, kept in prefs, on by
  default) folds the team parts away for a plain full-width conversation. It shows only when the
  tree has hires.
- **Under 720 px:** one panel at a time, picked with a segmented control: Chat, Team (the timeline
  and the cards), and Tasks and events.

### The timeline

- **Rows:**
  - One row per agent, depth first, as the board orders them.
  - The label column shows the indent, the status dot, the title, and the role or type. The
    chosen agent's row is highlighted.
  - Archived agents fold into one "Archived (n)" row.
- **Window:**
  - **This run** (the default) starts at your newest message anywhere in the tree.
  - **All** starts when the root was made.
  - Any span longer than 2 minutes in which no agent of the tree did anything is cut to a narrow
    break labelled with its length ("⋯ 3 h"). That keeps a day-long tree readable.
  - The axis fits the panel's width. Every segment is at least 2 px wide.
- **Segments**, from the events (`team.ts`):
  - **model call:** from its start to its stored reply. Exact once `call_ms` is recorded (Part 2's
    data); older calls start at the previous entry of the same chat, and their tooltip says
    "about".
  - **review:** `ms` before its `created_at`. Its colour says the stage: rules; Jev alone; Jev,
    then the reasoning reviewer; not reviewed.
  - **tool run:** `duration_ms` before its result.
  - **waiting:** a gap of more than 2 s between a call's reply (and its review) and its tool's
    start. It is labelled "waiting for a decision" when the review left the call to someone.
  - **live:** a running agent's segment from its newest stored entry to now. It is labelled
    "waiting for a slot" or "calling <model>", or with the tool that runs, and it grows on a
    client clock that is set to the server's `now`.
- **Hand-offs:**
  - A brief is a marker on the hire's row, joined by a thin line to the hirer's row at the same
    moment.
  - A report or an ask is the same, going up.
  - A delegating agent's row stops while it waits; a turn it starts on a report starts a new
    segment.
- **Hover** shows a tooltip: the agent, what it was, the model, tokens, cost and duration.
- **Clicking a row or a segment** chooses that agent.
- Drawn as one SVG with the theme's tokens: no chart library, and nothing the theme test would
  refuse.

### Tasks and Events (bottom right, two tabs)

- **Tasks:** the root's task list (Part 4). A task handed to a hire opens into that hire's own list,
  and so on down. An agent with no list shows its state and title.
- **Events:** newest first.
  - Each row is the time, the agent (coloured by project, as the cards are), what happened, and
    its spend:
    - **message:** yours, a brief, a report or an ask, with the first line;
    - **model call:** the model, tokens in (cached share) and out, the duration and the cost;
    - **tool call:** its name and the start of its arguments, with how long it ran, an error mark,
      the review on the same row, and paid tool work (`tool_spend`). The review reads as one of:
      - "Rules: denied";
      - "Jev 0.12 · ran";
      - "Jev 0.62 → reviewer gemini-3.8-flash · medium risk · allowed";
      - "Not reviewed · asked the manager".

      Its spend is split into Jev's and the reviewer's.
    - **compaction:** its cost and the tokens it summarized;
    - **notice:** stops, retries and errors.
  - **Above the list, the window's spend:**
    - models;
    - the sentinel: Jev's screens (count and cost) and the reviews Jev passed on (count and cost);
    - paid tool work.
  - **Filters:** All, Calls, Tools, Sentinel, Messages, and "Only <chosen agent>".

### Data

**A migration** adds what the timeline and the Jev split need. Both are additions with CHECKs, the
way migration 14 added `duration_ms`:

```sql
ALTER TABLE chat_entries ADD COLUMN call_ms INTEGER
    CHECK (call_ms IS NULL OR (kind IN ('assistant', 'compaction')
                               AND call_ms BETWEEN 0 AND 4294967295));
ALTER TABLE tool_reviews ADD COLUMN screen_nanos INTEGER
    CHECK (screen_nanos IS NULL OR screen_nanos BETWEEN 0 AND cost_nanos);
```

- `call_ms` runs from the first attempt's start to the reply, retries and their waits included,
  and leaves out the wait for a slot. It is stored for an API model call and for a compaction's
  summary call. A Claude Code or Codex turn stores none, and is shown as "about".
- `screen_nanos` is Jev's part of `cost_nanos`, NULL where unknown: older rows, and a failed screen.

**An API**, scoped to the caller's account. `:id` may be any agent of the tree, and the answer is
the whole tree:

```rust
/// `GET /api/sessions/:id/team?window=run|all&after=<cursor>` and, as `team` events,
/// `GET /api/sessions/:id/team/events?window=…`: the tree that `:id` is in, from its root.
pub struct Team {
    pub root: i64,
    /// The whole tree, depth first, root included, archived agents included and flagged.
    pub agents: Vec<TeamAgent>,
    /// Where the window starts: the user's newest message in the tree, or the root's making.
    pub window_start: String,
    /// The window's events after `after` (all of them without it), oldest first, the newest
    /// `TEAM_EVENTS` (2,000) at most.
    pub events: Vec<TeamEvent>,
    /// Events in the window older than those listed.
    pub left_out: u32,
    /// The window's spend, left-out events included.
    pub totals: TeamTotals,
    /// Pass as `after` to get only what is new.
    pub cursor: String,
    /// The server's clock, for live segments.
    pub now: String,
}
pub struct TeamAgent {
    pub agent: BoardAgent,
    /// A turn runs: since its newest stored entry, and whether it waits for a slot.
    pub live: Option<TeamLive>,
}
pub struct TeamLive { pub since: String, pub waiting_for_slot: bool }
pub struct TeamEvent {
    pub session: i64,
    /// When it ended, or happened.
    pub at: String,
    /// How long it took; `None` for an instant.
    pub ms: Option<u32>,
    /// `ms` was measured, not inferred from the entry before it.
    pub measured: bool,
    pub what: TeamWhat,
}
#[serde(tag = "kind")]
pub enum TeamWhat {
    Message { entry: i64, from: Option<i64>, sort: MessageSort, head: String },
    Call { entry: i64, provider: String, model: String, prompt_tokens: Option<u32>,
           cached_tokens: Option<u32>, completion_tokens: Option<u32>,
           cost: Option<UsdNanos>, tools: Vec<String> },
    Tool { entry: i64, call_id: String, tool: String, head: String, is_error: bool,
           spend: Option<UsdNanos> },
    Review { call_id: String, tool: String, stage: Stage, verdict: Verdict,
             risk: Option<Risk>, screen_p: Option<f64>, model: Option<String>,
             cost: UsdNanos, screen_cost: Option<UsdNanos> },
    Compaction { entry: i64, model: String, cost: Option<UsdNanos>, tokens_before: u32 },
    Notice { entry: i64, text: String },
}
/// Who a message is from and to: the user's, a brief down, a report or an ask up.
pub enum MessageSort { Yours, Brief, Report, Ask }
pub struct TeamTotals {
    pub models: UsdNanos,
    pub screens: u32, pub screen_cost: UsdNanos,
    pub reviews: u32, pub review_cost: UsdNanos,
    pub tools: UsdNanos,
}
```

- **The board for a tree:**
  - `agents::board` gets `Scope::Tree(root)`: the root and everything below it, with no idle
    cut-off, since an old agent of this tree is still part of "All".
  - `BoardAgent` gains `archived: bool` (Part 3) and `tasks: Vec<Task>` (Part 4). The Agents
    page and `agents_overview` use them too.
- **The cursor** is the newest `chat_entries.id`, `tool_reviews.id` and `tool_spend.id` that were
  read, joined as `e.r.s`. Ids only grow, so "after" is exact.
- **The stream** follows `SessionsFollow`'s pattern:
  - It reads on `list_changed`, every `EVENTS_CHECK` (1 s) while a turn runs anywhere in the
    tree, and every `SESSIONS_CHECK` (5 s) otherwise.
  - It sends a `team` event only when something changed.
  - The GET is its fallback when the stream is refused, as for a chat.
- **Cost per open view while agents work:** about one indexed read a second. It is a recursive CTE
  over a tree of at most a few hundred chats, plus the rows after the cursor. The totals are summed
  again only when the cursor moved.

## Part 3: an agent is a role on a project; its model is rented

**Switching a hire's model.** `agents_delegate` with `agent` also accepts `model` or `tier`, never
both:

- The switch is checked and stored before the brief goes out, as the Config tab's change is
  (`chat/settings.rs`):
  - the provider must be usable by the chat's team;
  - the model must exist;
  - a harness worker stays on its harness ("a harness worker stays on its harness: hire another
    worker").
- The hire's chat gets a notice naming the new model and who switched it.
- The result says "Briefed #7, now on <model>."
- `type`, `role`, `title`, `machine`, `folders` and `new_folder` are still refused with `agent`.
- The `agent` parameter's description and the manual (`roles-and-hiring.md`) say so.

**No one-manager rule** (dropped at approval). Two subteams may need to work on one project under
two managers, and the Director, kept on a frontier model, decides how to staff its tree. The only
nudge is the `agent` parameter's description, which says a re-brief can switch the model.

**Archive any agent.** Delete stays for the chats you started:

- **Why delete stays.** A hire's spend counts against every budget above it (`budget::cap` sums
  the tree). Deleting a hire would hand that money back to its hirer's budget unseen, and keeping
  it would need a new running total on the hirer. Archive gets it out of the way and keeps the
  accounts. Deleting the chat you started still deletes the whole tree, as now.
- **A migration rebuilds `chat_sessions`** with `archived_at`'s CHECK removed. `starred_at` and
  `autopilot` stay for chats you started. This is migration 57's documented procedure: the same
  columns in the same order, then the indexes and triggers made again.
- **Archiving a hire** (`PATCH /sessions/:id {"archived": true}`) stops it and everything below it,
  as Stop does, and ends their kernels. A running turn ends and reports "stopped" to its hirer, as
  after a Stop.
- **It comes back** in any of these ways:
  - Unarchive;
  - your message in it, or in an agent below it (`sessions::attended` clears `archived_at` up the
    chain, not just on the root);
  - a brief from its hirer.
- **Who sees it how:**
  - `agents_overview` says "archived by the user" on its line.
  - "Needs you" and the tab's count leave out archived agents and everything below them.

**How the UI treats models.** A card leads with the agent's role or type and its project, and the
model is one line under them. The timeline's call segments and the event rows name the model of
each call, since it can change during an agent's life.

## Part 4: task lists, and whether that's a fourth store

**What exists:**

- The team's wiki holds shared knowledge. The Director's notes already are pages of it (`notes/`).
  The `notes_*` tools are a narrow door onto those pages: they reach your personal team's wiki from
  a chat in any team, take five fixed names and keep each page short.
- Files on machines hold project things. A manager's `.director/notes.md` lives there so it
  travels with the folder and the Claude Code and Codex workers in it see it.

That's two stores, not three. A task list fits neither:

- It is the live state of a job, not knowledge to keep.
- The UI has to read it as structure, for progress and nesting.
- Many agents update their own lists at once.

As a shared wiki page or a scratch file, agents would overwrite each other's edits, and the UI could
only show text. So:

- **No new document store, and no scratchpad.** Each agent has one list, stored on its chat
  (migration: `ALTER TABLE chat_sessions ADD COLUMN tasks TEXT CHECK (tasks IS NULL OR
  (json_valid(tasks) AND json_type(tasks) = 'array'))`). Its history is already in the transcript,
  as the tool calls that set it.
- **A `tasks` toolset with one tool**, `tasks_update`, offered to every agent with tools of
  Director's own (not to a Claude Code or Codex worker, whose CLI keeps its own list):

  ```json
  { "tasks": [ { "title": "Add the API route", "status": "working", "agent": 12,
                 "note": "waiting on the schema" } ] }
  ```

  - It replaces the whole list each time, like Claude Code's TodoWrite.
  - `status` is one of `pending`, `working`, `done` or `dropped`.
  - `agent` is optional, and must be an agent below the caller: the one doing that task.
  - There are at most 30 tasks. A title is at most 100 characters and a note at most 300.
  - The result is a one-line summary: "Saved: 2 of 5 done; working on: Add the API route."
- **The rule, in `BASE_PROMPT`'s "How you work":** for work of more than a few steps, list the
  steps with `tasks_update` before starting, keep it current as each starts and ends, and name the
  agent on a step you hand out. The user and your hirer watch it.
- **The hirer sees it.** `agents_overview` adds each agent's progress and its working tasks
  ("tasks 3/7; now: Add the API route").
- **It survives compaction.** A compaction is a checkpoint: the chat's part then tells the agent its
  list, "as it was when this chat was last compacted", the way a manager's notes are told.
- **The user sees it:**
  - the team view's Tasks tab, nested down the tree;
  - each card's "3/7 · Add the API route".

One more unification is possible: fold `notes_*` into the `wiki_*` tools. I'd leave it.

- What it saves: three tool specs in the Director's chats.
- What it costs: the wiki tools would need a way to reach your personal team's wiki from another
  team's chat. That widens what they can reach, to save a few hundred tokens of specs.

## Tests and the end-to-end check

**Rust, in the files they test:**

- **Migrations:**
  - The rebuild keeps every row, index and trigger, and allows `archived_at` on a hire.
  - `call_ms`, `screen_nanos` and `tasks` refuse bad values.
  - Run against a copy of the box's newest snapshot: row counts, `integrity_check`,
    `foreign_key_check`.
- **Timing:**
  - A fake model call that holds 200 ms stores `call_ms` of at least 200.
  - A fake Jev cost plus a fake reviewer's lands in `screen_nanos` and `cost_nanos`.
- **The team API and stream:**
  - Any member's id gives its root's tree; another account's id gives 404.
  - Every `TeamWhat` kind appears, with briefs, reports and asks sorted right.
  - A cursor returns only what is new.
  - The run window starts at the user's newest message.
  - The totals split Jev from the reviewer.
  - A running agent has `live`.
- **Re-briefing:**
  - A brief with `model` switches the hire's next call to it, and `tier` resolves.
  - A harness worker switched to an API model is refused.
  - `type` with `agent` is still refused.
- **Archiving a hire:**
  - It stops its running turn, and the hirer gets the stop report.
  - Starring a hire is still refused.
  - A brief brings it back, and so does your message to an agent below it.
  - "Needs you" leaves it out.
- **Tasks:**
  - The tool checks its sizes, statuses and agents.
  - The list is stored and shows in the overview line.
  - A compaction tells the list.

**Web, with `node --test` on pure modules, as `projects.ts` is tested:**

- `chat-groups.ts`: the groups and their order, "This computer", same-name projects, starred and
  archived, and the tree's dot.
- `team.ts`:
  - segments, measured and inferred;
  - live segments;
  - cutting idle gaps;
  - a review and a tool merged into one event row with the right wording;
  - the nesting of task lists.

**Free end-to-end check:**

- QA daemon on 127.0.0.1:7797 with its own data folder and the scratchpad's fake model (served as
  Ollama), as in plans/hire-asks.md.
- **The run.** You ask the Director for work in a folder. It hires a manager, which writes its
  tasks and hires two workers. They run files and shell calls and report, and the manager marks its
  tasks done. The Director then briefs the manager again with a model switch.
- **Jev's rows.** The QA daemon has no OpenRouter key, so there are no real reviews. A few review
  rows are written straight into the QA database (one screened, one passed to the reviewer), marked
  synthetic in the script, so the Events tab's sentinel wording is seen.
- **API checks** of everything above, then headless Edge screenshots, light and dark, at 1512 and
  375 px:
  - the sidebar groups;
  - the Agents page;
  - the team view: timeline, cards, Tasks, Events, choosing an agent, the Team toggle;
  - the narrow layout.

  No sideways scroll.
- **Full checks:** `pnpm check`.

**Paid check** (needs your OK; about $0.10):

- Where: on the QA machine qa-desk, with a real OpenRouter key so Jev screens real calls.
- The run: a Director run that hires a manager with two workers on a small job.
- What it must show:
  - the tasks kept current;
  - real Jev scores, and any pass to the reviewer, in Events;
  - measured call bars;
  - a re-brief that switches the model.

## Steps

Each step is one commit with everything green. Structural and behavioural changes are kept apart.

1. **Tabs and cards:** the strip's order; "Company" becomes "Agents"; a card opens its chat.
2. **The sidebar's groups:** `chat-groups.ts` and its tests, folded groups in prefs, the tree's
   dot, and hires leave the list.
3. **Timing migration:** `call_ms` and `screen_nanos`, recorded, with their tests.
4. **The team API:** `Scope::Tree`, `GET /api/sessions/:id/team`, its types and tests.
5. **The team stream:** `/team/events`, with its tests.
6. **`team.ts`:** segments, gaps, event rows and totals, with tests.
7. **The team view:** the timeline, the card strip, the Events tab, choosing an agent, the Team
   toggle, and the narrow layout.
8. **Re-briefing with model or tier.**
9. ~~One manager per project in a tree~~ (dropped at approval).
10. **Archive any agent:** the migration, PATCH, coming back, the overview and "Needs you".
11. **Card menus:** Archive and Unarchive; Star and Delete for chats you started; archived folds on
    the Agents page and in the timeline.
12. **Tasks:** the migration, the toolset, the prompt line, the overview line, and the list told at
    compaction.
13. **The Tasks tab** and the cards' progress.
14. **Docs:**
    - ARCHITECTURE (Agents, The chat, Turns);
    - the manual (`roles-and-hiring.md`, `tools.md`);
    - this plan's row in plans/README.md.
15. **QA:**
    - the migration run on a snapshot copy;
    - the free end-to-end check with screenshots;
    - `pnpm check`;
    - then the paid check on your OK.

Steps 1–2 (web), 3–7 (the team view) and 8, 10, 12 (hiring, archive, tasks) touch separate files
and could run in parallel. The three migrations (steps 3, 10 and 12) then take their numbers in the order
they merge.

## Risks, rollback and what changes for you

**Risks:**

- **The `chat_sessions` rebuild** is the riskiest piece. It is the same procedure as migration 57,
  run first against a copy of a box snapshot.
- **Rollback.** Three migrations mean rollback is the old release first, then `restore.sh` with the
  pre-upgrade snapshot, as for the unified Director. Anything written after the upgrade is lost.
- **The first call after the deploy misses the cache, once per chat.** The new `BASE_PROMPT` line
  and the `tasks_update` spec change the fixed part and the tool list. A chat keeps its frozen tool list until its next checkpoint.
- **Older timeline bars are inferred.** Model calls made before this deploy have no `call_ms`.
  Their bars start at the entry before them and say "about".
- **Load:** each open team view reads about once a second while its agents work.

**What you'll see change:**

- Hires leave the sidebar. Chats group by machine and project.
- The tab order becomes Chat, Agents, Prompt, Wiki, and "Company" becomes "Agents".
- A chat with hires opens on the team view, with the Team toggle in the top bar.
- `agents_delegate` accepts `model` or `tier` with `agent`.
- Any agent can be archived. Archiving one stops it.
- Every agent is offered `tasks_update`, and is told to keep a list for multi-step work.
- `agents_overview` lines show archived agents and task progress.
- Schema: `chat_entries.call_ms`, `tool_reviews.screen_nanos` and `chat_sessions.tasks` are new,
  and `chat_sessions` is rebuilt for `archived_at`.

## Decisions (2026-11-21)

Picks 1, 2, 4, 5 and 6 approved, the paid check included. Pick 3 replaced: no one-manager rule at
all. The user: "sometimes 2 subteams might need to work on the same project, managed by two
different agents. It's all up to the director, which I will try to keep as a frontier model."

**Pick 4 reversed after the deploy** (2026-11-21, the user's sketch: waterfall on top; below, the
agent list over a chat, then Tasks, then Events). The user: "I don't think these things should be
in the chat screen." So option A:

- The team view is a page of its own, `/team/:id`: the tree `:id` is in, from its root, with `:id`
  chosen, the chosen agent's chat as the mini chat bottom left. Tasks and Events are columns of
  their own instead of two tabs.
- The Agents page's cards and their hire rows open it.
- A chat is a chat again. Its top bar links to its team while the tree has a hire ("Team"), and
  the team page links back to the chosen agent's chat ("Chat"). That replaces the Team toggle and
  its pref.
- Read from "add a third tab on the right for the task list": the chat's right sidebar gets a
  Tasks tab after Config and Tools, the chat's own list nested down its hires'.
- Read from "even from a director, to all its managers and workers": every agent's team page shows
  the whole tree from its root, not the subtree below the agent.

## Open questions as asked (my pick first)

1. **The sidebar's levels.** I read "Machine → Project → Dir" as machine → project folder → the
   chats in it, with the Director's folderless chats in a group of their own.
   - Alternative: machine → shared folder → project folder → chats.
2. **Deleting a hire.** Pick: archive any agent, and keep delete for the chats you started, so
   budgets stay honest.
   - Alternative: delete hires too, with a running total on the hirer that keeps the deleted spend
     counted.
3. **One manager per project.** Pick: per tree.
   - Alternative: across the account. The Director would brief the manager chat you started on
     that folder instead of hiring its own. That crosses trees for reports, asks and budgets, so it
     would be a plan of its own.
4. **Where the team view lives.** Pick: in the chat page, toggled, with the chosen agent's chat
   bottom left.
   - Alternative: a page of its own.
5. **Task tracking.** Pick: a structured list per agent with one tool, nested down the tree, and no
   scratchpad store.
   - Alternative: a scratchpad wiki page per tree.
6. **The paid check** at the end, about $0.10.

## Progress

- 2026-11-21: plan written.
- 2026-11-21: approved without the one-manager rule (Decisions); branch `team-view`.
- 2026-11-21: steps 1–2 (2bf16b7, ab213b8), 3–5 (1b8fb03, f461261, c304f27; d216010 adds a
  `wake` sort for a chat's own timer and job messages and snake_cases the event kinds), 8
  (4104549), 10 (5b0c3d9) and 12 (cf35b29) built by three parallel agents and merged;
  `cargo test -p directord` 997 passed. Migrations: 59 `call_ms` + `screen_nanos`, 60 the
  `chat_sessions` rebuild for archiving a hire, 61 `tasks`. The messages of 5b0c3d9 and cf35b29
  still say 59 and 60 (numbered before the merge); the code says 60 and 61.
- 2026-11-21: migrations on a copy of D:\Backups\Director\director-20261120T100002Z.db (a
  temporary ignored test, not committed): schema 55 → 61, 29 tables, no row count changed,
  `integrity_check` ok, `foreign_key_check` empty; 21 chats, 8 hires.
- 2026-11-21: free e2e (scratchpad `team-view/e2e/`: `start.ps1 -Fresh`, `node e2e.mjs`,
  `stop.ps1`; QA daemon 7797, fake model 11549 with `qa-model` and `qa-model-b`): 17 checks
  passed, re-run by hand. Director → manager → two workers, an allowed `files_write` ask and a
  denied keyless `shell_run`, the re-brief to qa-model-b, tasks done, synthetic Jev rows split
  exactly, cursor, stream, archive, run window. Not produced: `compaction` and `wake` events
  (unit tests cover them).
- 2026-11-21: steps 6 (e138128), 11 (0bb3036), 7 (740daa7) and 13 (bbf2b52) built by one agent
  and fast-forwarded. Review found one bug, fixed in f823eb6: an Events row left out the
  reviewer's cost of a review stored `unreviewed` after a paid, unreadable reply, though the
  totals counted it (the row now splits as `totals` does). Step 14's docs: 3d35936.
- 2026-11-21: on the merged branch, `pnpm check` passed (Rust 997 + 152 + 22 + 1, web 116,
  clippy, build); the free e2e passed again (17 checks); the screenshot walk (scratchpad
  `team-view/final/shots.mjs`, headless Edge, light and dark at 1512 and 375 px) passed every
  check: rows, segments, hand-offs, the hover tip, the three sentinel wordings, the split spend, a
  hire chosen with the team parts kept and Back, Team off, the phone's three panels, the Agents
  menus and Archived fold, the folded archived row, no sideways scroll, no page errors. A fake
  stream of 31 agents and 2,000 events drew in 16 ms per batch with no long task (the agent's
  `w2/perf.mjs`).
- 2026-11-21: paid check (scratchpad `team-view/paid/paid.mjs`: QA daemon 7797 with the real
  keys, machine qa-desk, $0.06 a message): spent $0.0168 (models $0.0167 over 26 calls, Jev
  $0.00012). The Director on Claude Haiku 5.5 hired one manager on qa-desk, which hired two
  workers; slug.mjs and words.mjs and their tests were written and pass. The manager's list: 4
  tasks, 5 updates, all done, the workers named. Jev screened 4 real `shell_run` calls (0.08 to
  0.09, $0.00003 each, `screen_nanos` exact); none went on to the reviewer. Every call measured.
  The re-brief moved the manager to openrouter `openai/gpt-5-nano` with its notice and no new
  hire: Haiku before, nano after. The totals equal the rows. 23 checks passed and one failed: the
  script read the run window from `window=all`; read as `window=run` from the same data, "This
  run" starts at the second message (script fixed). Screenshots of this team, light and dark at
  1512 and 375 px (`paid/shots.mjs`), passed. The models, not the code: the nano manager
  re-reported run 1's test results without running them again (they were still right), and the
  Haiku Director left its own list at 0/4.
- **Merged** (2026-11-21, with your OK): `direct-providers` fast-forwarded from 6671417 to
  ef5bb4f, the tree all of the above passed on, plus this note. Not pushed or deployed; before a
  deploy, re-run the migration check on a fresh box snapshot.
- **Deployed** (your "Push and deploy", 2026-11-21). Migrations on a copy of the box's 04:00 UTC
  hourly snapshot (the same temporary test): schema 58 → 61, 29 tables, no row count changed,
  `integrity_check` ok, `foreign_key_check` empty, 21 chats, 8 hires. Pushed 6671417..5210853.
  Release director-0.1.0-521085334a (directord rebuilt; director-machine unchanged, so no machine
  update). Before: schema 58, 21 chats, none running or waiting, nothing queued, no timers, no
  shell job running. `upgrade.sh` at 04:33:32 UTC, snapshot
  `/var/backups/director/pre-upgrade-20261121T043332Z.db`. After: both units active, schema 61,
  `integrity_check` ok, `foreign_key_check` empty, 21 chats, 8 hires, 474 entries, both machines
  linked again within a second, no warning in the log, the public health check 200, and the new
  web build's chat page served. Rollback: point `/opt/director/current` at
  director-0.1.0-008e447889 first, then `restore.sh` with that snapshot; anything written after
  the upgrade is lost.
- 2026-11-21: the team page ("Pick 4 reversed" in Decisions) built on branch `team-page`
  (0d4638a, web and docs only: no migration, no API change). `pnpm check` passed (Rust 997 +
  152 + 22 + 1, web 116, clippy, build). The walk (scratchpad `team-page/shots.mjs`, headless
  Edge on the e2e's QA data at 7797, light and dark): 47 checks passed. They cover the Agents
  page's links to `/team/:id`, the three columns at 1512 px and Tasks over Events at 1100 px, the
  manager's tasks matching the team API, choosing a worker with the stream kept, Back, the chat
  page with no team parts and its Team link, the Tasks tab on a manager's and the Director's chat,
  the lit chat in the list, the phone's four panels, no sideways scroll and no page errors. On the
  code before this change the walk fails at its first check (the cards link to `/chat/1` and
  `/chat/2`).
- **Team page deployed** (your "Merge push and deploy", 2026-11-21). `direct-providers`
  fast-forwarded 1938dc0 → 74833ea (the tree `pnpm check` and the walk passed on) and pushed.
  Release director-0.1.0-74833ea788: only the web build changed (directord didn't recompile;
  director-machine unchanged, so no machine update; no migration, so no snapshot check). Before:
  schema 61, 28 chats, none running or waiting, nothing queued, no timers, no shell job running.
  `upgrade.sh` at 05:33:50 UTC, snapshot `/var/backups/director/pre-upgrade-20261121T053350Z.db`.
  After: both units active, schema 61, `integrity_check` ok, `foreign_key_check` empty, 28 chats,
  14 hires, 629 entries (unchanged), both machines linked again within two seconds, no warning in
  the log, the public health check 200, and the public manifest serving `routes/team`
  (`team-main-ycjraCT9.js`, as in the tarball). Rollback: point `/opt/director/current` at
  director-0.1.0-521085334a and restart (same schema, so no restore needed).
