# Wake timers and background commands

Status: approved 2026-11-17 with every pick; built and checked end to end the same day
(`b1d928c..a783d8e`, see Progress at the end). Pushed and deployed the same day as
`director-0.1.0-13d2422409` (schema 44 → 46). It is item 2 of "What
else" in `plans/superagent.md`. Item 1, MCP on machines, shipped as `c6089ab`.

## Goal

An agent can wait without holding a turn open:

- **"Wake me in N minutes."** The agent sets a timer and ends its turn. When the timer fires, the
  chat starts a turn by itself, with the agent's own note as the message.
- **"Wake me when this command exits."** The agent starts a command in the background on a
  machine and ends its turn. When the command exits, its exit status and output arrive as a
  message, and that message wakes the chat.

So a CI agent waits for free instead of holding a 10-minute `shell_run`. A build that takes longer
than 10 minutes can run at all. And a dev server can keep running while the agent tests against
it.

## What's there now

- **Waking already exists, for agents' messages.**
  - A brief or a report is queued with the agent that wrote it (`chat_store::queue_from`,
    `from_session_id`).
  - `Chat::wake` then starts a turn on it, or marks a running turn to take it at its next step.
  - At startup, `Chat::wake_agents` wakes every chat with an agent's message waiting.
- **Unattended turns are bounded twice.**
  - **The unattended count:** every turn an agent's message starts counts on its tree's root
    (`sessions::count_unattended`). Past 100 since your last word in the tree, the chat pauses
    with a notice.
  - **The allowance:** a chat with the Director has a $5 allowance that counts from your newest
    message. A report doesn't renew it (`budget.rs`).
- **Only your own messages carry your authority.** A message with no `from_session_id` is yours.
  - The sentinel shows only those to its reviewer as yours (`sentinel::review_input`).
  - The allowance counts from the newest one.
  - So a wake message must never be stored without a `from`.
- **`shell_run` is bounded and leaves nothing behind** (`director-machine/src/shell.rs`).
  - Its timeout is 120 s by default and 600 s at most.
  - At most 4 run at once per machine.
  - It keeps 4,500 bytes from the start and from the end of each output stream.
  - When it ends, it kills the command's whole process tree, so `nohup … &` doesn't outlive it.
  - Stop kills it (`Op::Cancel`), and so does locking the machine.
- **The machine link already pushes snapshots.** `FromMachine::Mcp` sends a machine's whole MCP
  catalog after `Hello` and whenever it changes, and an older server skips messages it can't read.
- **Version skew is graceful.**
  - An older `director-machine` answers a `Run` naming a tool it lacks with "this machine doesn't
    have that tool; update director-machine".
  - It answers an op it can't parse with "this machine can't read that request (…); update
    director-machine there".
- **A tool offered that a chat's frozen list lacks makes a new system entry** at that chat's next
  message (`chat_store::refresh_context`), which costs one cache miss.
- **ARCHITECTURE.md decision 8 says "No automatic resume"**, because that would spend money with
  nobody watching. Agents' reports already resume chats, within the two bounds above. This plan
  adds two more triggers inside the same bounds, and amends the decision to say so.

## What others do

Claude Code, from this session's own tools:
- **`ScheduleWakeup`:** the model passes a delay (clamped to 60–3600 s) and a prompt, and ends its
  turn. It is re-invoked with that prompt when the delay is up.
- **Bash's `run_in_background`:** runs a command detached and re-invokes the model when it exits.
  A separate tool stops it.

Both match the shape proposed here. I haven't checked pi's or Codex's equivalents.

## Assumptions

- **Every chat can set a timer:** chats with the Director, hires and No memory chats. A timer
  needs no folder.
- **Background commands are part of the shell toolset,** so they need a folder and a machine, as
  `shell_run` does, and obey the same switches: the machine's `shell off`, its lock, and the tool
  policy.
- **A wake is not your word.**
  - It doesn't renew the allowance.
  - It counts as an unattended turn.
  - The sentinel never shows it to its reviewer as yours.
- **No scheduled (recurring) agents yet.** A nightly job needs its own budget per run and a place
  to manage schedules; that's its own plan (see Not in this plan).

## Options and picks

### 1. Scope

- **A. Timers only.** This is small and server-only. But a CI agent still polls, paying for a
  model call per check, and anything longer than 10 minutes still can't run.
- **B. Timers and background commands (my pick).** This also lifts the 10-minute ceiling and
  needs no polling. It is most of the work: the machine program, the protocol and the server.
- **C. B plus scheduled agents.** Recurring runs need their own budget rules (each run is
  unattended by design) and a schedule editor. That's better as its own plan once B is in use.

### 2. What a wake message is

- **A new entry kind.** That's new rendering, new exports and new compaction cases everywhere.
- **A message from the chat itself (my pick):** queued with `from_session_id` = the chat's own id.
  - `wake_agents` already finds it after a restart.
  - The sentinel and the allowance already treat it as not yours.
  - It renders as the agent-message card the web app already has.
  - Nothing else reads a self-sent `from` as a report: reports join on the hirer.

### 3. What Stop does to them

- **Stop leaves them running;** each is stopped on its own.
- **Stop cancels the tree's timers and stops its background commands (my pick)**, as it stops its
  turns. Archive and delete do the same, since they stop the tree first. So nothing runs where you
  can't see it, which is the rule archive already follows.

### 4. Your message and a pending timer

- **Your message cancels it.** But then "check the deploy in 30 minutes" is silently dropped if
  you write about something else meanwhile.
- **It stays (my pick).**
  - It fires as set.
  - A new `wake_after` replaces it.
  - Stop or its × cancels it.
  - The model has no cancel tool. A wake it no longer needs costs one call, in which it can say
    so.

### 5. Limits

My picks:
- **Timers:**
  - one per chat, from 1 minute to 24 hours;
  - a note of at most 2,000 characters.
- **Background commands:**
  - at most 4 running per machine, besides `shell_run`'s 4;
  - a timeout from 1 minute to 24 hours, 60 minutes by default;
  - the same output kept as `shell_run`'s: 4,500 bytes from the start and end of each stream.

### 6. `shell_start`'s policy

- **Allow, like any new tool.** But a chat that set `shell_run` to Ask would then run background
  commands without asking.
- **A copy of `shell_run`'s policy where one is set (my pick),** written by the migration. The
  sentinel reviews every `shell_start` exactly as it reviews `shell_run`.

### 7. How a job's end gets back to the server

- **The machine sends one message when a job ends.** But a link that's down then loses it, which
  needs retries and acknowledgements.
- **Snapshots, as `Mcp` does (my pick).**
  - **What the machine sends:** a `Jobs` message listing its running and ended jobs, right after
    `Hello` and whenever one starts or ends.
  - **What the server does:** it stores each end once, then tells the machine to forget it
    (`Op::Forget`). Until then, every snapshot repeats it, so a dropped link or a server restart
    loses nothing, and a repeat changes nothing.

## Interfaces

### Tools

**`wake_after`**, in a new toolset `wake` ("Wake"). It's offered to every chat, and needs no
folder.

```json
{ "minutes": 10, "note": "Check CI run 4821; fix it if red." }
```

- **Description, for the model:** "Be woken in this chat after `minutes` (1 to 1440), with `note`
  as a message from yourself. End your turn after setting it: you'll be woken even if nobody
  writes. One timer per chat; a new one replaces it. A wake counts against the turns agents may
  run unattended, and spends from the same allowance."
- **Result:** "Timer set: you'll be woken at 14:05 UTC (in 10 minutes)." When it replaces one,
  the result adds ", replacing the one for 13:50 UTC".

**`shell_start`**, in the `shell` toolset:

```json
{ "command": "cargo build --release", "cwd": ".", "timeout_minutes": 60 }
```

- **Description, for the model:** "Run a command in the background, for builds, test runs,
  servers, or anything longer than shell_run's 10 minutes. It returns at once with a job number.
  When the command exits, its status and output come to this chat as a message, and wake it.
  `timeout_minutes` is 1 to 1440, 60 by default. At most 4 run at once on a machine. Redirect
  output to a file if you need more than its start and end."
- **Result:** "Started job 12 on fedora. Its exit status and output will come as a message. Use
  shell_stop to stop it."

**`shell_stop`**, in the `shell` toolset:

```json
{ "job": 12 }
```

- **Result:** "Stopped job 12 (`pnpm dev`) after 14 min."
- **For an unknown or ended job:** "No running job 7 in this chat. Running: 12 (`pnpm dev`, on
  fedora, 14 min)." This answer doubles as the list of jobs, so no list tool is needed.

**What the wake messages say.** Each heading fits the card's `heading:\n\nbody` shape:
- **A timer:** "Timer set at 13:55 UTC:\n\n{note}". After a restart it says how late it is:
  "Timer set at 13:55 UTC, 2 min late:\n\n…".
- **A job that ended:** "Job 12 (`cargo build --release`) on fedora exited with 0 after 14
  min:\n\n{output}".
  - It says "was stopped" or "timed out" instead when it was.
  - "Job 12 … on fedora was lost: the machine restarted while it ran." means the outcome is
    unknown.

### Database

Migration 45 adds timers:

```sql
CREATE TABLE chat_timers (
    session_id INTEGER PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,
    due_at TEXT NOT NULL,          -- UTC, the format of created_at
    note TEXT NOT NULL CHECK (length(note) BETWEEN 1 AND 2000),
    set_at TEXT NOT NULL
);
CREATE INDEX chat_timers_by_due ON chat_timers (due_at);
```

Migration 46 adds jobs, and copies `shell_run`'s stored policy to `shell_start` in
`director_settings` and in each hire's `tool_policies`:

```sql
CREATE TABLE shell_jobs (
    id INTEGER PRIMARY KEY,        -- the job number the model sees
    session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
    machine_id INTEGER,            -- NULL: this computer
    command TEXT NOT NULL,
    created_at TEXT NOT NULL,
    started INTEGER NOT NULL DEFAULT 0 CHECK (started IN (0, 1)),  -- the machine said so
    ended_at TEXT                  -- NULL while running
);
CREATE INDEX shell_jobs_running ON shell_jobs (machine_id) WHERE ended_at IS NULL;
```

Removing a machine first ends its running jobs as lost, in the same transaction.

### Protocol (`director-machine/src/protocol.rs`)

- **Starting a job:** `Op::Run` with `tool: "shell_start"` and `call_id: "job-<id>"`, the
  server's job number. The machine starts the command and answers `Ran` at once. It may also
  answer `Refused`, `NeedsApproval` or `NeedsUnlock`, as for `shell`.
- **Stopping a job:** `Op::Cancel { call_id: "job-<id>" }` kills the job with its whole process
  tree, as for a running `shell`.
- **`FromMachine::Jobs { jobs: Vec<Job> }`, new.** The machine sends it after `Hello`, and again
  whenever a job starts or ends:

  ```rust
  pub struct Job { pub call_id: String, pub ended: Option<JobEnd> }
  pub struct JobEnd { pub how: JobExit, pub after_ms: u64, pub output: String }
  pub enum JobExit { Exited { code: Option<i32> }, TimedOut, Stopped }
  ```

  An older server skips it.
- **`Op::Forget { call_ids: Vec<String> }`, new.** The machine drops those ended jobs and answers
  `Forgot`. An older machine refuses the op, which is harmless: it has no jobs.
- **Bounds on the machine:**
  - it keeps an ended job until the server forgets it, at most 32, dropping the oldest first,
    with a log line;
  - it kills its jobs on `Lock`, `shell off`, and its own exit.

**This computer** answers in process (`protocol::serve`):
- `Shared` holds its jobs, and directord follows their changes as it follows a link's messages.
- Shutdown kills them; systemd would kill them anyway on a restart.
- Startup marks them lost: "the server restarted".

### Server

- **`timers.rs`:**
  - `set` (one statement: `INSERT … ON CONFLICT(session_id) DO UPDATE`);
  - `cancel`;
  - `next_due`;
  - `fire_due(conn, now)`. It deletes each due timer and queues its message from the chat
    itself, in one transaction, and returns the chats to wake. `now` is passed in, so tests don't
    wait.
- **The firing task.** Like `load::every_minute`, one task loops:
  1. It sleeps until the next due time, at most 60 s at a time, so a clock change is caught.
  2. It wakes early on a `Notify` when a timer is set.
  3. It calls `fire_due`, then `Chat::wake` on each chat.

  It ends when the chat shuts down. A wake that finds the server shutting down leaves the message
  queued, and `wake_agents` takes it at the next start, as for reports.
- **`jobs.rs`:**
  - `start`: it writes the row, asks the machine, then sets `started`, or ends the row with the
    refusal.
  - `stop`.
  - `reconcile(conn, machine, snapshot, link_opened)`, in one transaction:
    - **An ended job whose row runs:** end the row, queue the message from its chat, wake it, and
      forget the job.
    - **An ended job whose row has ended or is gone:** forget it. This is what makes repeats
      harmless.
    - **A running job with no row** (its chat was deleted): cancel it.
    - **On a link's first snapshot only:** a row created before that link opened but missing
      from the snapshot is lost. Judging only rows older than the link is the fencing: a job the
      server is starting on the new link can't be judged against a snapshot taken before it
      began.
- **Stop.** `sessions::stop_tree` also deletes the tree's timers and returns its running jobs.
  `Chat::stop` cancels each job. Their messages are still queued, but they wake no one, since the
  tree is paused (`stopped`).
- **Reports.** A hire whose turn ends with a timer set, or a job of its running, doesn't report
  yet. It reports at the end of a turn with neither. Its hirer counts it as working meanwhile, as
  it counts a hire with a turn running (`Chat::report`).
- **The sentinel** reviews `shell_start`'s command as it reviews `shell_run`'s. The review input
  is the same, plus "runs in the background, up to N minutes".

### API and web

- **`Session` gains two fields:**
  - `timer: Option<Timer { due_at, note }>`;
  - `jobs: Vec<Job { id, command, machine: Option<String>, started_at }>`, running jobs only.

  The session list and its stream carry both, and change when either changes.
- **`DELETE /api/sessions/:id/timer`** returns 204.
- **`POST /api/sessions/:id/jobs/:job/stop`** returns 204, or 404 for a job that isn't running in
  that chat.
- Both routes check ownership (`Chat::owned`) next to the route, as every session route does.
- **Above the composer,** where a paused chat says why, one line each:
  - "Wakes at 14:05" with a ×;
  - "Running `cargo build --release` · fedora · 14 min" with Stop.
- **The sidebar** gets a "waiting" dot for a chat with a timer or a running job and no turn,
  beside the dots for working, asking and paused.
- **A wake message** is the agent-message card. When it is the chat's own, its heading is not a
  link.

## Tests and the end-to-end check

- **directord (timers):**
  - set, replace and cancel;
  - `fire_due` queues from the chat itself and returns the chat;
  - a timer due before a restart fires at the next start, and says how late;
  - Stop, archive and delete cancel it;
  - your message leaves it;
  - a wake doesn't renew the allowance;
  - each wake counts as unattended, and the 101st pauses;
  - a hire with a timer reports only after the wake's turn ends with nothing pending;
  - the sentinel's input never shows a wake as yours.
- **director-machine (jobs):**
  - `shell_start` answers at once while the command runs;
  - the snapshot comes after `Hello`, on start and on end;
  - Cancel, the timeout and `Lock` each kill the whole tree, which is checked by PID;
  - the fifth job is refused;
  - an ended job is kept until forgotten, at most 32;
  - the program's exit kills its jobs, through the Windows Job Object or the Unix process group.
- **directord (jobs):**
  - reconcile ends, queues, wakes and forgets once, and a repeated snapshot changes nothing;
  - a job missing from a new link's first snapshot is lost, but a row newer than the link isn't
    judged;
  - an unknown running job is cancelled;
  - this computer's jobs are lost at startup;
  - an older machine's refusal reads "update director-machine on fedora";
  - Stop stops the tree's jobs;
  - the policy copy in migration 46 is checked.
- **Reverting a change must fail its tests.** I'll break each behavior once and watch its test go
  red.
- **End to end, free:** the QA daemon on 7787, the fake Ollama for scripted model calls, and
  TOWER as the QA machine.
  1. A chat calls `wake_after` for 1 minute and ends. About 60 s later a turn starts by itself
     with the note. The list shows the chat waiting, then running.
  2. `shell_start` with a 5-second command. The chat wakes with "exited with 0" and the output.
  3. Stop while a job runs: the process is gone (by PID), the message says stopped, and nothing
     wakes.
  4. Restart the QA daemon with a timer pending and a job running on TOWER. The timer fires late
     and says so; the job's end arrives after the relink.
  5. Browser: the composer lines, × and Stop, and the sidebar dot.

## Steps

Each step leaves `pnpm check` and the tests green.

1. **Timers, server:**
   - migration 45 and `timers.rs`;
   - `wake_after` and the firing task;
   - Stop, archive and delete;
   - hires' reports and startup.
2. **Timers, API and web:** `Session.timer`, the DELETE route, the composer line, and the dot.
3. **Jobs, machine:** `shell_start`, `Jobs`, `Forget` and the kills, for links and in process.
   Nothing on the server sends `shell_start` yet.
4. **Jobs, server:**
   - migration 46 with the policy copy;
   - `shell_start` and `shell_stop`;
   - the sentinel review;
   - reconcile for links and this computer;
   - Stop, lock and machine removal;
   - hires' reports.
5. **Jobs, API and web:** `Session.jobs`, the stop route, and the composer line.
6. **Docs:**
   - ARCHITECTURE.md: decision 8 amended, plus the agents section;
   - the built-in manual: `docs/manual/tools.md` and `limits.md`.
7. **The end-to-end check,** recorded here.

## Risks, rollback, what you'll see

- **Spend with nobody watching.**
  - A wake spends from the allowance since your last message and never renews it. Past 100 wakes
    or reports in a tree, the chat pauses.
  - A 1-minute timer loop therefore stops at whichever bound comes first.
  - A free model's loop is bounded by the 100 turns alone.
- **A background command runs unwatched for up to 24 hours,** where `shell_run` stops at 10
  minutes. A misled agent could start something harmful and leave it.
  - The same guards as `shell_run` apply: the sentinel reviews it, the tool policy applies, and
    the machine's `shell off` and lock kill jobs too.
  - At most 4 run per machine, Stop kills them, and every one shows above the composer.
  - On Unix, something it starts in a session of its own (`setsid`) escapes the kill, as with
    `shell_run`.
- **Machines lag the server.** Until TOWER's and fedora's `director-machine` are updated (the
  Machines page offers the build), `shell_start` there answers "update director-machine on …".
  The new `director-machine` works with older servers, which never send it `shell_start` and skip
  `Jobs`.
- **One cache miss per chat** at its next message, as the new tools freeze a new system entry.
- **Only a job's output start and end come back,** 4,500 bytes of each stream. The description
  says to redirect to a file for more.
- **Timing.** A timer fires within a second or two of its time. One due while the server was down
  fires at the next start and says how late it is.
- **Rollback.**
  - Each step is its own commits, which `git revert` cleanly.
  - Migrations 45 and 46 add tables; 46 also adds a policy entry where `shell_run` had one.
  - An older build refuses schema 46, so going back after a deploy means restoring
    `upgrade.sh`'s pre-upgrade snapshot, as for every migration.
- **What you'll see:**
  - New tools: `wake_after`, `shell_start` and `shell_stop`.
  - New routes: `DELETE …/timer` and `POST …/jobs/:job/stop`.
  - `Session.timer` and `Session.jobs` in the TS bindings.
  - Timer and job messages as cards, a line above the composer, and a waiting dot.
  - Decision 8 in ARCHITECTURE.md changes.
- **No new dependencies.**

## Not in this plan

- **Scheduled agents** (a nightly wiki lint, HEARTBEAT.md): a recurring run needs a budget of its
  own and a schedule editor.
- **Reading a job's output while it runs.** Redirect to a file and read it with `files_read` or
  `shell_run` meanwhile. This could become a `shell_output` tool if that proves clumsy.
- **Notifications when an agent waits for you** (item 6 in `plans/superagent.md`).
- **Waking on other events,** such as a file change or a webhook.

## Open questions (my pick first)

1. **Scope:** timers and background commands, or timers only?
2. **Stop:** should it also cancel the tree's timers and stop its background commands, or leave
   them running?
3. **Limits:**
   - Timers: one per chat, 1 minute to 24 hours?
   - Jobs: 4 per machine, 1 minute to 24 hours, 60 minutes by default?
   - Or other numbers?
4. **Your message and a pending timer:** should the timer stay, or should your message cancel it?
5. **`shell_start`'s policy:** should it copy `shell_run`'s, or start at Allow?

## Progress

- **Step 1, timers on the server: done.** Migration 45 and `timers.rs`; `wake_after` in a new
  toolset `wake`, offered to every chat; the firing task `Chat::run_timers`, started after
  `wake_agents`; Stop (and so archive and delete) cancels the tree's timers in
  `sessions::stop_tree`; a hire waiting on its timer, or with an agent that waits, doesn't report.
  - Differences from the plan:
    - `fire_due` reads SQLite's own clock, with no `now` passed in: tests move a timer's `due_at`
      into the past instead.
    - Stop on a hire that waits on its timer with no turn running reports that hire's last turn
      at once (`Chat::settle`), queued for its hirer as any stopped agent's report is. Without
      it, that turn would never be reported.
    - `agents_overview` says "waiting for its timer" for such a hire.
    - A typed hire whose type names its tools hides `wake` unless the type names `wake_after`,
      as for every other toolset.
  - Checks: 9 new tests (2 in `timers`, 7 in `chat`), plus `wake_after` in the tool and overview
    tests; the tests that list every offered tool now list `wake_after`. The worst case a call
    holds in `a_call_in_flight_holds…` grew past $0.008 with the longer tool list, so its bound
    is now $0.009. 13 mutants (scratchpad `mutants-timers1.ps1`) each fail a test.
- **Step 2, timers in the API and the web app: done.** `Session.timer` (subqueries in
  `sessions::COLUMNS`, which `RETURNING` takes too), `DELETE /api/sessions/:id/timer` (204, also
  without a timer; 404 for someone else's chat), the timer line above the box ("Wakes at 14:05",
  the note, and ×, on the device's clock), a still outlined "waiting" dot in the sidebar, and the
  wake card's heading as plain text.
  - Difference from the plan: the × on a hire that waits with no turn running has it report its
    last turn now, as Stop does, and that report wakes its hirer.
  - Checks: 2 new tests (the timer in the state and the list, the route; the ×'s report). The
    browser pass is in step 7.
- **Step 3, jobs on the machine: done.** `director-machine`'s `jobs` module runs `shell_start`
  as a shell call runs (`shell::spawn` and `Spawned::finish`, split out of `run_tree` in a
  refactor of its own); `FromMachine::Jobs` goes out after `Hello` (and `Mcp`), before any
  request is read, and again on every start, end and forget; `Op::Forget` answers `Forgot`; Stop,
  `Lock`, a changed lock, `shell off` and the program's exit (`Jobs::stop_all`, which waits up
  to 3 s) kill them. directord only skips `Jobs` until step 4.
  - Checks: 7 new tests (5 in `jobs`, 2 in `protocol`), and `Forget` in the JSON round trip.
    12 mutants (scratchpad `mutants-jobs3.ps1`): 11 fail a test. The 12th, no kill after the
    command exits by itself, can't fail on Windows, where closing the Job Object kills what is
    left anyway; the new exit case checks it on Unix.
  - Not checked here: the program's sending of `Jobs` (no test drives `serve_link`); the
    end-to-end check in step 7 does, on TOWER.
- **Step 4, jobs on the server: done.** Migration 46 (`shell_jobs`, and `shell_run`'s stored
  policy copied to `shell_start` for the Director and every hire); `jobs.rs` (rows, `reconcile`,
  the messages, `lose_all`, the startup repair); `shell_start` and `shell_stop` in the `shell`
  toolset, run by `chat/background.rs`; the sentinel shown `shell_start` as a `shell` call with
  a `background` argument saying how long it may run (its prompt and its eval unchanged);
  `Machines` takes each report in `read_link` before the next message, and follows this
  computer's jobs in process (`follow_jobs_here`); the chats to wake go to `Chat::run_woken`
  through a channel; Stop stops the tree's jobs; removing a machine loses its running jobs, in
  its transaction; startup loses this computer's.
  - Differences from the plan:
    - Fencing: no `link_opened` time. A new link's first report judges the rows the machine had
      said started (`started = 1`), since its answers on the new link come after that report and
      are read after it, in order, in `read_link`. A row still starting is never judged; if its
      answer is lost, the start ends it, and a report that names it running stops it.
    - `shell_stop` ends the job at once with no message, since its result says so, and the
      machine's report then only forgets it. The Stop above the composer and the tree's Stop go
      through the report, with the job's output.
    - A woken chat that can't run (paused, or waiting for a decision), whose message still
      waits, settles: a hire then reports its last turn, as for a timer cancelled by Stop. One
      whose message another turn took meanwhile doesn't, so nothing is reported twice.
    - An older machine's refusal reads "not started on fedora: this machine doesn't have that
      tool; update director-machine".
    - `agents_overview` says "waiting for its timer or a background command".
  - Checks: tests in `jobs` (5), `machines` (a real link: first report, end, forget, cancel,
    removal), `chat` (start and end on this computer, the sentinel's view, `shell_stop`, a hire
    and Stop, an older machine), `db` (migration 46); the tool lists in the tests now include
    `shell_start` and `shell_stop`. 15 mutants (scratchpad `mutants-jobs4.ps1` and
    `mutants-jobs4b.ps1`) each fail a test.
  - Not checked: `start_job`'s `mark_started` alone (a report marks a running job started
    too, so dropping it shows only in a corner of the fencing); `main`'s startup and shutdown
    wiring, which the end-to-end check in step 7 covers.
- **Step 5, jobs in the API and the web app: done.** `Session.jobs`, the running jobs oldest
  first (a JSON subquery in `sessions::COLUMNS`); `POST /api/sessions/:id/jobs/:job/stop` (204,
  and the job's end then comes as a message that wakes the chat; 404 for a job not running
  there or someone else's chat; 503 when its machine can't be asked); a line per job above the
  box ("Running", the command, its machine, "since 14:05", and a Stop button); the sidebar's
  "waiting" dot for a chat with a job running too.
  - Difference from the plan: each line says since when it runs, not for how long, so nothing
    has to tick to keep it true.
  - Checks: 1 new test (the state and the list, the route's 404s and 204, the end's wake);
    3 mutants (scratchpad `mutants-jobs5.ps1`) each fail it. The browser pass is in step 7.
- **Step 6, docs: done.** ARCHITECTURE.md: decision 8 now says what starts a turn unasked and how
  it is bounded, the toolsets list `shell_start`, `shell_stop` and `wake`, and the agents section
  has "Waking later" and the new UI. The built-in manual: `director/tools` (with step 1 and 4,
  which its check needs) and `director/limits` (the wake's allowance, the unattended turns, the
  timer's and the jobs' limits), whose check now states the timer's and the jobs' numbers from
  their constants.
- **Step 7, the end-to-end check: passed.** Free, on this PC: a QA directord on 7787 (fresh data
  dir, no API keys, so the sentinel left each `shell_start` to an allow), a scripted fake model
  as Ollama (scratchpad `fake-wake.mjs`), and a `director-machine` "qa-wake" joined to it with
  its own config (scratchpad `e2e-wake.mjs`): 29 checks, all PASS.
  1. `wake_after` for 1 minute: the list showed the timer and no turn; 60 s later (to the
     millisecond in the log) a turn started by itself on the message "Timer set at 20:13 UTC:"
     then "Check the build.", from the chat itself, and the timer was gone.
  2. `shell_start` of a 5-second command on the machine: the list showed the job; its end woke
     the chat with "exited with 0 after 5 s" and `stdout: built`, and the job left the list.
  3. Stop while a job ran: its end ("was stopped after …") was queued from the chat, its process
     was gone by PID, the paused chat ran no turn, and the job left the list.
  4. The daemon killed with a 1-minute timer pending and a 60-second job running on the machine,
     and started again 130 s after the timer was set: the timer fired at the start saying "1 min
     late", and the job's end, which came while the server was down, arrived once the machine
     relinked (its first report named it ended), and was forgotten.
  5. Browser (a fresh QA daemon; a throwaway account made on its setup page): the timer line
     ("Wakes at 02:47 PM", the note, ×) and the job line ("Running", the command, "qa-browser ·
     since 02:17 PM", Stop); a "waiting" dot on each chat; × removed the timer and its dot; Stop
     ended the job (its process gone by PID), whose end came as a card with a plain-text heading,
     and the chat answered it.
  - Found: at 1024 px with both sidebars open, the job line leaves its command only a few
    characters (its full text is in the tooltip and the tool row above); at 1400 px it reads
    whole. Left as it is.
  - Final checks: `cargo fmt --check`, clippy with warnings denied, every test (directord 756,
    director-machine 101 + 17), and the web app's typecheck, checks and build.

**Deploy, 2026-11-17 20:30 UTC, with your go-ahead:** pushed `21512ba..13d2422`, then deployed
`13d2422` to director.subash.us as `director-0.1.0-13d2422409` (20.1 MB), by `release-linux.ps1`
(71 s) and `upgrade.sh`, as for `944a025`. `deploy/` and `scripts/` hadn't changed since `944a025`,
and no new environment variable is read, so `upgrade.sh` alone did it.
- **Before:** the box was quiet: schema 44, no turns, no events stream, load 0.2, and one machine
  linked (3, "fedora").
- **The run:**
  - The sum checked on the box. `upgrade.sh` took `pre-upgrade-20261117T203027Z.db`.
  - The old daemon stopped at 20:30:27.945 and the new one listened at 28.084. Fedora relinked at
    29.500.
  - The script pruned the oldest release (`4159b97a44`) and the older pre-upgrade snapshot.
- **After:**
  - The schema is 46, `quick_check` is ok and no foreign key is broken on the live database; the
    snapshot is at 44 and ok. `chat_timers` and `shell_jobs` are empty.
  - Migration 46 had nothing to copy: no `shell_run` policy is stored, for the Director or any chat.
  - The new daemon offers both `director-machine` builds from its `downloads` folder.
  - 0 restarts, and 0 warnings or errors.
  - From TOWER, all 120 tries of the public `/api/health` (20:30:14 to 20:34:08) answered 200
    across the restart.
  - The live page's 10 scripts and styles are all in this build. Its chunk with the timer line
    (`conversation-MR25f74Y.js`) answers 200.
  - The other sites answered 200, 307, 404, 200 and 307 at their roots (subash.us, app, api,
    docs, pandecta), as at the last deploy.
- **Machines:** fedora still runs its older `director-machine`, so `shell_start` there answers
  "not started on fedora: … update director-machine" until it's updated from the Machines page.
  TOWER (machine 2) wasn't running; its `target\release\director-machine.exe` was rebuilt from
  `13d2422`.
- **Rollback:** stop `directord`, put `pre-upgrade-20261117T203027Z.db` back as the database,
  point `current` back at `director-0.1.0-944a025c7f` and start it, as `upgrade.sh`'s own rollback
  does. The older build refuses schema 46, so it needs the snapshot, and anything written since
  20:30:27 UTC would be lost.
