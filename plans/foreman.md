# Phase D: the foreman

The foreman is now called the Director wherever people and models read about it; `foreman` stays
its id (`plans/director-rename.md`).

Since `plans/director-chats.md` (2026-11-17), an account has one Director with many chats: every
chat the user starts is a chat with it, on an allowance per message instead of a typed budget.
The one-Director-per-account rule and plain chats below no longer hold.

Status: **approved 2026-11-15 with the four picks below; built, pushed, and deployed to TOWER's
7777 the same day** (its database from schema 23 to 32). Parent plan: `plans/v1-roadmap.md`,
phase D. Follows phase C (`plans/machines-as-supply.md`).

## Goal

Roadmap goals 4 and 5: one agent per account takes your work and hands it down a hierarchy.

- **A foreman per account.** You give it work. It hires managers and workers with one tool,
  `delegate`, and picks each one's machine, folders, model and budget.
- **Every agent is a chat.** It runs phase A's loop, as any chat does. You can open it, steer it
  or stop it.
- **Agents run without you, within budgets.** An agent's report starts its parent's next turn. No
  agent spends past its own budget, or past any budget above it.
- **You see the tree,** and what each part of it spent, beside what each supply delivered.

Baseline: `cargo test --workspace` passes 608 tests (544 in directord, 58 in the machine library,
6 in the program), from phase C's final run today.

## What changed since the roadmap

Re-checked in the code today:

- **A turn can't start another turn.** `run_turn` gets the database, the inference client and the
  tool environment (`chat.rs:1983`), not the `Chat` that owns the table of turns
  (`chat.rs:357`). `delegate` needs that, so step 1 gives a turn its `Chat`.
- **Steering already delivers messages between turns.** `chat_queue` (migration 25) is delivered
  at each step boundary (`chat.rs:2136`) and when a turn would end (`chat_store::deliver_or_end`).
  A report is a queued message with a sender.
- **Every provider's price is known before a call,** except variable ones:
  - OpenRouter's catalog, by model id;
  - for Anthropic and OpenAI, the catalog entry each model is priced as (`inference.rs:315-321`);
  - machines and Ollama are free.

  So a call's worst case can be computed before it's made, which is what a budget checked before
  the call needs. OpenRouter's routers have variable prices, which can't be bounded.
- **Your chats and the agents would share a team's 4 turn slots** (`chat.rs:111`). Four busy
  workers would make your own message to the foreman wait.
- **The sentinel treats every user message as "the only authority"** (`sentinel.rs:384-386`,
  `:435`). A brief is a user message written by an agent, so it must not count as yours.
- **Stop ends one chat's turn.** With agents, a stopped child's report would start its parent
  again.
- **Projects** has one row in your database (a read-only count today). The roadmap's question 4
  folds Projects into agent scopes.
- **Which machine served each reply** isn't recorded. Phase C left that to this phase's ledger.

## Assumptions and open questions (my pick first)

1. **Budgets are caps checked before each call, not reservations taken at hire.** This differs
   from the roadmap.
   - **What a budget covers:** each agent's budget covers itself and every agent below it.
   - **Before each model call:** the call's worst case is reserved against its agent's budget and
     every budget above it, in one transaction. The reply's real cost then replaces it.
   - **What it guarantees:** no dollar is spent twice, and no tree spends past its cap.
   - **What it doesn't:** a parent may hand out more than it has. Its children then share what's
     left, and the first to spend it wins.
   - *Else:* the roadmap's reservations. A child's whole budget is taken from its parent's at
     hire, and the unspent part comes back when it finishes. That guarantees a child its budget.
     It also needs a "finished" state for every agent, and a manager never finishes, so its whole
     budget stays locked.
2. **A cap on unattended turns: 100 in one tree since your last message, then it pauses.**
   Budgets don't bound free models (a machine's, Ollama), so a loop of briefs and reports on them
   would never end. A message from you anywhere in the tree resets the count.
   - *Else:* budgets only.
3. **Managers keep notes in `.director/notes.md` in their first folder.** The roadmap says a
   manager's memory is files it edits. `AGENTS.md` is yours, and often in git.
   - *Else:* `AGENTS.md`, or no notes file, leaving the chat's own compaction summaries.
4. **Agent turns get 3 of a team's 4 slots,** so your own message never waits behind them.
   - *Else:* agents and your chats share all 4, as now.

Assumed, not asked:

- **Carried from the roadmap:**
  - unattended turns, with budgets as the guard (question 2);
  - 200 calls and 2 hours per turn (question 3);
  - the sentinel stays on (question 5);
  - Projects folds into agents (question 4).
- **Decision 8 changes.** A turn still never resumes after a crash. Instead its parent is told,
  and decides what to do.
- **Starting the foreman.** It is pinned at the top of the chat list. You start it there with a
  model and a budget, which has no default amount. "New chat" still starts a plain chat. That's my
  reading of "the foreman is the account's default chat".
- **Agents are private** to the account, like any chat. They run in the team the foreman was
  started in, and moving the foreman to another team moves its whole tree.
- **Who creates agents.** You create the foreman. Managers and workers come only from `delegate`.
  The tree is at most 3 deep below the foreman: managers at depths 1 and 2, workers at 1 to 3.
- **What a child starts with:**
  - its parent's tool settings;
  - its parent's model, unless the brief names another;
  - the parent's thinking level and reply limit on the same model; on another model, the model's
    default level and its own reply limit where the provider lists one.
- **Unknown costs count as zero against budgets,** as they do in spend today: a call cut by Stop,
  or a failed attempt the provider may still bill. Sentinel reviews are counted after they run,
  and cost cents.
- **Parallel workers in one folder can collide.** The prompts say to give parallel workers
  separate folders. A worktree per worker is later.
- **Claude Code and Codex as workers are not in this phase.** Each needs its own runtime adapter,
  and its vendor's terms need reading first.
- **No paid calls,** except one optional check at the end that waits for your approval.

## Options

**1. How delegation returns.**

1. **Asynchronously (pick).** `delegate` returns at once. The child's report comes back later as
   a message, which starts the parent's next turn.
   - **Durable:** waiting is rows, not a task in memory, so a restart loses nothing.
   - **No slot deadlock:** the parent's turn holds no slot while its children work.
   - **Long-lived managers:** a manager can live for months.
   - **Costs:** one call of the parent per report it wakes for, and the waking code below.
2. **Blocking, as Claude Code's Task tool.** The child runs inside the parent's tool call, and its
   answer is the tool result.
   - **Pros:** simpler for the model.
   - **Slots:** each waiting parent holds its slot. A foreman and 3 managers fill a team's 4
     slots, and their workers then wait forever.
   - **Restarts:** a restart kills the whole chain mid-call.
   - **Managers:** a long-lived manager can't exist.

**2. Budgets.** Question 1 has the options.

**3. Where a brief or a report is stored.**

1. **A user entry with a sender (pick).** A new column, `from_session_id`, marks it.
   - The model gets it as a user message whose text names the sender.
   - The UI shows it as a card.
   - Steering already delivers user messages.
2. **A new entry kind.** It's the cleaner name, but `chat_entries`' CHECK lists the kinds, so it
   means rebuilding the table, as migration 24 did, for the same behavior.

**4. How the chat list learns that an agent started or stopped.**

1. **An events stream of the session list (pick):** `GET /api/sessions/events`. It works like a
   chat's events, and sends nothing while nothing changes.
2. **Poll while anything runs:** one request every 2 s per open tab. Rejected: phase B removed
   exactly this kind of churn.
3. **Refresh on navigation only.** The tree would go stale, which defeats watching a factory.

**5. The guard for free models.** Question 2 has the options. A third: every child turn asks you
first, the roadmap's *else* for its question 2. That's safe, but it isn't a factory.

## How it works

### Agents

- **An agent is a chat with a role:** `foreman`, `manager` or `worker` (`chat_sessions.role`). A
  plain chat has none and behaves exactly as today.
- **Parent and budget:** a manager or a worker has a parent (`parent_id`), and every agent has a
  budget (`budget_nanos`). The foreman has no parent, and there is one per account (a unique
  index).
- **A role changes three things:**
  - the role paragraph in the chat's system entry, frozen like the rest of the prompt;
  - whether `delegate` and `overview` are offered: to the foreman and managers only, and refused
    from others if called;
  - reporting: managers and workers report to their parent; the foreman's answers are for you.

The role paragraphs, after `BASE_PROMPT`:

- **Foreman:** "You are the user's foreman. You run their work across their computers by hiring
  agents with delegate: a manager to own a folder for ongoing work, a worker for one job. See their
  machines, the models you may use, your budget and your agents with overview. A brief must stand
  alone: the agent sees nothing of this chat. Give parallel workers separate folders. Reports come
  back as messages when an agent's turn ends, so you needn't wait in a turn. Use cheaper models for
  simple jobs. Tell the user what you hired and why, and what came back."
- **Manager:** "You are a manager, hired by #{parent}. You own this chat's folders across briefs.
  Do small jobs yourself, and hire workers with delegate for jobs that can run on their own or in
  parallel. Keep what later work here needs to know in .director/notes.md in your first folder,
  and read it when a brief arrives. End each turn with a short report for #{parent}: what was done,
  how it was checked, what is left."
- **Worker:** "You are a worker, hired by #{parent} for one job: the brief. You can't ask the user
  anything; if you're blocked or need a decision, stop and say so in your report. End with a short
  report: what you did, how you checked it, what is left."

### Delegating

Two tools in a new toolset, Agents:

- **`delegate`:** "Hire an agent to work on its own, or give one you hired more work. It returns
  at once, and the agent's report comes back to you as a message when its turn ends. The agent
  sees nothing of this chat: put everything it needs in the brief." Its arguments:
  - `brief` (required): 1 to 20,000 characters;
  - `agent`: one of your agents, to brief instead of hiring a new one; then only `brief` and
    `budget_usd` may be given;
  - `role`: `worker` (the default) or `manager`;
  - `title`: a few words for the list of agents; default: the brief's first line;
  - `machine`: a machine's name from `overview`; default: where yours run;
  - `folders`: on that machine; default: yours, when it's your machine;
  - `model`: `{provider, model, on}` copied from `overview`, `on` being the machine for a
    machine's model; default: yours;
  - `budget_usd`: required for a new agent: more than 0, and at most your own budget. With
    `agent`, it sets that agent's budget.
- **`overview`:** "See what you can hire with and whom you've hired: the user's machines, the
  models you may use with their prices and windows, your budget, and your agents with what each is
  doing." It takes no arguments.
  - **Models:** the account's pinned models, and yours.
  - **Budget:** its limit, what's spent, what's reserved, what's left, and which budget above you
    caps it, if any.

What `delegate` does:

- **Checks before anything is stored.** Each failure is an error result the model can read:
  - the role may delegate, and the new agent isn't too deep;
  - the machine is the account's, and online, since its folders must be checked;
  - the folders pass the machine's own check (`Op::CheckFolders`);
  - the model's provider is ready for the team;
  - the budget is in range;
  - `agent` is one of this agent's own.
- **A new agent** is created in the parent's account and team, with the brief as its first
  message. The tool result names it: id, role, title, where it runs, its model and its budget.
- **With `agent`,** the brief goes to that agent: its running turn takes it at the next step, or
  it starts a turn.
- **Exactly once.** The child, its brief and the tool result commit in one transaction, and the
  child's turn starts after the commit. A crash in between leaves the child marked as running,
  which startup repairs and reports (below).

### Reports and waking

- **When an agent reports.** A manager's or a worker's turn reports to its parent when it ends and
  none of the agent's own agents is still working. So a manager doesn't report "waiting for my
  workers" and wake its parent for nothing.
- **What a report says.** The final reply, or how the turn stopped (the notice's text), cut at
  20,000 characters. It goes into the parent's `chat_queue` with its sender, for example:
  - "Report from worker #12 (Fix the login form): …";
  - "Worker #12 (Fix the login form) stopped without a final answer: …".
- **Not reported:**
  - a turn you stopped: its report is queued, but wakes nobody;
  - a turn waiting for your approval: it reports when it ends;
  - a compaction you asked for.
- **Waking.** A message queued from an agent (a brief or a report) wakes its chat, unless that
  chat is paused. A running turn takes it at its next step, as steering does. An idle chat starts
  a turn on it.
- **No message left behind.** A turn's end and a wake are one atomic step under the turns lock. A
  wake that finds the turn ending marks it to go round once more.
- **Restarts.**
  - Startup repairs every agent turn a crash cut off, as today, and queues "interrupted by a
    restart" for its parent.
  - Shutdown's stop queues "stopped: the server stopped" the same way.
  - After the server starts, every agent with agent messages queued, and not paused, is woken.

### Budgets

- **The worst case of a call**, compactions included:
  - the estimated prompt tokens (compaction's estimate, which errs long) at the higher of the
    prompt and cache-write prices, at the tier that size falls in;
  - plus the reply limit at the completion price.

  A free provider's worst case is 0. In a chat with a budget, a variable or unknown price refuses
  the call: "its price isn't known, so a budget can't hold it".
- **Before each attempt,** in one transaction on the single writer connection: for the chat and
  each agent above it, check that spend plus reservations plus the worst case fits the budget.
  - **Spend and reservations** are each agent's whole tree's: its own calls and sentinel reviews,
    and every agent's below it.
  - **When it fits,** the worst case is stored as the chat's reservation (`reserved_nanos`).
    Storing the reply, or the failure, clears it. Startup clears every reservation a crash left.
- **When it doesn't fit,** the turn ends with a notice saying whose budget ran short and what's
  left, and the chat pauses until your next message. Raise the budget in the Config tab first.
- **Plain chats** have no budget, and behave as today.

### Pausing and Stop

- **`paused`** says why an agent won't start a turn on its own until your next message:
  `stopped`, `unattended` or `budget`.
- **Stop on an agent** stops it and every agent below it, and pauses them all. Their reports are
  queued, and wake nobody.
- **Resuming.** Your message or decision in a paused chat unpauses it and starts its turn, taking
  what's queued first. A brief from its parent unpauses it too: a parent you've resumed can resume
  its agents. The budget check and the unattended count still apply to the turn that starts.
- **The unattended count** lives on the tree's root:
  - each turn started by a brief, a report or a restart adds one;
  - your message or decision anywhere in the tree resets it;
  - at 100, the turn doesn't start: its chat pauses (`unattended`), with a notice.

### Slots, the sentinel, Projects

- **Slots.** A turn you didn't start (a brief, a report, a restart) first takes an agent slot,
  then the team's slot. A team has 3 agent slots. Your own turns use the team's 4, as now.
- **The sentinel hears only you.** An agent's reviews see the messages you wrote, in its chat and
  in every chat above it, never briefs or reports. Its folders are the chat's, which its parent
  chose within what the machine shares.
- **Projects is removed:** its toolset, routes, page and tab.
  - Migration 28 takes `projects` out of stored hidden toolsets and tool policies.
  - The `projects` table and its one row stay. Dropping it later needs your OK.
  - A chat whose system entry froze `list_projects` and `create_project` is told at its next
    message that they're off, as with a hidden toolset.

### The web app

- **The chat list:**
  - the foreman at the top, with its agents indented beneath, each with a status dot: working,
    asking, or paused;
  - plain chats below;
  - with no foreman yet, "Start your foreman" opens the new-chat page with a budget field.
- **Briefs and reports** show as cards naming the sender, with a link to its chat. A `delegate`
  result links to the agent it hired.
- **The Config tab** shows, for an agent:
  - its role and who hired it;
  - its budget, editable;
  - what it and its agents spent, and what's left;
  - its agents.
- **A paused chat** shows why, above the composer.
- **Stop** on an agent with agents is labelled "Stop all".
- **The list** comes from `GET /api/sessions/events`.

### The ledger

- **`GET /api/ledger`:** the caller's chats over the last 30 days.
  - **Supply:** per team and provider, and per machine for machines' models. Each row has calls,
    tokens, cost and unpriced calls. Sentinel reviews are a row of their own.
  - **Demand:** per agent tree (by its root) and per plain chat, with calls and cost.
- **Each reply records the machine that served it** (`chat_entries.model_machine_id`, migration
  32).
- **The Usage tab becomes the ledger.** OpenRouter's account and catalog pages move behind
  Settings → Providers → OpenRouter (the roadmap's question 4).

## Interfaces

```rust
/// An agent's place in its tree (`chat_sessions.role`). A plain chat has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Role { Foreman, Manager, Worker }

/// Why an agent starts no turn on its own until the user's next message (`chat_sessions.paused`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Paused { Stopped, Unattended, Budget }

/// Another agent, as an entry or a queued message names it.
pub struct AgentRef { pub id: i64, pub title: String, pub role: Role }

pub struct Session {
    // ...as now, plus:
    /// `null`: a plain chat.
    pub role: Option<Role>,
    /// The agent that hired it; `null` for a foreman or a plain chat.
    pub parent_id: Option<i64>,
    /// What it and every agent below it may spend; set on every agent, `null` on a plain chat.
    pub budget: Option<UsdNanos>,
    pub paused: Option<Paused>,
}

pub struct NewSession {
    // ...as now, plus:
    /// Only `foreman`: 409 when the account has one. Managers and workers come from `delegate`.
    pub role: Option<Role>,
    /// Required with `role`, refused without: more than 0.
    pub budget: Option<UsdNanos>,
}

pub struct SessionUpdate {
    // ...as now, plus:
    /// Agents only: more than 0. A paused chat stays paused until a message.
    pub budget: Option<UsdNanos>,
    // `team_id` on a manager or worker: 400; on a foreman it moves the whole tree.
}

pub struct SessionContext {
    // ...as now, plus:
    /// For an agent: its budget and what its tree spent and has reserved, what's left (the least
    /// left of it and every agent above it), and its agents.
    pub agent: Option<AgentBudget>,
}

// ChatEntry::User and QueuedMessage gain `from: Option<AgentRef>`: the agent that wrote it.

impl Inference {
    /// The most `model` on `route` can cost for a call of `prompt_tokens` that replies with at
    /// most `output_tokens`. `Unpriced` when its price is variable or unknown.
    pub async fn worst_case(&self, route: &Route, model: &str, prompt_tokens: u32,
                            output_tokens: u32) -> Result<UsdNanos, Unpriced>;
}

impl Chat {
    /// The methods that start a turn (`create`, `send`, `decide`, `run_anyway`, `compact`) take
    /// `self: &Arc<Self>`, as `follow` already did, and the turn task holds that `Arc`, so a turn
    /// can start another turn. (Built in step 1 in place of `Arc::new_cyclic`, which needed a
    /// `Weak` field for the same thing.)
}
```

- **The budget decision is a pure function** over the chain of caps, each with its budget, spend
  and reservations, plus the worst case. It returns the first cap that's short, with what's left.
- **The stop signal becomes a reason:** `watch<Option<StopReason>>` with `User` or `Shutdown`, in
  place of `watch<bool>`. A user's stop pauses, and a shutdown's reports.
- **Migrations,** each with its step:
  - **28:** `projects` leaves stored `hidden_toolsets` and `tool_policies`.
  - **29:** `chat_sessions` gains:
    - `role`, CHECKed to the three names;
    - `budget_nanos`, CHECKed to be set exactly when `role` is, and more than 0;
    - `reserved_nanos`, `NOT NULL DEFAULT 0`;
    - a unique foreman per account.
  - **30:**
    - `chat_sessions.parent_id`: `REFERENCES chat_sessions(id) ON DELETE CASCADE`, CHECKed to be
      set exactly for managers and workers;
    - `chat_entries.from_session_id` and `chat_queue.from_session_id`;
    - an index on `parent_id`;
    - a trigger that keeps a child in its parent's account.
  - **31:** `chat_sessions.paused` (CHECKed to the three reasons) and `unattended_turns`.
  - **32:** `chat_entries.model_machine_id`.
- **Routes:**
  - new: `GET /api/sessions/events` (server-sent events: `sessions`, the whole list) and
    `GET /api/ledger`;
  - gone: `GET` and `POST /api/projects`;
  - `POST /api/sessions/:id/stop` on an agent stops its tree.

## Tests

In the repo, beside their neighbors. Each is watched failing with its step reverted, by mutant
scripts as in phases A to C.

- **Budgets** (the pure decision, with property tests): it never allows a call that takes any cap
  in the chain past its budget, and it always allows a call that fits them all. It names the first
  cap that's short.
  - **Worst case:** priced at the tier the prompt falls in; cache writes at their price when that
    is higher; free is 0; a variable price is `Unpriced`.
  - **Chats:**
    - a foreman stops at its budget, with a notice, and pauses;
    - a child near its parent's cap stops there, not at its own;
    - of two siblings that each fit alone but not together, one call runs and the other stops;
    - a reservation a crash left is cleared at startup;
    - an unpriced model is refused in an agent and allowed in a plain chat.
- **Delegating:**
  - `delegate` hires a worker whose turn runs on its model in its folders;
  - its final reply arrives in the parent as a report, from the worker, and starts the parent's
    turn;
  - a report that arrives while the parent runs is taken at its next step;
  - briefing an existing agent queues to it while it works and starts it when idle;
  - a manager whose workers still work doesn't report;
  - workers can't delegate: it isn't offered, and a call anyway is refused;
  - too deep, another account's machine, an offline machine, folders outside its shares, a model
    with no key, and a budget out of range are each refused with a readable result;
  - the child, its brief and the parent's result commit together;
  - a report is cut at 20,000 characters;
  - moving the foreman to another team moves its tree, and moving a child is refused.
- **Waking:** a wake that lands while the turn ends still runs, as a race test on a gated fake
  model, repeated with different gates.
- **Pausing:**
  - Stop on the foreman stops its running workers and pauses all;
  - their reports wake nobody;
  - your next message to the foreman runs with them;
  - its brief unpauses a worker;
  - the 101st unattended turn pauses with a notice;
  - your message resets the count;
  - after a restart, an interrupted worker's parent gets the report and runs.
- **Slots:** with 3 agent turns running, your own turn starts at once; a 4th agent turn waits.
- **Sentinel:** a worker's review input holds the user's messages from the foreman's chat and its
  own, and no brief or report.
- **Projects:** a stored `projects` id is gone after migration 28; `list_projects` is an unknown
  tool; the routes are 404.
- **Migrations 29 to 32:** each CHECK refuses what it should, and existing chats are plain chats.
- **The session list stream:** a turn starting or ending in another chat of yours sends the list;
  another account's chats send nothing.
- **The ledger:** supply and demand sum to the same total, a machine's replies are its own row,
  and another account's calls are left out.

**End to end, free.** A script in the scratchpad runs the QA daemon on 7787 with a fresh data
folder, and a fake model server scripted by what each request contains:

- **A small job:** the foreman calls `overview`, then hires two workers into two scratch folders.
  Each writes a file and reports. The foreman wakes for each report and answers.
  - **Checked:** the tree in `GET /api/sessions`, the reports in the foreman's transcript, the
    files on disk, the list stream's events in order, and a spend of 0. Afterwards, no model
    requests for 30 s.
- **Stop all:** a worker's reply streams slowly. Stop on the foreman cuts the worker's call within
  a second and pauses all three. No model requests follow for 20 s. Your next message resumes
  the foreman with the stopped report.
- **A restart:** kill the daemon while a worker streams, and start it again. The foreman receives
  the worker's interruption report and runs a turn.
- **The browser:** the tree, the cards, the Config tab's agent section and the paused note.

**Optional paid check, only with your approval:** Haiku 5.5 as the foreman with a $0.20 budget,
hiring two Haiku workers to write two small files in a scratch folder. It checks that a real model
uses `delegate` and `overview` sensibly, and that real costs reach the budgets. About $0.05 to
$0.15.

## Steps

Each step leaves `cargo test --workspace`, fmt, clippy and `pnpm check` green, and carries its docs
(`docs/ARCHITECTURE.md`, `README.md`):

1. **Structural: a turn holds its `Chat`**, with no change in behavior and the existing tests
   unchanged. *Built:* the turn task gets an `Arc<Chat>`; 608 tests pass unchanged.
2. **Projects out,** with migration 28. *Built:* 604 tests (540 in directord): three tests of the
   gone feature and two binding exports went, migration 28's test came. Three mutants of the
   migration each fail it.
3. **The foreman and budgets,** with migration 29:
   - the role and its paragraph;
   - starting a foreman;
   - `worst_case`;
   - the check and the reservation before each call;
   - `budget` in updates;
   - the Config tab's numbers in the API.

   *Built* (`budget.rs`): 622 tests (558 in directord), and each of 15 mutants (the check, the
   hold, its release, the worst case, the foreman's start and prompt) fails one. Where it differs
   from the plan above, for now:
   - **One hold per call,** kept through its retries, where the plan says "before each attempt":
     a retry adds no spend, so the hold taken for the first attempt still fits.
   - **A short budget ends the turn with a notice,** without pausing: `paused` is step 6's.
   - **The foreman's paragraph is short** ("the agent they hand their work to", within a budget):
     the plan's names `delegate` and `overview`, which come with step 5 and its paragraph.
   - **`AgentBudget`** has the budget, spent, held and left; its agents and the budget above that
     caps it come with step 5, as does naming that budget in the notice.
   - **`Role` is `AgentRole` in TypeScript,** where `Role` is already a member's role in an org.
   - **A budget already passed** (by reviews, or lowered) refuses free calls too: the check is
     spent + held + worst case within the budget, as written above.
4. **The sentinel hears only you.**
5. **Delegating and reports,** with migration 30:
   - `delegate` and `overview`;
   - briefs and reports, from their senders;
   - waking;
   - agent slots;
   - depth;
   - moving a tree to another team.

   *Built in parts,* each its own commit, and step 4 among them: it needs migration 30's
   `parent_id` and `from_session_id`, so it comes after the first part.
   - **5a:** migration 30, budgets over trees (each cap's spend and holds are its tree's, a hold
     counts against every budget above it, the notice names the short one, and
     `AgentBudget::capped_by` names a budget above that leaves less), and moving a tree. Agents
     are still made only by hand (in tests) until 5b. `AgentBudget` has no list of agents: a
     client finds them by `Session::parent_id`. *Built:* 627 tests (563 in directord); each of 7
     mutants fails one.
   - **Step 4** *built:* a review reads the user's own messages (no `from_session_id`) in the chat
     and every chat above it, newest first across them by entry id; the reviewer's policy says
     so. Each of 3 mutants fails its test.
   - **5b:** `delegate` and `overview`, with depth, briefs, reports and waking, in one commit:
     `delegate` says the report comes back, so it can't land before reports do. **5c:** agent
     slots.
   - **5b** *built* (`agents.rs`): 643 tests (579 in directord); each of 13 mutants (who is
     offered and may call `delegate`, depth, a hire's budget, when and whether a report is queued,
     the brief's sender, briefing another's agent, and each way a wake can be lost or run empty)
     fails one, and so do 2 more found reading the diff (`overview` listing the dearest prices,
     and a model twice). Where it differs from the plan above, for now:
     - **`from` is the sender's id** on `ChatEntry::User` and `QueuedMessage`, not an `AgentRef`:
       the entry's text already begins by naming it ("Brief from foreman #1 (…):", "Report from
       worker #12 (…):").
     - **An agent's message is always queued** (`chat_store::queue_from`), whatever runs in its
       chat, then wakes it (`Chat::wake`). A wake that finds a turn starting or running marks it
       (`TurnState`'s `again`) under the turns lock; the turn takes itself out of the table under
       that lock as it ends, and wakes the chat again if marked. A woken chat with nothing left
       queued makes no call. A chat waiting for the user's decision isn't woken: the turn the
       decision resumes takes the queue at its next step.
     - **A hire on another model** gets that model's default thinking level and the default
       reply limit (8,192), not "its own reply limit where the provider lists one".
     - **Stop on an agent still reports and wakes its parent** until step 6 pauses.
     - **`overview`** is JSON with `your_budget`, `machines`, `models` (each once, at its list
       prices in dollars per million prompt and reply tokens: not a long prompt's tier or a cache
       write's, which only the budget check counts) and `your_agents`.
   - **5c** *built,* after a commit with no change in behavior that starts a hire's turn through
     `wake` too, so every turn an agent's message starts is `Start::Woken`. It takes one of its
     team's 3 agent slots (`MAX_AGENT_TURNS`) before the team's slot. 644 tests (580 in
     directord); each of 4 mutants (a woken turn without an agent slot, 4 agent slots, agents
     outside the team's 4, an agent slot taken after the team's) fails one.
6. **Stop, pausing and the unattended count,** with migration 31, plus restart and shutdown
   reports.

   *Built in parts,* each its own commit:
   - **6a:** the stop signal carries why (`StopReason`: `User` or `Shutdown`). A shutdown's
     notices begin "Stopped as the server shut down" (the plan's "stopped: the server stopped"
     reads badly before "while the model was replying"), its skipped calls say "not run: the
     server shut down", and a worker it stops reports that. Each of 3 mutants fails a test.
   - **6b,** pausing and the unattended count in one commit, since both are migration 31. Where
     it differs from the plan above:
     - **A short budget pauses only when the call can't fit even once the calls in flight
       land** (`budget::Short::held_up`). Short only for what other agents' calls hold, the turn
       ends without pausing, and the next report starts it again; pausing there would stall the
       tree until you came back, behind a notice telling you to raise a budget that isn't short.
     - **An unknown price pauses as `budget`** too: its notice says the budget can't hold it.
     - **Your message queued into a running turn counts as your word,** as a sent one does.
     - **The 101st turn's notice** is in the chat whose wake was refused, not the root's.

     *Built:* 651 tests (587 in directord); each of 12 mutants (Stop pausing nothing, or only
     its own chat; a wake starting a paused chat; a stopped agent's report waking its parent;
     your message not unpausing, or keeping the count; a brief not unpausing; one turn more, or
     none counted; a short budget not pausing, a held-up one pausing, and `held_up` counting the
     holds) fails one.
   - **6d,** restarts: startup's repair queues each interrupted agent's report for its parent,
     with the repair's own notice ("The previous turn was interrupted before it finished.") in
     place of "interrupted by a restart", and once the server listens every chat an agent's
     message waits in is woken (`Chat::wake_agents`). Known limits: a report queued by a worker
     you stopped as the server died wakes its parent at the next start, and an agent woken
     before its machines reconnect finds them offline. 652 tests (588 in directord); each of 2
     mutants fails the restart test.
7. **The session list stream.** *Built:* `GET /api/sessions/events` sends `sessions` (the whole
   list) at once and when it changes. It reads the list when a turn starts or ends, a claim
   drops, Stop pauses a tree, or a wake pauses a chat (`Chat::list_changed`, a `watch`), and
   every 5 s for the rest: the plan didn't say how it learns of changes, and a signal for every
   write to `chat_sessions` would reach into each route that makes one. 653 tests (589 in
   directord); each of 3 mutants (no signal at a turn's start, or its end, and the same list
   sent again) fails the test.
8. **The web app.** *Built,* as above, and checked in the browser on the QA daemon (7787) with
   the free run below left running: the tree with its dots, report and brief cards with their
   links, `delegate`'s Open, the Config tab's agent section, "Stop all" beside Send while only the
   workers ran, the paused dots and notes after it, a worker's page, and the foreman draft's
   budget field. Where it differs: Stop all shows beside Send while only the agents below work,
   since the chat itself then has no turn to stop; an open chat starts following its events
   when the list says a turn started there; the UI has no tests of its own, as before.

   **The free end-to-end check** (`e2e-foreman.mjs` and `fake-foreman.mjs` in the scratchpad,
   run against a debug build after this step) passed whole on its first run: the small job
   (9 model requests, both files written, both reports, $0 spent, 9 list events, then no
   request for 30 s), Stop all (both worker calls cut 62 ms after Stop, all three paused, no
   request for 20 s, your message resuming the foreman alone with the stopped reports first),
   and the restart (both interruption reports, and the foreman's turn on them). Step 10 runs it
   again after the ledger.
9. **The ledger,** with migration 32, the Usage tab, and OpenRouter's pages moved.

   *Built* in two commits, the API and then the web app:
   - **The API** (`ledger.rs`): `GET /api/ledger` and migration 32 (`model_machine_id`, taken from
     the turn's route). 659 tests (595 in directord); each of 12 mutants (a reply recording no
     machine, a removed machine's calls blocking its removal, earlier calls naming none, the
     window a day long or gone for entries or reviews, reviews with no model call counted,
     compactions left out, every account's chats, each agent its own demand row, a personal
     team named like an org's, a removed machine shown as a provider) fails one. Where it
     differs from the plan above:
     - **Demand rows count unpriced calls** too, as supply rows do: a cost alone would hide
       calls that came without a price.
     - **A supply row names its team** as the web app does ("Personal", or "Org · Team"), and
       a removed machine's calls are a row of their own.
     - **A review with no model call** (a rule's, an allowance) is no call, so it makes no row.
     - Not covered by a test: that a compaction made on a machine records it, the same line as a
       reply's.
   - **The web app:** the Usage tab shows the ledger, a table by supply and one by chat, each with
     its total. OpenRouter's account and catalog pages moved to `/providers/openrouter`, linked
     from Settings → Providers → OpenRouter. A team's spend ("Spent in chats"), which sat on the
     old Usage page beside them but isn't OpenRouter's, moved to the top of Settings → Providers.
     The management key's description names the OpenRouter page. Checked in the browser on the
     QA daemon after the free run: the ledger's two tables and totals (19 calls on Ollama, one
     tree, $0), also at phone width; the team's spend in Settings → Providers; its link closing
     Settings onto the OpenRouter page, then the catalog and a model's page. An old
     `/usage/models` link gets the app's 404 page.
10. **The end-to-end checks,** with their numbers recorded here, and the paid check if you approve
    it.

    **The free run,** on a debug build of step 9's last commit (d9916fa), passed whole. Its
    script now also checks the ledger, and gives the QA daemon no keys at all: it had let
    `OPENROUTER_MANAGEMENT_KEY` through, which no step of the run used.
    - **The small job:** 9 model requests, both files written, both reports, $0 spent, 9 list
      events, then no request for 30 s. The ledger: one tree, 9 calls on Ollama, as many as the
      fake model saw, $0.
    - **Stop all:** both worker calls cut 63 ms after Stop, all three paused, no request for
      20 s, and your message resuming the foreman alone, with the stopped reports first.
    - **The restart:** both interruption reports, and the foreman's turn on them; its transcript
      ends with 33 entries.

    **The paid check,** approved and run on the same build, passed whole and cost $0.003281,
    well under its $0.20 cap. Claude Haiku 5.5 was the foreman, on a QA daemon with only the
    Anthropic key, and was asked to have two workers on its own model write `rivers.txt` (a
    three-line poem) and `primes.txt` (the first ten primes), check them and report.
    - **How it worked:** it called `overview` first. It then hired the two workers, one
      `delegate` call each, giving each $0.05, the model as `overview` listed it, and a brief
      that named the folder, the file, the content and the report it wanted. Both workers
      wrote their file in one call and reported. The foreman read both files after the
      reports, then answered. It took 21 s.
    - **Costs:** 12 calls (8 by the foreman, 2 by each worker), none unpriced. The tree's spend
      equals the sum of its three chats' spends, nothing was held once it was idle, and the
      ledger's single tree row and its Anthropic row both show 12 calls and $0.003281. No
      call came in the 30 s after. Prices are from OpenRouter's catalog, $0.10 and $0.50 per
      million tokens; the first call's $0.000575 checks by hand, cache writes included.
    - **Two things the model did:**
      - **It tried `get_budget` to learn the cost.** That tool reads OpenRouter credits, so
        with no OpenRouter key it errored, and the foreman then called `overview`.
      - **It reported only the workers' cost.** It gave $0.0011, though `overview` showed the
        tree's $0.0031 and the foreman's own calls were two thirds of it.

Steps 5 and 6 go out together: step 5 alone has no Stop for a tree. Nothing is pushed or deployed
without your approval. No new dependencies.

## Risks, rollback, observable changes

- **Agents spend money with nobody watching.**
  - Budgets are checked before each call, against its worst case.
  - Unknown costs count as zero: a call cut by Stop, and a failed attempt that the provider may
    still bill. Sentinel reviews count after they run.
  - So a tree can pass its cap by those amounts, which are cents for reviews and at most one
    call's worth for a Stop.
- **Free models loop.** The unattended count stops them, at 100 turns (question 2).
- **Prompt injection through briefs.** A misled manager can brief a worker to do harm. That
  worker's sentinel judges its calls against your words, never the brief. The machine's shares
  still fence its folders, but within them its parent picks its folders, and the sentinel takes
  those folders as given.
- **Wakes cost calls.** Each report wakes its parent for one call, mostly read from the prompt
  cache. A manager waits until its own workers are done before it reports.
- **Concurrency.**
  - A wake racing a turn's end is one step under the turns lock.
  - A budget check and its reservation are one transaction on the one writer connection.
- **Your own turns** keep one slot of the team's 4 free from agents (question 4).
- **Rollback.**
  - Migrations 29 to 32 add columns. Migration 28 rewrites stored settings, but only to remove a
    toolset that no longer exists.
  - Each migration makes the database unreadable to older builds, as every migration does.
    Rolling back after a deploy means restoring the backup taken before it, which then covers
    migrations 25 to 32.
  - Each step is otherwise one `git revert`.
- **Observable changes:**
  - the Projects toolset, routes, page and tab are gone;
  - agents, `delegate` and `overview`, briefs and reports, the stop of a whole tree, and pausing;
  - routes `GET /api/sessions/events` and `GET /api/ledger`;
  - the Usage tab becomes the ledger, and OpenRouter's pages sit behind Settings;
  - TS bindings:
    - `Session` gains `role`, `parent_id`, `budget` and `paused`;
    - `NewSession` gains `role` and `budget`, and `SessionUpdate` gains `budget`;
    - `SessionContext` gains `agent`;
    - `ChatEntry`'s user entries and `QueuedMessage` gain `from`;
    - `Project` and `NewProject` go.

## Not in this phase

- Claude Code and Codex as workers.
- A worktree per worker.
- Tools from MCP servers, and hooks.
- Sharing an agent with a team.
- Notifying you when an agent asks for approval, beyond its dot in the list.
- Budgets in quota units for subscriptions.
- The polish run's other cuts: the Calculator toolset and the Tauri app.
- Dropping the `projects` table.
