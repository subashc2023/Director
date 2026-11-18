# The company: asks go up, the Director sees everything, the swarm view

Status: **approved 2026-11-17 with every pick below.** Built on branch `the-company`, merged into
`direct-providers`, pushed and deployed 2026-11-18; see Progress.

## Progress

- 2026-11-17: approved. Baseline on `the-company` at `93998ae`: `pnpm check` passed (exit 0,
  2 min 8 s; 117 + 17 + 781 tests).
- Step 1 `7c9a68c` (the overview lists from `agents::board`, tests unchanged); `d6d88bc` pulls one
  budget cap's sums into `budget::cap` so the board can show spent of budget (`budget::own`).
- Step 2 `7145da6`: the board and `GET /api/agents`. **Changed from the plan:** idle agents past
  7 days are one total (`idle_left_out`), not a count per hirer; the overview test's expected
  output changed with the new rows (the agreed change).
- Step 3 `a720b0d`: depth 6. Step 4 `0b5b22d`: history by `agent`. **Decided while building:** a
  Director chat reads any agent the account hired, but not another Director chat (those are the
  user's own conversations, not hires).
- Step 6 (with step 5 folded in): asks go up. **Changed from the plan:**
  - Steps 5 and 6 are one commit: naming why a call waits leaves the reason unread until step 6
    routes on it, and an unread field fails `clippy -D warnings`.
  - `first_holder` and `next_holder` became `agents::wait` (records the holder and queues the ask
    in its chat) and `agents::decider_from` (walks up from a hirer and skips one that may not
    decide: its agents toolset hidden or `agents_decide` denied). `Ask::goes_up` holds the rule.
  - The floor was wider here: every ask from a machine's file tool went to the user, since the
    machine's answer didn't say whether the name was protected. The end-to-end check (step 10's
    script, run during step 8) showed what that costs: a worker's ordinary file write never
    went up. Fixed after step 7 (see below). A harness worker's file outside its folders goes
    to the user.
  - An agent's allow counts as one of the tree's turns without the user; past the limit, the ask
    passes to the user instead of running.
  - Existing tests: the committer and the user-deny tests now send asks to the user, as every ask
    went before (default is the hirer now); `a_stored_reply`'s allowance went from $0.01 to $0.02
    because the longer system prompt put the worst case at $0.010056.
  - Checked by revert: dropping the skip of a hirer with `agents_decide` denied, and dropping the
    compare in `agents::decided`, each fail
    `an_ask_goes_to_the_first_hirer_that_may_decide_and_only_its_holder_answers`.
- Step 7: Settings → Director, "Asks go to" and "Turns without you". `agents::MAX_UNATTENDED_TURNS`
  is gone; `sessions::count_unattended` reads the account's number and returns it when the tree is
  at it, so both notices name it. The API is PATCH (as it already was), not PUT. Checked by
  revert: the limit fixed at the default fails `the_turns_without_you_are_the_account_s_setting`.
  Not yet seen in a browser (with step 8's QA).
- **Machine protocol, added (an interface change, backward compatible):** `Op::Run` gains
  `policy_asks_apart` (serde default false) and `Answer` gains `PolicyAsks`. The server sets the
  flag; a machine that knows it answers `PolicyAsks` when only the policy stops the call, and
  `NeedsApproval` only for a protected path, so a file or shell ask goes to the hirer and a
  protected one to the user. An older machine ignores the field and answers `NeedsApproval` for
  both, which the server then gives the user, as every machine ask went before. An older server
  never sets the flag, so it never sees `PolicyAsks`. Machines need the new director-machine for
  their file and shell asks to go up (TOWER and fedora need it anyway). Checked by revert: the
  server not setting the flag fails
  `a_worker_s_file_ask_goes_to_its_hirer_and_a_protected_name_to_the_user`, and the machine
  ignoring it fails `a_policy_ask_is_told_apart_from_a_protected_path_when_the_server_asks`.
- Step 8: the Agents page (`/agents`, a strip button under Wiki): Needs you (each ask with its
  call, the sentinel's review, who passed it up and why, Allow and Deny; paused agents with a
  link to their chat), then the company as indented trees (state, model and machine, spent of
  budget, last active, asks it holds, last report). It reads `/api/agents` again on each list
  the session stream sends. **Changed from the plan:** the papercuts count is step 9's.
  Checked in the built-in browser against the QA daemon on 7787, after the end-to-end script
  (below) left an ask with the user: the ask card and the worker's "Asks you" row; Allow ran
  it and the page showed the worker's report; a message posted from outside the page brought a
  new ask onto it with no reload (seven `/api/agents` reads followed the stream); Deny gave the
  call "Denied by the user."; at 375 px nothing scrolls sideways; Settings → Director saved
  "Their hirer" and 50 turns, and left Save disabled at 5. No console errors.
- Step 9: papercuts. `context::PAPERCUTS_PROMPT`, after the role, for every chat offered
  `wiki_write` (the wiki index paragraph would have missed teams with no index page); the manual
  page director/papercuts with a checked `wiki_write` example, and a line on the wiki page; the
  Agents page counts `papercuts/` pages per team the account uses, linking to the first.
  "Open" is a page that exists: fixing one means deleting it (its history keeps it). The test
  that pins the Director's prompt order now has the line between the role and the notes (the
  agreed change). Checked by revert: without the line,
  `a_chat_with_the_wiki_is_told_to_file_papercuts_after_its_role` fails. On the QA daemon, all
  three chats' stored system prompts carry the line; the Agents page read "None", then "1 open"
  after a page was filed, and its link opened the page.
- Step 10: README and docs/ARCHITECTURE (asks going up, the board and the Agents page,
  history by `agent`, the turns setting, papercuts, the machine's `PolicyAsks`). Final
  `pnpm check` at step 9's commit: exit 0, 118 + 17 + 799 tests. Nothing pushed or deployed.
- End-to-end script (`e2e-company.mjs` + `fake-company.mjs`, scratchpad): 16 checks pass. The
  ask is on the worker's `files_write`, not `shell_run` as planned: the shell needs a joined
  director-machine, and the route is the same for any tool the policy stops.
- **Merge, push and deploy, 2026-11-18 02:32 UTC, with your go-ahead:** `the-company`
  fast-forwarded into `direct-providers` and pushed (`3f1f03c..33b36cc`), then `33b36cc` deployed
  to director.subash.us as `director-0.1.0-33b36ccca8` (20.9 MB) by `release-linux.ps1` and
  `upgrade.sh` (`deploy/` and `scripts/` unchanged, no new environment variable).
  - **Before:** quiet: no turns or streams, one machine linked (fedora), load 0.85, schema 47.
  - **After:** schema 47 → 48, `quick_check` ok on the live database and on the snapshot
    `pre-upgrade-20261118T023244Z.db` (at 47), no broken foreign key; the account's row reads
    `hirer` and 100, and no session holds an ask. 0 restarts, no warnings or errors; fedora
    relinked a second after the start (on its old director-machine, so its asks still go to the
    user). All 120 tries of the public `/api/health` (02:32:38 to 02:36:34) answered 200. `/agents`
    answers 200, the page's 10 scripts and styles all answer 200, and the Agents chunk
    (`agents-CM54AUvZ.js`) has "Needs you". The other sites answered 200, 307, 404, 200 and 307 at
    their roots (subash.us, app, api, docs, pandecta), as at the last deploy.
  - **Rollback:** stop `directord`, put the snapshot back, point `current` at
    `director-0.1.0-44fbcc0b01` and start it (that build refuses schema 48).

## Goal

In your words (2026-11-17):

- The Director is the longest-running session. It knows the status of everything through what
  filters up to it, and gets things done by handing work to managers. Managers hand work to
  managers, and so on, and any of them can hand work to workers.
- It can list all the managers and keep tabs on everything in the company.
- It approves what it is allowed to approve. Only what actually needs you comes to you.
- You get a swarm view: every manager and worker across the company, and what's running.

## What exists today (checked in the code)

- **Every chat you start is a chat with the Director** (`plans/director-chats.md`, approved
  yesterday). The chats share its notes, tool settings and the team wiki. Each chat has an
  allowance between your messages ($5 by default, in `director_settings`).
- **Hiring.** `agents_delegate` hires, or gives more work to a hire. A hire's report comes back
  to its hirer as a message that wakes it (`Chat::report`, `chat.rs:2559`).
- **What the Director sees.** `agents_overview` lists only the agents this chat hired itself, one
  level down, each with what it's doing: working, waiting for the user, waiting for a timer, or
  idle (`chat/hiring.rs:424`). Nothing shows a manager's own hires, or the whole company.
- **Depth.** Agents go at most 3 levels below the Director, with managers on levels 1 and 2 only
  (`agents.rs:14`).
- **Asks stop at you, one chat at a time.** A call that needs a decision ends the agent's turn
  (`awaiting_call_id`) until you answer it in that agent's chat (`Chat::decide`, `chat.rs:1954`).
  - A call needs a decision when its policy is ask, when its path or page is protected, or when
    the sentinel leaves it to you.
  - While the agent waits, it sends its hirer nothing (`agents::report` returns `None`,
    `agents.rs:174`). The hirer and the Director never hear about it.
- **Turns without you.** A tree may run 100 turns since you last wrote in it, then it pauses
  (`agents.rs:21`).
- **Recall.** `history_search` and `history_read` read only the chat's own history, never its
  hires' chats (superagent open question 2, decided that way).
- **The sidebar** shows each Director chat followed by its tree (`left-sidebar.tsx:79`). No page
  shows every agent together, or what is waiting on you.
- **Live updates.** The account already has an events stream (`/api/sessions/events`,
  `chat.rs:4312`).

## Your Pi setup, and what this plan takes from it

Your Pi (`~/.pi/agent`) runs version 1.5.2 with two extensions:

- **`python-session`** gives the model one persistent Python kernel as its main tool. Inside it:
  - data stays in variables, and only what's printed reaches the model's context;
  - `llm.map` fans work out to cheap models;
  - `models.pick` chooses models from LMArena boards plus your own graded spot checks;
  - `agent(task, tier, background=True)` runs subagents as separate pi processes, at most 2
    deep, and a message arrives when one finishes;
  - `history.search(..., scope='current'|'project'|'all')` searches past and compacted sessions;
  - `web`, plus `review`/`autoreview`, where a cheap model reviews each diff and wakes the agent
    when it finds a bug.
- **`context-guard`** reminds the model of its context use at 50% and 75%, and gives it a
  `compact_context` tool that compacts at the end of the turn without stopping the run.

Pi's subagents never ask anyone anything: they run until they finish. So Pi has nothing like
asks going up, and that part of this plan is new.

What this plan takes from Pi:

- reading other agents' history (Pi's `scope`), limited here to your own hires below you;
- a tree that runs deeper than one level, with messages that wake the hirer (Director has these
  already).

Code mode, cheap fan-out, choosing models by graded results, automatic review and the web tools
are the "robust tools" work. They get their own plan (see Follow-ups).

## A conflict with yesterday's plan

`plans/director-chats.md` made every chat a chat with the Director, with nothing but notes,
settings and the wiki carried between them. You now describe one Director session that runs
forever. My pick reconciles the two without undoing yesterday's work (question 1):

- every chat with the Director sees the whole company;
- the one you keep (star it) is the long-running one.

## Options and picks

### 1. One Director session, or many chats

- **(a) Pick: no new concept.**
  - Every chat with the Director sees every agent of your account (§3).
  - A chat runs forever already: compaction keeps it going and `history_*` reads what compaction
    took out.
  - Star the one you keep. Its knowledge is the board (§3), the wiki, its notes and its own
    history, so it doesn't need to hold the company in its context.
- (b) A "main" flag. One chat is the main Director: the app opens it by default, it can't be
  deleted, and only it may hire. Other chats become plain. This reverses yesterday's plan and
  adds a column, a guard and UI.

### 2. Who answers an ask

When a hired agent's call needs a decision:

- **(a) Pick: its hirer.** The hirer is woken with the ask. It allows, denies, or passes the ask
  up to its own hirer. A chat with the Director passes to you. It's the hirer that knows the job.
  Each hop costs one model turn of the hirer's.
- (b) Only Director chats decide: managers forward without a turn. This is cheaper, but the one
  deciding knows less.

**You can always answer any ask yourself**, whoever holds it, from the swarm view or the agent's
chat. The first answer wins. The existing decide is already one transaction, so two answers can't
both count.

### 3. What a hirer may decide (your "allowed to")

Today a hire copies its hirer's policies. So anything a hire must ask about, the hirer would also
have to ask about, and "what it could do itself" grants nothing. Authority has to be your
explicit choice:

- **(a) Pick: one setting, "Agents' asks go to": the hirer first, or you.**
  - It sits in Settings → Director, next to the allowance.
  - Per-tool control stays where it is now: a tool's policy decides whether a call asks at all.
  - Some asks always go to you, whatever the setting:
    - a file tool on a name the machine protects (`.env`, keys);
    - a change to the wiki's `index`, `agents/` or `skills/` pages, or to the `agents` or
      `soul` notes. These change what every agent is told, or hold secrets.
  - A Director chat's own asks go to you, since nobody is above it.
- (b) A fourth policy per tool ("Agents decide"). It's finer-grained, but adds a column of
  choices to every tool in Config → Tools.
- (c) Per kind of ask (policy asks, sentinel referrals, MCP): more knobs than the problem needs.

**Default: the hirer first, for every account.** That's the point of the feature, and the floor
above keeps the dangerous categories with you. *Else:* "you" by default, and each account
switches it on.

**The sentinel's referrals** (a shell command it leaves to you) **go up like other asks.** They
are exactly the calls you'd want the Director to judge. *Else:* they always come to you.

### 4. How deep

- **(a) Pick: 6 levels below the Director, managers on levels 1 to 5, workers on any.** Budgets
  roll up and are checked before every call, so depth doesn't widen spend.
- (b) No limit: the budget is the only guard.
- (c) Keep 3.

### 5. Turns without you

The limit is 100 turns per tree since you last wrote in it. A company working overnight, with
asks waking hirers, runs out of that in hours. Most turns spend from the allowance, but a worker
on Claude Code or Codex spends your subscription instead, so a turn count still matters.

- **(a) Pick: a setting next to the allowance, "Turns without you", default 100.** Your answer to
  an ask counts as writing, as it does now.
- (b) A fixed, higher number (500).

### 6. Papercuts

You asked earlier for a place where agents complain loudly. It fits here, as complaints filtering
up:

- **(a) Pick, as the last step:**
  - one wiki page per complaint under `papercuts/`, since one shared page loses updates when two
    agents write it;
  - a line in the system prompt saying to file one when a tool, instruction or limit gets in
    the way;
  - a manual page;
  - the swarm view shows how many are open.
- (b) Its own plan, later.

## Interfaces

### Schema (migration 48, additive)

```sql
-- Who answers the call in awaiting_call_id: NULL is the user (today's only case), else the agent
-- (a chat session) the ask was sent up to. Cleared with awaiting_call_id.
ALTER TABLE chat_sessions ADD COLUMN awaiting_with INTEGER
    REFERENCES chat_sessions(id) ON DELETE SET NULL;
-- Settings → Director: who answers hired agents' asks, and the turns a tree may run without you.
ALTER TABLE director_settings ADD COLUMN asks_go_to TEXT NOT NULL DEFAULT 'hirer'
    CHECK (asks_go_to IN ('hirer', 'user'));
ALTER TABLE director_settings ADD COLUMN unattended_turns INTEGER NOT NULL DEFAULT 100
    CHECK (unattended_turns BETWEEN 10 AND 10000);
```

An older build ignores `awaiting_with` and shows the ask in the agent's chat, as today, so a
rollback keeps every ask answerable.

### Where an ask goes (pure, in `agents.rs`)

```rust
/// Who answers the call agent `asker` waits on: its hirer when the account sends asks up and
/// the call isn't one only the user may answer (`Ask::user_only`), else the user. A chat with no
/// hirer (a chat with the Director) asks the user.
pub fn first_holder(asks_go_to: AsksGoTo, hirer: Option<i64>, ask: &Ask) -> Holder;
/// Where `pass` sends an ask held by `holder`: its hirer, or the user above a Director chat.
pub fn next_holder(holder_hirer: Option<i64>) -> Holder;
pub enum Holder { User, Agent(i64) }
```

`Ask` names why the call waits: `Policy`, `SentinelReferral`, `Protected` (file name, guarded
wiki page or note). `user_only` is true for `Protected`. The existing checks already produce
these reasons; the plan names them instead of collapsing them to "waiting".

A hirer counts as waiting while one of its hires waits on an ask held above it, as it does for a
timer (`sessions::waiting`). So a manager that passes an ask up doesn't also send its hirer a
report saying only that.

### The ask message

When an ask is sent to agent H, H's chat gets a queued message from the asker, as reports
come (`chat_store::queue_from`), and H wakes. The message reads:

```
Ask from #12 Fix login (worker, hired by #7): shell_run `git push origin fix-login` in C:\src\app.
Why it asks: the sentinel left it to the user (pushes to a remote).
Passed up by: #7 Login manager: "outside my brief".
Answer with agents_decide {"agent": 12, "call": "call_9f2", ...}.
```

### The new tool `agents_decide` (agents toolset, hirers only)

```json
{"agent": 12, "call": "call_9f2", "decision": "allow" | "deny" | "pass", "note": "why, for the agent and the user"}
```

- It is refused unless the caller holds that agent's ask and `call` is still the call waiting.
  That is a compare-and-set in one transaction, so a stale or second answer changes nothing.
- **allow** runs the call and goes on with the agent's turn, as your Allow does.
- **deny** gives the call an error result: "denied by #7 Login manager: <note>".
- **pass** moves the ask to the next holder, with the note.
- The asker's chat gets a notice naming who decided and why, so every decision is on record where
  the call is.
- An agent's decision isn't your word. Your Allow resets the tree's turns without you
  (`sessions::attended`); an agent's doesn't, or agents could keep a tree running forever by
  approving each other.

### What the Director sees

- **`agents_overview`** lists the caller's whole subtree:
  - for a chat with the Director, every agent of the account, all trees;
  - for a manager, everything below it.
- Each agent's row:
  - id, hirer, level, role, type, title, model, machine;
  - what it's doing: working; waiting on an ask held by #n or by you; waiting for a timer or a
    background command; paused (budget, turns without you, stopped); idle;
  - budget and spent, last active time, and its newest report's first line.
- At most 200 rows, in tree order. Idle agents with no turn in 7 days are counted per hirer
  instead of listed.
- The same function serves the tool and the web (`agents::board`), so they can't disagree. It's
  derived on each read, with no new state.
- **`history_search` and `history_read` gain `agent`.** It must be an agent in the caller's
  subtree (any of the account's, for a Director chat), and the tool then reads that agent's whole
  history. Another account's agents, or a sibling's, are refused as "no such agent".

### Routes

- `GET /api/agents` returns the board for the account, plus the asks you hold and the paused
  trees. It checks the signed-in account, like `/api/sessions`.
- Answering stays `POST /api/sessions/:id/decision`. It now clears `awaiting_with` too.
- `GET/PUT /api/director` gains `asks_go_to` and `unattended_turns`.

### The swarm view

A page, **Agents**, on the left strip next to Wiki:

1. **Needs you**: asks you hold, each with the call, who passed it up and their notes, and
   Allow and Deny buttons. Below them, paused trees, each with a link to the chat that can resume
   it.
2. **The company**: every tree as an indented list. Each row shows title, role or type, model,
   machine, a state chip, spent of budget, and when it was last active. A row opens the agent's
   chat; asks an agent holds show on its row.
3. A papercuts count linking to `papercuts/` in the wiki (step 8).

It stays live through `/api/sessions/events`. It works at phone width, like the wiki page.

## Tests

Harness tests, each checked by reverting its change:

- A worker's call with an ask policy wakes its hirer with the ask message. `agents_decide allow`
  runs the call in the worker's chat, and the worker's turn goes on. *Revert check:* the hirer
  hears nothing.
- `deny` with a note gives the worker the denial, naming the decider.
- `pass` from a manager reaches the Director. `pass` from the Director reaches you: `awaiting_with`
  is NULL, and `/api/agents` lists the ask.
- Refused: a stale `call`; a decision by an agent that doesn't hold the ask; an agent's decision
  after yours.
- A worker's write to a protected name goes straight to you, whatever the setting.
- With `asks_go_to = 'user'`, every ask goes to you, as today.
- The board: a manager sees only its subtree; a Director chat sees every tree of the account and
  none of another account's; the 200-row cap and the 7-day fold.
- History by `agent`: a Director chat reads a hire's hire. A manager reading its sibling's is
  refused, and so is another account's agent.
- Depth: a manager on level 5 may hire, and nobody on level 6 may.
- Turns without you follow the setting, and its bounds are enforced.
- The migration on a copy of the newest snapshot: integrity checks, and every existing ask still
  waits for you.

## End-to-end check

Free, on a QA daemon at 7787 with a scripted model, as the earlier plans did:

1. A Director chat hires a manager, and the manager hires a worker in a temp folder.
2. The worker's `shell_run` has policy ask. The manager is woken with the ask and passes it up.
   The Director allows it. The command runs, and the worker reports.
3. With "Agents' asks go to: you", the same ask lands in Needs you. Allow there, in headless
   Chrome, runs it.
4. The Agents page shows each state change live: the worker working, the ask held by #manager,
   then by you, then the worker idle with its report line.

## Steps

Each step is its own commit and leaves `pnpm check` green.

1. **Refactor:** move the overview's agent listing into `agents::board`, with output unchanged.
   The tests pass unchanged.
2. **The board covers the subtree** (the account for a Director chat), with the new row fields,
   the cap and fold, and `GET /api/agents`.
3. **Depth to 6**, with the manual's roles page.
4. **History by `agent`.**
5. **Refactor:** name why a call waits (`Ask`) where the checks now return a single `Waiting`.
   The tests pass unchanged.
6. **Asks go up:** migration 48, `first_holder` and `next_holder`, the ask message,
   `agents_decide`, `decide` clearing `awaiting_with`, the hirer's and Director's prompt lines on
   what to pass up, and the manual.
   - The prompt passes up anything irreversible, outward-facing, spending money, touching
     secrets, or outside the brief. That's your own "Ask first" list.
7. **Settings → Director:** "Agents' asks go to" and "Turns without you".
8. **The Agents page.**
9. **Papercuts:** the prompt line, the manual page, and the count on the Agents page.
10. **Docs:** README and ARCHITECTURE. Then the end-to-end check and the full checks.

## Risks

- **An agent approving another agent's request can carry prompt injection up the tree.** A
  worker that read a hostile file asks to run something, and a misled manager allows it.
  Guards:
  - the floor (protected names, the wiki library and the user's notes always come to you);
  - the sentinel still reviews every shell command;
  - every decision is recorded with who made it and why, on the call and in the swarm view;
  - the setting sends every ask to you.
  - What's left: a manager can allow a command the sentinel referred. That is the delegation you
    asked for, so the default is yours to choose (question 3).
- **Cost.** Each ask is one model turn per hirer it passes through. An ask passed up five levels
  costs five turns. Budgets and the allowance cover them.
- **An ask held by a paused agent sits there.** The swarm view lists it with its holder's state,
  and you can answer it yourself. Nothing passes it on automatically, which keeps the rule simple.
- **Big companies.** The board is capped at 200 rows with a fold. Past that, a filter by subtree
  is the next step.

## Rollback and what you'll see

- **Rollback.** The steps are separate commits, each reverting cleanly. Migration 48 only adds
  columns. An older build ignores them, and asks then come to you as they do today.
- **What you'll see:**
  - an Agents page with Needs you;
  - asks arriving in hirers' chats;
  - the Director listing the whole company;
  - hiring up to 6 deep;
  - two new settings in Settings → Director;
  - a new tool, `agents_decide`;
  - `history_*` taking `agent`.
- **Deploying** needs your approval, as always.

## Open questions (my pick first)

1. One session: **every chat sees the company; star the one you keep** · a main flag where only
   it hires.
2. Who answers: **the hirer, who may pass it up** · only Director chats.
3. The setting's default: **the hirer first** · you.
4. Sentinel referrals: **go up** · always you.
5. Depth: **6** · unlimited · 3.
6. Turns without you: **a setting, default 100** · fixed at 500.
7. Papercuts: **here, as step 9** · their own plan.

## Follow-ups (not in this plan)

- **Notifications** when something lands in Needs you (web push on the PWA).
- **A `history_compact` tool** like Pi's `compact_context`: the Director compacts between jobs
  instead of at the window.
- **Robust tools, from your Pi setup:**
  - code mode: a persistent interpreter whose data stays out of context;
  - cheap fan-out;
  - choosing models by graded results (the track record is a start);
  - automatic review of diffs;
  - web search and fetch.
- **The Terminus-style terminal**, its own plan, as discussed.
- **The self-fix loop:** a papercut, then a worker in its own worktree, then checks, then a
  branch, then your go-ahead.
