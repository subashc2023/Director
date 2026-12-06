# Runs when a machine is free: work that waits for spare local compute

Status: deferred (proposed 2026-12-06, not approved). Drafted on branch `pull-work` from
`origin/main` at `b938f5f`. Nothing is built. Progress is at the end.

Director's work is pushed today: you send a message, a report wakes a chat, a timer fires, or a
schedule starts a chat at a clock time with a dollar budget. A model on your own machines costs
nothing per token, so the allowance doesn't bound it. What is scarce there is the machine's time.
A laptop sleeps, runs on battery and is in your hands all day; a box at home stays on and is free
most of the day. This plan lets that spare time pull work from a standing list when the machine is
free, instead of every job being pushed at a fixed minute.

The honest summary of what follows: most of the value is a small extension of what exists.
Bulk work can already run on a machine's model. What's missing is a schedule that starts when a
machine is free within a window rather than at a minute, a per-machine limit on calls in flight
that puts your own chats first, and a run that waits for its machine instead of failing. No new
subsystem.

## Goal

- **You save work for when a machine is free.** "Every night, when home-box is free between 22:00
  and 07:00, lint the team wiki and fix what's broken." It is a schedule whose trigger is a
  machine being free within a window, instead of a minute.
- **It runs on that machine's free model,** bounded by the window and the machine's lanes, not by
  dollars. Its dollar budget is only for what costs money: a paid hire for a hard case, and the
  sentinel's reviews.
- **It gives way.** Your own chats get the machine's lanes first. A run waits while its machine
  is away instead of failing, and stops at its window's end.
- **You find the results in the morning:** on the Agents page under the schedule, and in the wiki
  pages and files the run wrote. Nothing buzzes at night unless a run needs you.
- **Several machines, with different availability.** First an always-on machine, which needs no
  conditions beyond being online; later a laptop's own conditions (on power, you away from it).

## What's there now

Read in the code on `origin/main` at `b938f5f`, and in your engine's README and server (outside
this repo, read but not changed).

### Schedules and timers

- **A schedule** is a saved new-chat request, a team, a set of days, a minute of the UTC day and a
  budget per run (`schedules.rs:1-11`; the table at `schema.sql:739-757`). At most 20 an account
  (`schedules.rs:23`). Its saved request can name a machine's model: `provider`, `model` and
  `model_machine_id` (`schedules.rs:64-78`).
- **The loop** (`Chat::run_schedules`, `chat/api/schedules.rs:79-95`) wakes at least once a minute
  (`TIMER_CHECK`, `chat.rs:165`). `take_due` moves `next_run_at` past now in one transaction
  before a run starts (`schedules.rs:575-598`), so a crash loses a run, never doubles it.
- **One run at a time per schedule.** While the newest run's tree still works or waits, the next is
  skipped (`chat/api/schedules.rs:174-183`). Three failed starts in a row switch a schedule off
  (`schedules.rs:30`); a skip isn't a failure.
- **A run is a new chat whose first message is your word** (`schedules.rs:8-11`). It renews the
  allowance with the schedule's budget, and the sentinel reads it as your instruction.
- **A run on a sleeping machine's model starts anyway, then fails in seconds.** `create_as`
  never asks whether the model's machine is online (`chat/api/settings.rs:226-236`):
  `Inference::ready` passes for an offline machine by design (`inference.rs:282-291`). The first
  model call then fails as unavailable (`inference.rs:889-900`) and is tried 4 times over about 14
  seconds (`chat.rs:94`). The schedule records the run as started
  (`chat/api/schedules.rs:127-131`). So today a 02:00 schedule on the laptop's model wastes the
  night when the laptop is asleep.
- **The folders' machine is checked:** a locked one refuses the chat (`chat/api/settings.rs:36-43`,
  `:245-246`). A lock's unlock lasts 12 hours by default, 72 at most (`director-machine`
  `lock.rs:22-24`), so unattended work in folders on a locked machine needs an unlock first.
- **Timers** wake a chat 1 minute to 24 hours ahead (`timers.rs:17-18`), as a message from the chat
  itself, which renews nothing and counts as unattended (`timers.rs:1-8`). "Do this tonight in
  this chat" already works with `wake_after`, at a clock time and without any notion of free.

### What bounds a turn, and what doesn't bound a free model

- **Per turn:** 200 model calls and 2 hours, checked before each model call (`chat.rs:84-88`). A
  tool call already running, such as a long `llm_map`, finishes past them.
- **Unattended turns:** 100 by default (10 to 10,000) started by agents' messages, timers and jobs
  since your last word in a tree (`director.rs:31-33`, `sessions.rs:1148-1163`).
- **Turn slots:** 16 on the server (`DIRECTOR_MAX_TURNS`), 4 per team (`DIRECTOR_TEAM_TURNS`), 3
  of those for agents' turns (`DIRECTOR_AGENT_TURNS`) (`chat.rs:124-138`, `main.rs:765-778`). A
  turn takes an agent slot only when an agent's message started it (`turn.rs:607-608`). A
  scheduled run's first turn is your word, so it takes a team slot directly: a run with three
  working hires can fill all four of a team's slots and make your own chat wait.
- **The allowance:** $5 by default (`director.rs:28`), checked before each call against the most it
  can cost (`budget.rs:67-81`). A free provider's most is zero (`inference.rs:693-701`;
  `machine` is `Pricing::Free`, `providers.rs:259-266`). So nothing in dollars ever stops a free
  model's calls.
- **Not free:** the sentinel's reviews of commands run on paid OpenRouter models with the team's key
  (`sentinel.rs:13-17`, `:53`, `:65`), and count against the run's budget. A "free" run that runs
  tests still spends cents.
- **Calls to a machine's model** are bounded only by 64 requests waiting per machine
  (`relay.rs:24-27`). The machine forwards them with no limit of its own and no time limit
  (`director-machine` `models.rs:69-74`). Each call's own limit is 120 seconds per 8,192 tokens of
  reply, from connecting to the last byte (`chat_completions.rs:143-152`), so time spent queued in
  the model server counts against it, as `docs/machines.md:196-199` warns for shared models.

### Bulk work and models

- **`llm_map` already runs on a machine's model.** Its `model` is a `ModelChoice` whose `on` names a
  machine (`tools.rs:437-442`), or a tier (`fanout.rs:50-58`), and the fast tier can itself be a
  machine's model (`tiers.rs:1-5`); `map_model` resolves either (`chat/calls/fanout.rs:210-250`).
  It keeps 8 calls in flight (`fanout.rs:25`), takes up to 1,000 items from a file, and caps a map
  at 2,000,000 output tokens (`fanout.rs:13-23`).
- **Hires** can run on a machine's model the same way (`agents_delegate`'s `model` with `on`, or a
  tier), so "a manager on a paid model, workers on the free one" exists today.
- **`models_pick` is gone:** `plans/simpler-harness.md` removed it (`tools.rs:2136-2138`). Model
  choice is the three tiers, a named model, or a model `on` a machine.
- **`DIRECTOR_SUMMARY_MODEL`'s `ollama:<model>`** is the provider `ollama`, whose address is the
  server's own `DIRECTOR_OLLAMA_URL` (`summaries.rs:35`, `:51-82`; `providers.rs:250-257`). It
  can't reach a model behind a machine's link.
- **Memory already pulls.** One task picks the chat most recently gone quiet (30 minutes,
  `memory.rs:21`), runs it on the account's fast tier (`chat/engine/memory.rs:1-5`), and backs off
  60 seconds doubling to an hour when the provider is limited or unavailable
  (`chat/engine/memory.rs:58-66`, `:244-254`). With the fast tier set to a machine's model, memory
  runs on free compute today, but whenever a chat goes quiet, including mid-afternoon.
- **The ledger** already records prompt and completion tokens per call, by machine
  (`ledger.rs:1-7`, `:49-55`), so time and tokens used per run can be shown without new counting.

### What a machine tells the server

- **Its link** (`director-machine` `protocol.rs:67-124`) sends `Hello` (models offered, shares,
  lock, build), `Changed` (shares and lock), `Mcp`, `Jobs`, `Harnesses`, answers, and model
  responses. The models offered are one fact: the context window `models --window` stated
  (`protocol.rs:155-160`).
- **Online means linked.** The server pings every 30 seconds and drops a link silent for 75
  (`machines.rs:63-66`), so a laptop that sleeps reads as offline within about a minute and a half.
- **Nothing about power, your use of the computer, the model server's health or its lanes.** The
  server shows online, models offered, shares, lock, MCP, harnesses and the build
  (`machines.rs:133-168`).
- **The server skips a message it can't read** and keeps the link (`machines/link.rs:156-190`), and
  `Offered` refuses no unknown field, so a newer machine can add facts without breaking an older
  server.
- **Presence** is whether you have a Director tab open and in use (`notifications/presence.rs:1-3`),
  not whether you're at the laptop.
- **Folders and model can be on two machines.** A chat's `model_machine_id` is separate from its
  `machine_id` (`plans/machines-as-supply.md`, option 3; `chat/api/settings.rs:226-246`).

### Your model server (outside this repo)

- **Director reaches the laptop's model as a guest.** Its launchd agent runs the server with
  `--guest-port 8081 --guest-parallel 2` and the default `--parallel 4` (`cli.py:133`, `:147`).
  So Director gets at most 2 lanes there, of the 4 it serves (the README's 6- and 8-lane figures
  are a benchmark, not how it runs).
- **Guests already give way at the door:** a waiting host request (your Pi) starts before any
  guest's (`server.py:504-512`), and guests' kept sessions are dropped first when memory is short.
  A guest already decoding keeps going, and shares the pass: one lane alone writes about 138
  tokens a second, two together 181 in all (the README's lanes table).
- **Any request loads the model,** a guest's too (about 5 seconds, 39 GB; `server.py:924`,
  `:1062-1066`), and keeps it from unloading after 20 idle minutes. `POST /unload` is refused on
  the guest port (`server.py:905-906`).
- **`/health`** reports in-flight and waiting requests, guests apart (`server.py:388-396`). That
  shape is this engine's own; llama.cpp's server and others report differently (not checked here).
- **The home machine** is a Ryzen AI Max+ 395 desktop (128 GB, Fedora, always plugged in, no
  CUDA). Your MLX engine runs only on Apple silicon, so it would serve the same model through
  llama.cpp's server (Vulkan or ROCm). Its memory bandwidth is about half the laptop's, so expect
  about half the speed; nothing on it is measured yet.

## Options and picks

### 1. What a pulled item is

- **A schedule with a "when free" trigger (my pick).** Its trigger is a machine and a window (from
  22:00 for 9 hours, on chosen days) instead of a minute. It is due from the window's start and
  starts at the first moment in the window its machine is free. A one-off item is the same with
  **Once**, which switches it off after its run starts. Everything schedules built carries over:
  the saved request, the editor, `create`'s checks, overlap, catch-up, failure notices, limited
  logins.
- **A backlog of its own.** A table of items, a pull worker, a page. It would rebuild most of the
  schedules code to add little: ordering, which a schedule's due time already gives.
- **Typed jobs without a chat:** a prompt and a list of items run straight by a server task, as
  memory runs. Lighter (no chat, no turn slot), but it loses the agent who reads the results,
  checks them and escalates. `llm_map` inside a run gives the same bulk call with that agent
  around it.

**Ordering.** Several items due on one machine start oldest due first, then by id. **Who adds
them:** you, as with schedules. Agents can't yet (question 8).

### 2. The budget for free compute

- **Time and lanes, with the turn limits as they are (my pick).**
  - **Time:** a run gets its window's end as its deadline (`run_until`). It can't start after it,
    and is stopped at it.
  - **Lanes:** each machine states how many calls its model server takes at once. Director never
    has more in flight there, and keeps one for your own chats (option 4).
  - **Turns:** 200 calls and 2 hours a turn, and 100 unattended turns, stay. A long job chains
    turns with `wake_after`, as the manual already says for waiting.
  - **Tokens are shown, not capped:** time used, tokens read and written for each run, from the
    ledger's columns. Reading runs about 15 times faster than writing on your engine (2,000
    against 130 tokens a second), so a token cap is a poor stand-in for the machine's time.
  - **Dollars stay for what costs money:** the run's budget covers paid hires and the sentinel's
    reviews.
- **A token cap per run or per day.** Easy to count, but it bounds the wrong thing (see above).
- **A shadow price** (local tokens priced at, say, $0.10 a million, through the allowance). Reuses
  all of the budget code, but the spend, the ledger and every team's totals would then show money
  nobody paid.
- **Turns alone.** 100 unattended turns of up to 2 hours each is days of machine time.

### 3. What makes a machine free

- **First, the server decides alone (my pick):** a machine is free for a run when it is online,
  its model server answers a model list (the `List` call it already forwards, 20 seconds at most),
  the run's folders' machine (if any) is online and not locked, no other pulled run holds it, and
  it is inside the run's window. An always-on machine needs nothing more, and the machine program
  needs only the lanes fact (option 4).
- **Later, the machine adds its own conditions,** set at that computer as its lock is:
  `director-machine background --on-power --idle 10m`. It checks them every 30 seconds and sends
  `Background { free, why }` when the answer changes; the server adds it to the test. The
  thresholds are about that computer and its owner, so they belong there, and the server needs no
  facts it would only compare with them.
- **Raw facts to the server** (power, battery level, idle seconds), with the rules on the server.
  More to show, but more to send every few seconds, and the rules would be the server's to set for
  a computer it can't see.
- **The model server's own state** (`/health`: loaded, lanes busy). Not needed: loading takes
  seconds, and Director's own calls are what it counts. Each server reports it differently, and
  the machine forwards only two calls on purpose (`models.rs:1-5`).

### 4. Lanes and who goes first

- **A gate per machine on the server (my pick),** where every call to a machine's model passes
  (`Inference::on_machine`, `inference.rs:261-281`): turns, `llm_map`, compaction and memory alike.
  - The machine states its lanes: `director-machine models <url> --window 32768 --lanes 2`, sent
    in `Offered` beside the window.
  - At most `lanes` completions are in flight. A free lane goes to the first interactive call
    waiting, else to a background one.
  - Background calls take at most `lanes - 1` when there are 2 or more, so one lane is always
    yours.
  - With no lanes stated, interactive calls are unlimited, as today, and background calls go one
    at a time.
  - The wait comes before the call's own time limit starts, so queuing never times a call out.
  - **Background** is a call from a pulled run's tree (the run and its hires), or from memory.
    Everything else is interactive.
- **Leave it to the model server.** Your engine already puts your Pi first, but Director's
  interactive and background calls are both guests to it, and llama.cpp's server has no guests.
- **A limit per chat.** It can't see the other chats on the same machine.

### 5. Giving way

- **Wait at the gate; let calls in flight finish (my pick).** A machine that stops being free (it
  goes offline; later, you come back to the laptop or unplug it) gets no new background call. The
  ones in flight end within one reply's length. A pulled run's call waits while its machine is
  offline or busy, until it's free again or the run's deadline passes, instead of failing after
  14 seconds. Your engine's guest rule already lets your Pi in ahead of any waiting Director call.
- **Abort background calls in flight** (`ToMachine::Abort`, `protocol.rs:54-61`). Gives way within
  a second but throws away a reply half written. Later, if finishing proves too slow on the
  laptop.
- **Nothing more than the model server's own rule.** The home machine's server may have none.

### 6. A run that doesn't finish in its window

- **Stop it at the deadline; the next run starts fresh (my pick).** The schedules' loop stops each
  pulled run whose deadline has passed, as Stop does, so its timers, jobs and hires stop too. The
  schedule records it (`last_cut`), and the next run's first line names that chat: "Your last run
  (chat 412) was stopped at its window's end." Each run is a new chat, as today, and what carries
  over is in notes, the wiki and files.
- **Resume the same chat in the next window,** with a message from itself, as a timer's. Saves
  re-reading, but a run then spans days and its context keeps growing.

### 7. Which machine

- **The trigger names one machine (my pick).** The editor offers your machines that offer models,
  and the run's model defaults to that machine's. A run that loses its machine waits for it until
  its deadline; it never moves.
- **An ordered list of machines** (home-box, then laptop). Useful once both run the same model.
  Later: model ids differ from one server to another, so you'd say which models count as the same,
  and a run that moves reads its conversation again on the new server.
- **Any free machine offering a model with the same id.** Ids don't match across servers
  (`qwen4-35b-a3b` against a GGUF file name), and the server would pick where your conversations
  go.

### 8. Folders on another machine than the model

- **Allowed, and both must be ready (my pick).** A chat's folders and model are already on
  separate machines. A pulled run is due only when its model's machine is free and its folders'
  machine is online and not locked. So folders on the laptop and the model on home-box need the
  laptop awake and unlocked at night. The editor says so, and the manual suggests keeping a clone
  of the repo on the always-on machine for pulled work.

### 9. Results, checks and escalation

- **The run's report and what it wrote (my pick).**
  - **Where:** the run's last reply is its report, shown under the schedule on the Agents page.
    The work itself goes to the wiki, notes or files, as the run's message says.
  - **No push when a pulled run finishes.** A finished scheduled run pushes today when you're away
    (`chat/engine/finished.rs:31-35`), which at 03:00 is a buzz for nothing. Asks, pauses and
    runs that couldn't start still push, as for schedules. A morning summary is later.
  - **Checks are the work's own,** and the manual tells a pulled run to choose work that has one:
    tests that pass, `llm_map`'s `json` replies that parse, the same items read twice and
    compared, a second reader on another model. What fails its check twice escalates.
  - **Escalation:** a hire on `tier: strong` or a named paid model, within the run's budget; or a
    "For you" list in the report. The run's budget is its escalation budget.
  - **The local model's writes to the wiki** go to draft pages or files unless a check passed.
- **Votes in `llm_map`** (`votes: 3`, with the items that disagree marked). The cheapest check for
  a weak model, but agents can already repeat items. Later.
- **A morning summary push.** Needs your morning, which the server doesn't know (it has no time
  zones). Later, as a minute of the day like a schedule's.

### 10. The first version

- **The always-on machine only (my pick).** Free means online, its model list answers, inside the
  window, with lanes and the gate. The laptop works with the same rules: its runs wait while it's
  asleep, and your engine lets your Pi in first. But the laptop's own conditions (on power, you
  away from it) come in Phase 2. They need code per OS in the machine program, which runs on
  macOS, Linux and Windows, and the home machine needs none of them.
- **Both at once.** Holds the first version back on idle detection, which has no portable way on
  Linux, for the machine that needs it less.

## Design

### The machine program (Phase 1)

- `director-machine models <url> --lanes N` (1 to 64), kept in `machine.json` beside `--window`;
  `status` prints it.
- `Offered` gains `lanes: Option<u32>` with a serde default. An older server ignores it; an older
  machine sends none, which the gate reads as "not stated".

### The gate (Phase 1)

- Per machine, in memory, beside the relay: completions in flight, and two queues, interactive and
  background.
- `on_machine` takes a lane before `machines.stream` (`inference.rs:270-274`) and gives it back when
  the response ends or is dropped. A `List` takes no lane.
- The caller says which queue: a turn passes background when its tree's root is a pulled run;
  memory always passes background; everything else interactive.
- **Waiting:** an interactive call waits for a lane or Stop, and shows as waiting, as a turn
  waiting for a slot does. A pulled run's call waits for its machine to be free and a lane, until
  its deadline, then fails "the window ended". Memory's call waits at most 10 minutes, then is
  unavailable, which its backoff already handles.
- **`llm_map`** keeps `min(8, lanes)` calls in flight on a machine's model, so a map never queues
  inside the model server where the wait would count against its calls' time.

### The trigger (Phase 1)

- **Schedules** gain, in the next migration (79 on `main` today), columns that only add:
  - `trigger` (`at` or `free`, `at` by default);
  - `free_machine_id` (the machine; set to null when it's removed, which switches the schedule off
    with the reason);
  - `window_minutes` (30 to 1,440, for `free` only);
  - `once`, `skips` (windows in a row it couldn't start), `last_cut` (the run its deadline
    stopped).
- **`chat_sessions.run_until`** holds a pulled run's deadline. The SQL-text test on that table
  changes with it.
- **Saving** checks that a `free` schedule's machine is the account's own and offers models.
  The run's own model defaults to that machine's; a paid model may lead the run instead, with its
  bulk work and hires on the machine.
- **Due:** `minute` is the window's start, and `next_run_at` the next one (`next_run` as today).
  In each pass of the loop, a `free` schedule whose window is open is started when its machine is
  free (option 3). The candidates are read first, the free test runs in memory and with one
  `List` call, then `next_run_at` moves on with a compare-and-set, so Run now and the loop can't
  both start it.
- **One pulled run per machine at a time,** the oldest due first.
- **A window that ends without a start:** recorded as skipped ("home-box wasn't free from 22:00 to
  07:00 UTC"), not as a failure. After 3 windows in a row it is told once by push, through the
  failure path, and stays on.
- **The loop also wakes** when a machine's link opens or closes, so a run starts within seconds of
  its machine coming back.
- **The run:**
  - its first line says what it is: "Run when free: Wiki lint, on home-box, Friday 5 December;
    free until 07:00 UTC." It names the last run when that one was cut off;
  - its chat gets `run_until`;
  - its turns take agent slots, so a pulled run and its hires can never take your last team slot.
- **The deadline:** each pass, the loop stops the tree of any pulled run past its `run_until` and
  records `last_cut`.
- **Run now** starts at once if the machine is online, with a deadline one window from now.
- **Once** switches the schedule off after its run starts.

### The machine's own conditions (Phase 2)

- `director-machine background [on|off] [--on-power] [--idle MINUTES]`, kept in `machine.json`.
  The machine checks every 30 seconds and sends `FromMachine::Background { free, why }` after
  `Hello` and whenever it changes. "Not free: on battery", "Not free: in use (idle 2 min)".
- **Reading them:** on macOS, `pmset -g batt` and `ioreg -c IOHIDSystem` (`HIDIdleTime`). On Linux,
  power from `/sys/class/power_supply`; idle unknown. On Windows, unknown until a crate is chosen,
  which is that step's own decision. A condition the machine can't read counts as not met, and
  `status` says so.
- **A machine that never sent it** has no conditions, which is right for an always-on box and for
  older programs.
- **Settings → Machines** shows "Free" or why not.

### Web

- **The schedule editor:** When is "At a time" or "When free". When free picks the machine, the
  window (from, for how many hours, shown in your time with the UTC conversion as today), and
  Once. The budget's label says it is for paid help and reviews. When the folders are on another
  machine, the editor says that one must be awake and unlocked too.
- **The Schedules section:** "When home-box is free, 22:00-07:00". The last run says whether it
  started, was skipped (not free), or was stopped at its window's end, with the time and tokens it
  used.
- **Settings → Machines:** the lanes beside "offers models" (and in Phase 2, free or why not).

### The manual

`limits.md`, beside Scheduled runs:

- **What a run when free is.** Your word, written ahead, with a deadline.
- **How to work on a local model.** Choose work with a check, and check it; escalate within the
  budget or list what's left for the user.
- **Long jobs:** chain turns with `wake_after`, and expect to be stopped at the deadline, so keep
  progress where the next run finds it.

## Steps

Each step is one or two commits of about 200 lines, with its tests.

1. **Lanes on the machine:** `models --lanes`, `Offered.lanes`, `status`; the server keeps it with
   the models offered and shows it in `Machine`. Tests: the config round trip and range; a `Hello`
   with `lanes` read by the server; one without it read as not stated; `Machine` shows it.
2. **The gate:** lanes per machine in `on_machine`, two queues, background at most `lanes - 1`,
   the wait before the call's time limit. Tests: never more than `lanes` at the fake model server;
   an interactive call waiting goes before a background one; no lanes stated means interactive
   unlimited and background one at a time; on tokio's paused clock, a call that waited 10 minutes
   still gets its full time limit; Stop ends a wait.
3. **Callers of the gate:** `llm_map` keeps `min(8, lanes)` in flight on a machine's model;
   memory's calls are background and wait at most 10 minutes. Tests: a map of 20 items with 2
   lanes has 2 calls at the fake server; memory backs off when no lane frees.
4. **The table and the store:** the migration, the checks on saving, the bindings. Tests: the
   migration; a `free` schedule needs a machine of the account's that offers models; removing the
   machine switches it off with the reason.
5. **The loop:** a `free` schedule starts when its machine is free inside its window; one pulled
   run per machine; the oldest due first; the window's end records a skip; 3 skips are told once;
   a link opening wakes the loop; Run now. Tests on schedules made due in the database, with a
   machine linked and unlinked through `machines/testing.rs`, as the timers' and schedules' tests
   do. May take two commits.
6. **The run:** `run_until` on its chat; its calls wait while its machine is offline, up to the
   deadline; the loop stops a tree past its deadline and records `last_cut`; the next run's first
   line names the cut run; its turns take agent slots; Once. Tests: a call made while the machine
   is unlinked waits and goes through when it links; a run past its deadline is stopped with its
   timer cancelled; your own chat gets a slot while a pulled run and three hires work.
7. **Notifications:** a pulled run's end pushes nothing; asks and pauses push as for schedules.
   Tests in the sweep's and finished work's own tests.
8. **Web:** the editor's When, the window and Once; the Schedules section's lines; lanes in
   Settings → Machines. Two commits, with tests for the window's conversion like the schedules'.
9. **Docs:** the manual's `limits.md`; `architecture/agents.md` (scheduled runs) and
   `architecture/machines.md` (the gate); `docs/machines.md` (`--lanes`); the README.
10. **A local trial** on its own port and data folder, with a stand-in machine and the fake
    streaming model server; no call to your Qwen server:
    - a `free` schedule whose machine is unlinked doesn't start, and starts within a minute of
      the machine linking;
    - its window ending records a skip;
    - `llm_map` over 20 items with `--lanes 2` keeps 2 calls at the fake server, and an
      interactive chat's call on the same machine goes first;
    - a run's deadline stops it, and the next run's first line names it.

**Phase 2, after use:**

11. **The machine's conditions:** `director-machine background`, the checks on macOS and Linux,
    `FromMachine::Background`, the server's test and Settings. Tests in the machine program with
    the OS readings faked; a `Background` message read by the server; an older server skipping it.
12. **Give way faster:** abort background calls in flight when a machine stops being free, if
    step 11's use shows finishing is too slow.
13. **`llm_map` votes.**
14. **A morning summary push** of the night's runs.
15. **Fallback machines,** in order, for models you mark as the same.
16. **Items agents add,** waiting for your OK before their first run.

## Risks

- **The laptop's model stays loaded** (39 GB) while a run uses it, and its fans run. The window
  bounds it, and Phase 2's conditions keep it to when you're away and plugged in.
- **Your Pi is slower while a background call decodes:** about 138 tokens a second alone, about
  90 each with one Director lane beside it (the lanes table), until that call ends. A minute or two
  at most per call; Phase 2 keeps background off while you use the laptop.
- **"Free" runs spend a little:** the sentinel's reviews of commands are paid. The run's budget
  bounds them.
- **A weaker model acting on your word unattended.** The sentinel still reviews what runs, asks
  still wait for you, and Autopilot stays off by default per schedule. The manual's rules on
  checks and drafts are the rest.
- **Calls can still time out** when your own Pi requests hold the model server's lanes: the
  engine admits a waiting guest only after every host request, and that wait counts against the
  call. Director's own calls never queue there past its lanes.
- **The 2-hour turn.** A run that works in one long turn stops at 2 hours even in a 9-hour window.
  The manual tells runs to chain turns; a longer turn for pulled runs is a later change if runs
  keep hitting it. A run whose machine was away for hours mid-turn hits the same limit at its next
  call.
- **A chat per run,** as schedules: 30 a month for a nightly item, archived or deleted by hand.
- **Rollback:** revert the commits. The migration only adds. An older build refuses the new
  schema, so going back after a deploy means `upgrade.sh`'s snapshot, as for every migration.
- **Deploy:** the schema moves by one, with your OK. Machines take the new program by updating
  themselves (`plans/machine-self-update.md`); until they do, they state no lanes.
- **No new dependencies** in Phase 1. Phase 2 may need one for Windows.

## Not in this plan

- **Typed jobs without a chat,** run by a server task (option 1's else).
- **A token or energy budget per machine.**
- **Pricing local tokens** (option 2's shadow price).
- **The model server's health** (`/health`, llama.cpp's `/slots`) as a capacity signal.
- **Cron expressions and windows that aren't daily.**
- **Unloading the model when a run ends.** The guest port refuses it, and your engine unloads
  itself after 20 idle minutes.

## Open questions (my pick first)

1. **The first version:** *Pick:* the always-on machine's rules only (online, model list
   answers, the window, lanes), with the laptop's power and idle conditions in Phase 2. *Else:*
   both in the first version.
2. **A pulled item:** *Pick:* a schedule with a "when free" trigger and a window, Once for
   one-off work. *Else:* a backlog of its own.
3. **Pulled runs per machine:** *Pick:* one at a time; its bulk work fills the lanes through
   `llm_map` and hires. *Else:* up to its lanes.
4. **Lanes for background work:** *Pick:* at most `lanes - 1`, keeping one for your chats.
   *Else:* all of them, with your calls first in line.
5. **A run cut off at its window's end:** *Pick:* stopped; the next run starts fresh and is told
   which chat was cut. *Else:* the next window resumes the same chat.
6. **When a pulled run finishes:** *Pick:* no push; its report waits on the Agents page. *Else:*
   a push as today, or the morning summary in the first version.
7. **The budget per run** (paid help and reviews): *Pick:* $0.50 by default. *Else:* your
   allowance, as schedules default to.
8. **Who adds items:** *Pick:* only you. *Else:* agents too, each item waiting for your OK.
9. **Facts only you have:**
   - how many requests the home machine's llama.cpp server will serve at once (its `--lanes`),
     once it is set up and measured;
   - whether you also use that machine's model yourself;
   - whether Director's lanes on the laptop stay 2 (the guest port);
   - the window you want, for example 22:00 to 07:00 your time.

## Progress

- 2026-12-06: drafted on branch `pull-work` from `origin/main` at `b938f5f`, from a read of
  schedules, timers, the turn limits and slots, the allowance, `llm_map`, tiers, the summarizer, the
  memory worker, the relay, the machine link and its protocol, the lock and the sentinel. The facts
  about your model server come from its README, its launchd agent's arguments and
  `server.py`/`cli.py`, read without sending it any request. While it was drafted you added a second
  machine, an always-on one at home, so the plan covers several machines: conditions per machine,
  which machine a run uses, folders on another machine, and a first version aimed at the always-on
  one.
