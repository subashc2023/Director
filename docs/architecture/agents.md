# Agents

A chat with a role is an agent. This page covers the roles, hiring, what a hirer sees of its
agents, agent types, how agents talk, what pauses, wakes and schedules them, and tickets. Part of
the [architecture map](../ARCHITECTURE.md). The pool their calls draw on is in [spend](spend.md);
asks in
[tools](tools.md#asks-go-up); the team wiki and the Director's notes in [wiki](wiki.md); how
agents are told to work, in the manual's `director/roles-and-hiring`.

Code: `agents.rs`, `chat/calls/hiring.rs`, `agent_types.rs`, `sessions.rs` (roles, pausing),
`chat/engine/wake.rs`, `timers.rs`, `jobs.rs`, `schedules.rs`, `tickets.rs`,
`chat/api/tickets.rs`, `chat/api/team.rs`.

## Roles

- **The Director** (`role` `foreman`). Every chat the user starts without a folder is a chat with
  their one Director, as many as they like. What makes each the same Director is what they share:
  its prompt and notes, its tool settings and the team wiki. The Director has no folder: each
  hire names its machine and folders. Its id is `foreman` in the API, the database and the code;
  text people and models read calls it the Director (`Role::label`).
- **A project's manager.** A chat the user starts with folders is that project's manager instead
  (`sessions::top_role`, at creation and at every folder change), at the top of its own tree.
  - It is told the manager type's text and its own lines (`STARTED_MANAGER_PROMPT`), and the
    notes a hire is told, without the notes tools.
  - It has the Director's tool settings. Its asks go to the user, and it reports to no one.
  - The app tags it with its project, its first folder's name.
- **Hired managers and workers.** Each names the agent that hired it (`parent_id`, in the same
  account), so agents form a tree under their chat. The tree runs in one team: moving the chat
  moves the tree, and a hired agent can't move alone.
- **Depth.** Managers go at most five levels below the Director, workers six.
- **Plain chats,** with no role and never checked against the pool, are only a test's now. Every
  chat nobody hired is a Director's or a manager's.
- **Agents are rows, runs are processes.** An agent is a row of its own (role, hirer, tool
  settings). A model runs only while an agent has work, and its turn then ends. Nothing burns
  tokens idling.
- **Money.** No agent has a budget. Every paid call of every agent draws on its team's pool, checked
  and held before the call ([spend](spend.md#the-pool)). An agent's spend, its tree's included,
  is shown to its hirer and on the Agents page.

## Hiring

`agents_delegate` (the `agents` toolset, offered only to the Director or a manager) hires a worker
or a manager, or briefs one the hirer hired. It returns at once.

- **What a hire gets:** the hirer's tool settings and, unless the call names others, its machine,
  folders and model (and on the same model its thinking level and reply limit). A `budget_usd`,
  which a chat whose tools were frozen before the pool still offers, is taken and ignored.
- **A title** is needed to hire, at most 60 characters. A chat whose frozen tools predate that is
  told the brief's first line is the default, and gets it, cut at a word boundary before 48
  characters (`tools::title_needed`).
- **A model or tier.** A hire may name a `model`, or a caliber with `tier`, whose model is the
  account's for it ([providers](providers.md#the-accounts-model-settings)) and is then checked like
  any model a hire names. An unset tier is the hirer's own model.
- **A new folder.** A `new_folder` is made on the hire's machine (`Op::MakeFolder`, the folder
  menu's New folder) after every other check, and is its folder in place of the hirer's.
- **One transaction.** The hire, its brief (its first message) and the call's result are one
  transaction, and its turn starts after. A hire or brief from an agent paused meanwhile makes
  none, since they check for the pause in their own transaction.
- **Each agent's prompt** says its role, and its chat's part who hired it.
- **Re-briefing with a model.** A brief to an agent with a `model` or `tier` first moves it to that
  model (`Chat::switch_model` calls `Chat::update`, so the checks are the Config tab's: the model
  exists, the team may use its provider, a harness worker stays on its harness). The hire's chat
  gets a notice naming the model and who switched it.
- **Re-briefing with folders.** A brief with `folders` moves the agent to them on its machine,
  checked as a hire's are (`check_folders`) before anything changes, never none, and stored in the
  brief's transaction (`sessions::update`). A folder change is a checkpoint, so its next message
  gets a fresh system prompt naming them. Its chat gets a notice naming them and who moved it.

## What a hirer sees

**`agents_overview`** shows:

- what the hirer's tree has spent since it began (`budget::of`), what its own calls cost
  (`budget::itself`), and what its team's pool has left;
- the account's machines, and those shared with its team for models only, named `gufo (Ana)`,
  which `agents_delegate`'s `on` takes;
- the models it may hire with: its own, the tiers' and the account's pinned ones, each once, with
  list prices per million tokens and windows (the pool's check counts the dearer prices of long
  prompts and cache writes);
- the tiers;
- its agents, as the board, where a hire whose hires spent also has its own calls' cost apart
  (`spent_itself`): in run 6 of the swarm eval a Director summed the board's tree figures into
  a cost report and counted the workers twice.

**The board** (`agents::board`) is every agent below the caller and, for a chat with the
Director, every agent of the account and each manager the user started, in tree order. Each row
has:

- its folders, and what it is doing (an ask names who holds it);
- its spend, the agents' below it included, and when it was last active;
- its last report's first paragraph (600 characters at most);
- how full its context is (its newest call's tokens since its last compaction), and the share of
  its last 20 calls' prompt read from the cache;
- its task list's progress ([tools](tools.md#toolsets)).

At most 200 rows; agents idle for 7 days with nothing newer below them are only counted.

**`GET /api/agents`** serves the same board for the account, with the asks the user holds and
each model's window, for the web app's Agents page, which reads it again on each list the session
stream sends.

## The team view

`GET /api/sessions/:id/team?window=run|all&after=<cursor>` (`chat/api/team.rs`) serves a whole tree
to the team view. Any agent's id gives its root's tree; another account's is a 404.

- **Agents:** the tree's board (`agents::Scope::Tree`: no idle cut-off), with a `live` mark on
  each agent whose turn runs (since its newest entry, and whether it waits for a slot).
- **Events,** oldest first, the newest 2,000 at most with the rest counted:
  - messages: yours, a brief down, a report or an ask up, told by direction and `agents::ASK`;
  - model calls, measured by `call_ms`, else the time since the entry before;
  - tool results, with the start of their arguments and paid work;
  - the sentinel's reviews, Jev's part of the cost apart;
  - compactions and notices.
- **The window** starts at the user's newest message anywhere in the tree (`run`) or at the root's
  making (`all`). Its totals split models, Jev's screens, the reviewer and paid tool work.
- **The cursor** (`entries.reviews.spend`, the newest ids read) makes `after` exact, since ids only
  grow.

`GET /api/sessions/:id/team/events?window=…` follows it as `team` events, as the session list
stream does. It reads when a turn starts or ends, every second while a turn runs in the tree and
every 5 s otherwise, and sends only when something changed.

- The first event is a full `Team`. A later one has only the events after the one before's
  cursor, with the agents and totals whole; the totals are summed again only when the cursor
  moved.
- One whose `window_start` moved, because the user sent a message, is a full `Team` again.

## Agent types

`agent_types.rs`. A type is a markdown file with frontmatter, a superset of Claude Code's
`.claude/agents/*.md`: `name`, `description`, `role`, `model` (a tier, `provider/model` or
`inherit`; Claude Code's haiku, sonnet and opus read as the tiers) and `tools` (Director's names,
older ones or Claude Code's).

- **Where they come from,** the first of a name winning:
  1. the hirer's folders' `.agents/agents/*.md` and `.claude/agents/*.md` (sent whole by
     `Op::LoadContext`, at most 50 of 128 KB; parsed by the daemon);
  2. its team wiki's `agents/*` pages (the first 50 by path; source `wiki:<path>`);
  3. the built-in ones (`agent_types/*.md`: worker and manager). The manual's agent-types page
     holds reviewer, committer, pr-writer and ci-fixer to install as team pages.
- **Listed** in the hirer's system prompt; `agents_delegate`'s `type` names one. With none, a hire
  is a plain worker or manager. A file or page that isn't a type shows in the context's problems.
- **Adding one.** An agent adds a kind of subagent for its folder by writing a file, or for its
  team by writing a page (which asks the user).
- **At the hire** the types are read again, so the hire gets a file's or page's newest text, and
  the type is stored as it is then (`chat_sessions.agent_type`). The agent's prompt says the
  type's text in place of the plain role's, then Director's own lines: its job and the report.
- **Tools only narrow.** A type's tools take away from the hirer's: a toolset with none of them is
  hidden, and the rest of a shown one are denied, so the hire is offered none outside its type's.
  An MCP server on the hire's machine counts as a toolset.
- **Its model** comes after the call's `model` or `tier`; a tier left unset is the hirer's model.

## Briefs and reports

- **Briefs and reports** are user entries naming the agent that wrote them (`from_session_id`),
  and their text begins by naming it.
- **A report.** When a manager's or a worker's turn ends and none of its own agents still works,
  its final answer, or how it stopped (20,000 characters at most), is queued for the agent that
  hired it. A hire waiting for a decision on a tool call doesn't report: it does when the turn
  the answer starts ends.
- **Waking.** A message from an agent is always queued. A brief, an ask and a timer's message wake
  the chat: a running turn takes it at its next step, an idle chat starts a turn on it, and one
  waiting for a decision on a tool call waits.
- **Reports arrive together** (`plans/reports-together.md`). A report wakes its hirer only when no
  agent below the hirer is still at work (`Chat::pass_on`, `Chat::release`, `agents::below`): none
  has a turn starting or running, and none will go on by itself (a message queued for it, a timer
  set, a command in the background) unless it is paused or waits for a decision. Until then the
  report is held in the hirer's queue, where the board shows it, and the last hire in wakes the
  hirer, whose one turn reads them all. Anything else that starts or continues the hirer's turn,
  such as the user's message, takes the held reports with it. In the company eval's second run 23
  of the 48 turns reports started in the Director's chat came while another hire worked, and 16
  of those did nothing.
- **What wakes the hirer at once:** a report that isn't a final answer in full (cut off at the
  token limit, or how a turn stopped: `agents::plain_report`), a stop for money, an ask,
  and a hire that called `hirer_ask` since its last report (`chat_sessions.asks_hirer`,
  migration 83), whose report begins with the question (`agents::take_report`). `hirer_ask` is
  offered to hired agents only (the `hirer` toolset).
- **No held report is stranded.** A turn's end passes its report on before the turn is taken out
  and checks again after, for two hires that end at once and each see the other's turn. Stop and
  Archive on a hire, which report nothing that wakes, release what its hirer holds from the
  others. The work isn't finished while a report is held (`idle_tree`).
- **Races.** A wake that finds a turn starting or ending marks it, under the turns lock, to wake
  the chat again when it ends. A wake that finds nothing left queued makes no model call.
- **The user's rules and decisions for every agent** (`plans/tree-rules.md`,
  `plans/shared-pages.md`). The Director's `rules_set` stores them on the chat the user started
  (`chat_sessions.rules`, at most 8,000 characters since migration 80, only where `parent_id` is
  null); a later decision replaces the one it changes. Every agent's settings read its root's
  (`sessions::Settings::rules`), and its system prompt's chat part tells them word for word
  (`context::rules_block`), so they reach every level as the user wrote them. Briefs used to carry
  them, and in runs 4 to 7 of the swarm eval each brief retold them for its hire, whatever the
  manual and the brief's description said. They are in the context snapshot, so a change is a
  checkpoint (`chat_store::checkpoint`): each agent's next message gets a fresh system prompt.
- **Pages a brief links** (`plans/shared-pages.md`). A brief's `[[path]]` links, its first 8 in
  the order it links them and the index left out, become the pages its hire follows
  (`sessions::follow`, `chat_sessions.pages`); a brief without links keeps them. After them come
  its hirer's: the pages the hirer follows and the `projects/` pages the hirer wrote, as they are
  at the brief, so a manager's hires are told its project's page unasked. They are told in
  the hire's prompt ([wiki](wiki.md#pages-a-brief-links)), so the Director links a spec or another
  team's page rather than retelling it.
- **Project pages and short reports.** A manager keeps its project's page (`projects/<name>`): its
  interface, each part with an example from a real run, and what it needs from other projects.
  Its hire lines tell it to settle the interface there and update the page before it reports
  whenever it changed; the Director links the page in the briefs of the teams that use the
  project, and decides only what no page, spec or decision of the user's settles. A report is
  short and names the wiki pages it changed, which hold the details (`context::report`).

## Pausing

A paused agent (`Session::paused`) starts no turn on an agent's message until the user's next
message, decision or run anyway in its chat, or a brief from the agent that hired it. One paused
for money also goes on by itself once its pool has room.

| Why (`paused`) | When |
| --- | --- |
| `stopped` | Stop on an agent stops it and every agent below it, and pauses them all. The stopped agent's report is queued for its parent but wakes no one. |
| `budget` | Its next paid call didn't fit its team's pool or the hour's most, or had no known price ([spend](spend.md#waiting-for-money)). |
| `unattended` | From before the pool: its tree ran the turns its account allowed without the user. Nothing pauses so now. |

**No count of turns.** A tree runs any number of turns without the user. A turn that repeats
itself stops ([turns](turns.md#retries-and-limits)), and the pool's guards bound what paid calls
spend.

Archiving stops a tree too, without pausing it ([chat](chat.md#star-rename-archive-and-delete)).

## Waking later

- **Timers.** `wake_after` sets a chat's one timer (`chat_timers`), fired by `Chat::run_timers`
  (`chat/engine/wake.rs`); `minutes` 0 cancels it. A hire's result says its report waits for the
  timer, since a hire that set one as a check-in and finished early held its report until it
  fired. That wasn't enough (run 13): a hire whose turn ends with its own timer alone holding its
  report (`Chat::held_by_timer`) is told so once a turn, as a message from itself
  (`timers::holds_report`), and goes on to cancel it or end its turn. A report to a chat whose timer is still set ends by saying so (`timers::still_set`),
  since the Director set a check-in with each hire and woke to stale ones
  (`plans/swarm-eval.md`, run 1).
- **Waiting on a page.** `wake_after`'s `page` (`chat_timers.page`, migration 82) makes the timer
  wait on a page of the team's wiki, `minutes` being its deadline. `wiki::write` makes due the
  team's timers waiting on the page, but the writer's own (`timers::page_written`), with what
  changed: the page, its revision and who wrote it. An agent's wiki write and a person's `PUT` or
  `DELETE` nudge `run_timers` (`Chat::timer_nudge`); any other write fires within its minute. A
  team waits on another's page so, rather than on the Director to relay it.
- **Background commands.** `shell_start` runs a command in the background on the chat's machine
  (`shell_jobs`).
- **The wake.** When the timer is due or the command ends, its message is queued from the chat
  itself (`from_session_id` its own id) and wakes it as a report does. So it is never the user's
  word, and the sentinel never hears it as the user.
- **No end lost.** A machine reports its jobs in a snapshot (`FromMachine::Jobs`) after `Hello`
  and on every change, and keeps each end until told to forget it (`Op::Forget`), so no end is
  lost to a dropped link or a restart. `jobs::reconcile` takes each once, and a new link's first
  report loses the jobs the machine had said started that it no longer names.
- **Its hirer waits.** A hire that waits on a timer or a job doesn't report, and its hirer counts
  it as working, until the turn its wake starts ends with nothing to wait for. A hire paused for
  money reports at once, waiting or not, as do its agents' reports: its hirer may brief it, and
  it goes on by itself once its pool has room.
- **Ending them.** Stop, archive and delete cancel the tree's timers and stop its jobs. This
  computer's jobs end with the server, and startup reports them lost. A session lists its timer
  and running jobs (`Session::timer`, `Session::jobs`); `DELETE /api/sessions/:id/timer` and
  `POST /api/sessions/:id/jobs/:job/stop` cancel one.

## Scheduled runs

`schedules.rs`, `chat/api/schedules.rs`. A schedule is an account's saved new-chat request
(`spec`, read leniently so a change to `NewSession` never breaks one), a team, days of the week and
a minute of the day in UTC. A run's calls draw on its team's pool. An account has at most 20.

- **Time.** The web app shows the time in the user's zone, so a run moves an hour on their clock
  with daylight saving.
- **Starting a run.** `Chat::run_schedules` sleeps until the next is due (at most a minute) and
  starts it through `create`'s own checks: a chat with the Director whose first message is the
  saved one after a line naming the schedule and the time, with `chat_sessions.schedule_id` set.
- **At most once.** One transaction moves `next_run_at` past now before the run starts, so a crash
  loses a run rather than starting it twice. Runs missed while the server was down start once,
  late. A shutdown leaves a due run due.
- **One at a time.** While a schedule's newest run's tree still works or waits (the opposite of
  finished work), the next is skipped, and Run now (`POST /api/schedules/:id/run`) is refused.
- **Failures.** A run that can't start is recorded on the schedule (`last_outcome`,
  `last_reason`) and told once by the notifications' sweep; three in a row switch the schedule off.
- **On the board** from the start, so its pauses reach Needs you and the push.
- **Who.** A limited login may list, switch off, delete and Run now, never save. Deleting a
  schedule keeps its runs; deleting its team deletes it.

## Tickets

`tickets.rs` (the store), `chat/api/tickets.rs` (the queue and the routes), migration 87. A ticket
is an account's work for later, run when the machines it needs are free.

- **What it is:** a title (at most 80 characters); its request, as a schedule saves one
  (`schedules::Spec`), whose text is the brief (at most 19,500); a priority (now, soon or whenever,
  soon unless said); the team whose keys and pool pay; and a GPU it needs, of at least `gpu_gb` GB.
- **What it needs** (`Ticket::needs`): its folders' machine and its model's machine, each free
  ([machines](machines.md#what-it-has-and-when-its-free)). One that needs neither runs on the
  server.
- **Who adds them.** The user, on the Agents page or with Save as ticket on a message
  (`POST /api/tickets`, a full login only). An agent that hires, with `tickets_add` (the `tickets`
  toolset, hirers only): a title, the brief, a priority, a machine by name, folders there,
  `gpu_gb`, and a model or a tier as `agents_delegate` takes them (not a harness: a ticket's chat
  is the Director's). Its ticket names it (`added_by`). An account has at most 200 waiting.
- **The queue** (`Chat::run_tickets`) looks once a minute, and at once when a ticket is added,
  dropped or ends (any turn's end or a Stop), or a machine links, unlinks or says whether it is free
  (`Machines::free_changed`). First it ends each running ticket whose chat no longer works or
  waits: done, with the reply that ended the work (`tickets::answer`), or failed. Then it starts
  the waiting ones it can, soonest then oldest (`tickets::takeable`):
  - every machine it needs is free and runs no other ticket: one ticket a machine at a time;
  - with `gpu_gb`, its machine's largest GPU has that much memory; naming no machine, it takes the
    first free one of its account's that has, which its request then names;
  - one that needs no machine runs one at a time on the server.
- **Running one** is a new chat from its account, as a schedule's run is: with the Director, or a
  project's manager when its request names folders. Its first message is a line naming it
  ("Ticket #12: …, added by agent #40, not by the user. Nobody watched it start: end with a short
  report…") and then the brief. One that can't start fails, saying why.
- **Its state** is `waiting`, `running`, `done`, `failed` or `dropped`. Needs you is read from a
  running ticket's chat: an ask waits in it, or it is paused. Its chat names it
  (`Session::ticket_id`), and, like a schedule's run, is listed on the board and pushed when
  paused even if it hired no one.
- **While it runs,** its tree's calls to a machine's model server (maps and compactions too) take
  one lane of it, and its steps wait while a machine it uses isn't free
  ([turns](turns.md#tickets-give-way)).
- **The routes.** `GET /api/tickets` lists waiting and running ones first, soonest then oldest,
  then the rest, newest first, at most 100. `DELETE /api/tickets/:id` drops a waiting one; a
  running one ends when its chat is stopped.

Plans: `plans/foreman.md`, `plans/director-chats.md`, `plans/director-rename.md`,
`plans/unified-director.md`, `plans/superagent.md`, `plans/the-company.md`,
`plans/hire-new-folder.md`, `plans/team-view.md`, `plans/wake-timers.md`,
`plans/scheduled-agents.md`, `plans/shared-pages.md`, `plans/work-queue.md`.
