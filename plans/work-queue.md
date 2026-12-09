# Work queue: money poured into a pool, tickets pulled by free machines

Status: active (approved 2026-12-09 with the picks below). It supersedes
`runs-when-free` (branch `pull-work`, never merged), whose reading of the code it reuses; where
that plan picked a schedule with a "when free" trigger, this one picks a ticket queue, as the user
asked for on 2026-12-09.

## The problem

Director's work is pushed and rationed. You send a message, a report wakes a chat, a timer fires or
a schedule starts a chat at a minute. Every step is counted against a limit you never set on
purpose:

- **Money is rationed per agent.** An account's allowance ($5 unless set, `DEFAULT_ALLOWANCE_NANOS`,
  `director.rs`) starts afresh with each message of yours in a tree, and the Director splits it
  into budgets for its hires (`agents_delegate`'s `budget_usd`). A hire that reaches its budget
  stops. In the company eval's run 5 the platform manager stopped this way with $0.0016 left of
  $0.30, in the middle of its work, while the run had spent $1.31 of a $5 cap.
- **Work is rationed per turn.** A turn ends at 200 model calls or 2 hours (`chat.rs`), and a tree
  at 100 turns started by agents, timers and jobs since your last word.
- **Your machines sit idle.** The models on your machines cost nothing per token, and the
  machines are free most of the day: the laptop on its charger at night, the Fedora box always,
  TOWER whenever you aren't at it. Nothing in Director knows when a machine is free, what it has
  (a 4090) or what is waiting for it. A schedule on a sleeping machine's model starts anyway and
  fails within seconds (`runs-when-free`, "Schedules and timers").
- **Work can't wait for the right machine.** A job that needs the 4090 is run when you ask, on
  whatever is up, or not at all.

What you described instead: you pour money in, and Director spends it on work; packets of work
build up over the day; when a machine is plugged in, idle and fit for one, it takes it.

## Goal

- **A team's money is a pool you top up.** Paid calls draw from it. No agent has a budget of its
  own, and nothing stops for a per-agent limit. Work on your machines' models doesn't touch it.
- **Work is tickets.** You, the Director and agents add them; they wait in a queue with what they
  need (a machine, a GPU, a model, folders) and a priority.
- **A free machine pulls the next ticket it fits.** Free is set per machine: the Fedora box when
  its model server serves no one, the laptop when it's on its charger and you've been away from it
  a while, TOWER the same, for work that needs its 4090.
- **It gives way.** When you come back to a machine, its ticket starts nothing new until it's free
  again; your own chats go first on its model.
- **You read the results** on the ticket, and in the files and wiki pages its work wrote.
- **Later, work spans machines:** a build on TOWER, then a deploy to a server, as tickets that
  wait for each other, the deploy for your OK.

## Not the goal

- **No limits at all.** Two stay: an empty pool stops paid calls, and spending faster than you
  said pauses them and tells you (Design 1). They guard against a runaway loop; they don't ration
  work.
- **Waking a machine.** A machine that sleeps or is off is not free. Wake-on-LAN is later, if ever.
- **Moving a running ticket between machines.**
- **A shared GPU scheduler.** One ticket at a time per machine in the first version.

## What's there now

Read on `main` at `247236c`. `runs-when-free` has the longer reading (schedules, timers, slots,
`llm_map`, memory, the relay, your model server); what matters here:

- **Money:** the allowance renews with each message of yours in a tree (`director.rs`), is checked
  before each call against the most it can cost (`budget.rs`), and is split into hires' budgets
  (`chat/calls/hiring.rs`, the `budget_usd` checks). A hire past 80% is told once
  (`budget::NOTE_PERCENT`); at its budget it stops with a notice its hirer reads. A free provider's
  most is zero, so money never stops a machine's model. The sentinel's reviews are paid
  (OpenRouter), so a "free" run spends cents.
- **Turns:** 200 calls and 2 hours a turn; 100 unattended turns a tree, 10 to 10,000 by setting;
  slots: 16 on the server, 4 a team, 3 of them for agents' turns.
- **Lists of work:** each chat has a task list (`tasks_update`, at most 30, shown to its hirer and
  you). It belongs to one chat and ends with it; it isn't a queue anything pulls from.
- **Schedules** start a chat at a minute of the UTC day, with a budget per run (`schedules.rs`).
- **Machines:** linked are TOWER (#2, Windows, 2 shared folders, no model offered), BigMac (#4,
  macOS, offers its model as a guest with 2 lanes) and fedora (#5, Linux). A machine's `Hello`
  carries its models, shares, lock and build (`director-machine` `protocol.rs`), and nothing about
  its hardware, power, your use of it or its model server's load. Online means linked: a sleeping
  laptop reads as offline within about 90 seconds. The server ignores a message it can't read and
  keeps the link, so a newer machine can add facts without breaking an older server.
- **A chat's folders and model can be on two machines** (`model_machine_id` apart from
  `machine_id`).

## Design

### 1. The pool

- **A balance per team,** in nanodollars, with a ledger of what went in and out. You add to it in
  Settings → Team: "Add $20". Optionally a refill: "Top up to $20 every Monday" (question 1).
- **Every paid call draws from it:** turns, hires, compaction, memory, the sentinel's reviews,
  `llm_map`. The check before a call is the one there now, against the pool instead of the
  allowance.
- **No per-agent budgets.** `agents_delegate` loses `budget_usd`; a hire spends from its team's
  pool like everyone. The allowance and its renewal go. The columns stay, unused (they can't be
  dropped without touching old migrations).
- **What remains, as guards, not rations:**
  - **Empty:** paid calls wait, shown as "waiting for money", and you're told once. Calls on your
    machines' models go on.
  - **Burn rate:** a team sets the most it may spend in an hour ($5 unless set). Past it, paid
    calls pause and you're told, with what spent it; "Go on" lifts it for the hour.
  - **Per-agent stops:** none on the paid path (question 2). An agent's spend is shown on the
    Agents page and in `agents_overview`, so its hirer still sees what it costs.
- **Turn limits become checks for a loop, not for length.** 200 calls and 2 hours a turn, and 100
  unattended turns, go. In their place a turn pauses and asks when it repeats itself: the same tool
  call with the same arguments and the same result three times running. A ticket's work has its own
  end (Design 3).
- **Migrating:** each team's pool starts at its account's allowance today, so nothing stops on the
  day it ships.

### 2. Tickets

- **A ticket** is a team's packet of work: a title, the brief (as a hire's, standing alone), what
  it needs, a priority (now, soon, whenever), who added it and its state: waiting, running, needs
  you, done, failed or dropped.
- **What it needs:**
  - **Where it works:** a machine, or any machine with a share holding its folder (a repo can be
    cloned on several), or "a GPU of at least 16 GB" / "the 4090", matched against the facts
    machines report (Design 4).
  - **Its model:** a tier or a named model, as a hire's. On a machine's own model it's free; a paid
    one draws on the pool. The model's machine may differ from where it works, as today.
  - **After:** other tickets that must be done first (Design 6).
- **Who adds them:**
  - **You,** from the app (a Tickets page, and "Save as ticket" on a message) or the phone.
  - **The Director and agents,** with a tool, `tickets_add`, for follow-ups they would otherwise do
    now or forget: "the flaky test in importers", "re-run the benchmark on the 4090". The sentinel
    still reviews every command a ticket's work runs, and asks still wait for you (question 4).
  - **Schedules,** which can add a ticket at their minute instead of starting a chat.
- **Running one** is a new chat, as a scheduled run is: an agent on the machine that took it, its
  brief as the first message, with the tools a hire has (it can hire, within its machine's lanes).
  Its last reply is the ticket's result, and its state follows the chat: running, then done when it
  ends, needs you when it asks or pauses, failed when it stops without an answer.
- **Where you see them:** the Tickets page, newest waiting first, by machine; each with its chat,
  what it spent and the time and tokens it used. A finished ticket pushes nothing; one that needs
  you does.

### 3. Pulling: which machine takes which ticket

- **A loop** on the server, woken by a machine linking, a machine's free state changing, a ticket
  added or a ticket ending, and once a minute: for each free machine with no ticket running, take
  the highest-priority waiting ticket it fits, oldest first.
- **Fits:** the machine meets the ticket's needs, its folders' machine is online and unlocked, and
  its model's machine is free too when that's another one.
- **One ticket per machine at a time** in the first version; its work fills the machine through
  hires and `llm_map`.
- **A ticket's end:** its chat ends, or it hits its time (a ticket may set "at most 3 hours"; none
  by default), or you stop it.

### 4. When a machine is free, and what it has

- **The machine reports what it has,** once in `Hello`: OS, CPU, memory, and each GPU's name and
  memory (from `nvidia-smi` where there is one, and Apple silicon's unified memory on a Mac).
- **It decides whether it's free,** by conditions set at that computer, as its lock is:
  `director-machine free --on-power --idle 15m --gpu-below 10% --model-idle`. It checks every 30
  seconds and sends `Free { free, why }` when the answer changes: "not free: on battery", "not
  free: in use (idle 2 min)", "not free: GPU at 85%". A condition it can't read counts as not met.
  - **On power:** macOS `pmset -g batt`; Linux `/sys/class/power_supply`; Windows
    `GetSystemPowerStatus`. A desktop has no battery and is always on power.
  - **Idle:** macOS `ioreg` (`HIDIdleTime`); Windows `GetLastInputInfo`; Linux logind's `IdleHint`
    where a desktop session sets it, else unknown (the Fedora box needs no idle rule).
  - **GPU:** `nvidia-smi --query-gpu=utilization.gpu,memory.used`, on TOWER.
  - **Model idle:** the machine asks its own model server whether it is serving anyone: llama.cpp's
    `/slots`, your MLX engine's `/health` (host requests apart from guests). That's "the Fedora box
    isn't serving requests".
- **A machine that never sent it** has no conditions and is free while online, which suits an
  always-on box and older programs.
- **Settings → Machines** shows each machine's hardware and "Free" or why not.

### 5. Giving way

- **When a machine stops being free,** its ticket starts nothing new on it: new model calls and
  new commands wait until it's free again. What is already running finishes: a reply being
  written, a build or a GPU job. You can stop the ticket from the app.
- **Your chats go first on a machine's model:** a gate per machine on the server holds the calls
  in flight to its lanes, gives a free lane to your chats' calls before a ticket's, and keeps one
  lane for yours (`runs-when-free`, options 4 and 5, carried over whole).
- **A waiting call doesn't time out:** the wait comes before the call's own time limit.

### 6. Later: work across machines

Sketched, to be planned in detail after Phases 1 to 3 are used:

- **Tickets that wait for others:** "deploy" waits for "build on TOWER". The loop takes a ticket
  only when everything it waits for is done; one that failed holds the rest and says so.
- **A server as a machine:** a VPS runs `director-machine` like any other, shares its deploy
  folder, and is free whenever it's online.
- **What a build hands on:** files go between machines through git, or a release the build makes
  (as Director's own CI does); a later step may add a copy between two machines' shares.
- **Deploys ask you** unless you've said otherwise for that server (question 3).

## Options that lost

- **A schedule with a "when free" trigger** (`runs-when-free`'s pick). It covers "every night, lint
  the wiki" but not packets of work building up through the day, from you and from agents, each
  wanting a different machine. A schedule can still add a ticket.
- **Keeping per-agent budgets beside the pool.** They're what stopped run 5's manager mid-work, and
  the Director's split of money between hires is a guess made before the work is known.
- **A shadow price for local tokens** (a cheap rate charged to the pool). It would show money
  nobody paid, and bound machine time by dollars.
- **Raw facts to the server, rules on the server.** More to send every few seconds, and the rules
  are about a computer and its owner, so they belong at that computer.
- **Any free machine for any ticket.** Model ids differ from one server to another, and a 4090 job
  on the laptop fails slowly.

## Steps

Each step is one or two commits of about 200 lines, with tests.

**Phase 1: the pool**

1. The pool and its ledger: migration, adding to it, the check before each call against it.
2. No per-agent budgets: `budget_usd` and the allowance go; the manual, the prompts and the eval's
   briefs that name them change.
3. Empty and burn rate: waiting for money, the hourly limit and "Go on", the notices.
4. Loops instead of turn limits: the repeat check; the 200 calls, 2 hours and unattended turns go.
5. Web: the pool in Settings → Team, spend per agent on the Agents page.

**Phase 2: tickets on the Fedora box**

6. Tickets: migration, the store, `tickets_add`, the states following the chat.
7. The loop: free means online and fits; one per machine; priority, then age.
8. The gate: lanes per machine, your chats first (`runs-when-free` steps 1 to 3).
9. Web: the Tickets page, "Save as ticket".
10. Docs: the manual (tickets, the pool), `architecture/agents.md`, `architecture/machines.md`.

**Phase 3: the laptop and TOWER**

11. What a machine has: hardware in `Hello`, shown in Settings.
12. Conditions: `director-machine free`, the readers per OS, `Free { free, why }`; a needs-a-GPU
    ticket matched to TOWER.
13. Giving way: a machine no longer free starts nothing new for its ticket.

**Phase 4: across machines** is planned on its own once Phases 1 to 3 are in use.

## Risks

- **Spending without a per-agent cap.** A bad loop on a paid model spends until the burn rate
  pauses it: at most an hour's limit. The pool's size is the most it can ever lose.
- **A weak local model working unattended** on your machines. The sentinel reviews its commands,
  asks wait for you, the lock still holds, and a ticket's result is read before anything ships.
- **Your machine slows while you use it:** a GPU job or a build already running finishes after you
  come back. Stop is on the ticket.
- **Idle on Linux desktops** is unreliable; the Fedora box doesn't need it.
- **Schema:** new tables for the pool's ledger and tickets, columns on machines; the old budget
  columns stay unused. Rolling back is reverting the commits and restoring `upgrade.sh`'s snapshot.
- **Dependencies:** Windows' power and idle calls may need one (`windows-sys`); that step decides.

## Questions, as decided on 2026-12-09

1. **Filling the pool:** *Pick:* you add to it by hand, with an optional weekly top-up to a level.
   *Else:* only by hand, or only the top-up.
2. **Stops on paid models:** *Pick:* only the empty pool and the hourly burn rate. *Else:* also a
   cap per ticket you may set.
3. **Deploys:** *Pick:* a deploy to a server asks you each time, unless you've said a server may
   take them unasked (staging, say). *Else:* always ask.
4. **Tickets agents add:** *Pick:* they wait like yours, and run. *Else:* they wait for your OK
   first.
5. **TOWER's model:** GPU work only for now. Offering a model is set up at TOWER, as on BigMac,
   and needs nothing from this plan.
6. **The laptop's rule:** *Pick:* on power and 15 minutes idle. *Else:* your numbers.
7. **The burn rate's default:** *Pick:* $5 an hour. *Else:* your number.

## Progress

- 2026-12-09: proposed, from your description of tickets pulled by idle machines and money poured
  in, and from `runs-when-free`'s reading of the code; checked on `main` at `247236c` for the
  allowance, hires' budgets, turn limits and what a machine reports.
- 2026-12-09: approved with every pick; TOWER does GPU work only for now.
- 2026-12-09: Phase 1 built (steps 1 to 5): the pool and its ledger, no per-agent budgets or
  allowance, waiting for money and the most an hour with Go on, a loop check in place of the
  turn limits, and the pool in Settings → Usage with a weekly top-up. Not deployed.
- 2026-12-09: Phases 1 to 3 built on branch `tickets` (steps 1 to 9 and 11 to 13), not deployed:
  tickets and `tickets_add`, the queue taking them for free machines, one lane of a machine's
  model for a ticket's calls, the Tickets section and Save as ticket, a machine's hardware and
  free rules, and a ticket giving way. Step 10: the architecture pages, the README and the manual
  describe them.
- 2026-12-09: merged in #77 and deployed as director-0.1.0-5e9fcd97cb (schema 87), with a $5
  pool for each of teams 1 to 3.
- 2026-12-09, open after a review against the code:
  - not built: a ticket's time limit (Design 3); schedules that add tickets (Design 2); `gpu_gb`
    in the web form; a ticket's model from `tickets_add`; spend, time and tokens per ticket on
    the list; matching a folder by share; naming a GPU;
  - partly: a paused ticket's chat doesn't notify (the sweep wants a parent, a schedule or a
    hire); only a turn's calls take the ticket's lane, not `llm_map`, compaction or memory;
  - the gate is one lane for tickets, not Design 5's "your chats first, one lane kept for
    yours", so on a one-lane machine a ticket can hold it;
  - a ticket ending doesn't wake the tickets' task, though `chat/api/tickets.rs` says it does;
  - tickets that name no machine share one place across all accounts, so they run one at a
    time on the whole server.
