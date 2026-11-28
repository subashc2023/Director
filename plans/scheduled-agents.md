# Scheduled agents: a saved message that starts a chat on a schedule

Status: done. Approved 2026-11-28 with every pick as written, built on branch `scheduled-agents`,
merged as `459fbb7` and deployed as director-0.1.0-7ef1364a16 the same day (schema 67), with a fix
to a run's lateness. Progress is at the end.

Every plan since wake timers has deferred this: "a recurring run needs a budget of its own and a
schedule editor" (`plans/wake-timers.md:423`, `plans/cleanup.md:499`). Notifications are in, so a
run that needs you can now reach you.

## Goal

- **You save a message, a time and a budget.** For example: "Every night at 02:00, lint the team
  wiki and fix what's broken", at $1 a run.
- **At that time the server starts a chat with the Director** with that message, as if you had sent
  it then, and with that budget.
- **You see each run as a chat,** listed under its schedule. You hear about it the way you hear about
  any chat: it finished, it waits for your OK, it paused. A run that couldn't start tells you why.

## What's there now

- **Starting a chat needs no browser.** `Chat::create(user, NewSession)`
  (`chat/api/settings.rs:155`) takes an account and the new-chat request. Only the route
  `POST /api/sessions` calls it today.
- **A new chat's first message is your word** (`from_session_id` is NULL, `chat_store.rs:442`). So
  the chat starts with a fresh allowance (your account's setting, $5 by default, copied onto the
  chat) and a count of 0 turns on its own. The sentinel reads that message as your instruction.
- **Timers show how a loop runs.** `Chat::run_timers` (`chat/engine/wake.rs:114`) sleeps until the
  next due timer, at most 60 s, or until one is set. A timer that came due while the server was
  down fires at the next start and says how late it is.
- **Notifications.** Finished work is told when a root chat's tree goes quiet while you're away
  (`chat/engine/finished.rs:35`). Asks and pauses come from the sweep (`notifications/sweep.rs`).
  But a pause is pushed only for chats that hired or were hired (`sweep.rs:59-66`), so a Director
  chat that worked alone and paused would stay silent. Nothing tells you about a run that never
  started, since nothing starts on its own yet.
- **Spend is by team.** Each call records its team, and the team's saved keys pay
  (`inference.rs:72`). Nothing caps spend per team or per key.
- **No time-zone code.** Times are SQLite's UTC text, and the server has no date library.
- **ARCHITECTURE's decisions** say "No automatic resume, except what an agent's own tools ask for"
  (`docs/ARCHITECTURE.md:686`). A schedule is a new trigger, so that decision changes.
- **A small bug on the way:** the pause banner says "Paused after 100 turns on its own" whatever your
  limit is (`apps/web/app/conversation.tsx:66`). The limit is a setting, 10 to 10,000.

## Options and picks

### 1. What a run is

- **A new chat each run (my pick).** It reuses `Chat::create` whole, so the allowance, the limit on
  turns on their own, the sentinel and the notifications work unchanged. What a run learns carries
  over through the Director's notes and the team wiki, which exist for that. The cost is a chat per
  run: 30 a month for a nightly schedule, grouped under it.
- **One standing chat that each run writes into.** The history is in one place. But a run's message
  needs new rules (is it your word, does it renew the allowance, does it reset the count?). A
  paused or stuck chat blocks every later run, and the context grows every night.

### 2. The shape of a schedule

- **Days of the week and a time (my pick):** every day, weekdays, or Mondays, at 02:00. That covers
  nightly and weekly runs. It is stored as a set of days and a minute of the day.
- **Cron expressions.** They allow more shapes (every 15 minutes, the first of the month), but they
  need a parser, and the UI would have to explain the syntax. Frequent checks inside one chat are
  what `wake_after` is for.

### 3. Time zone

- **UTC, shown in your time (my pick).** No dependency. The editor shows "02:00 your time (01:00
  UTC)". A run keeps its UTC time, so it moves an hour on your clock when daylight saving changes,
  and the editor says so.
  - The days convert too. "Mondays at 01:00" in UTC+2 is Sundays at 23:00 UTC. The editor shifts
    the set of days whenever the conversion crosses midnight, and the web tests cover it.
  - Near midnight, a daylight-saving change can move a run onto the next or previous day on
    your clock. The editor shows the conversion at today's offset.
- **Your time zone, kept across daylight saving.** That needs the time-zone database, which means a
  new dependency (`jiff`, with its bundled data).

### 4. Budget

- **Each run gets the schedule's budget** instead of the account's allowance. It defaults to your
  allowance. The editor also shows "up to $X a month" (the budget times the runs in a month).
- **A message you send into a run's chat renews it,** as in any chat with the Director. By then you
  are watching.

### 5. Asks during a run

- **They wait for you, and you get a push (my pick).** The sweep pushes for a run's chat as it does
  for hires. Autopilot is a switch on the schedule, off by default, as it is on a new chat.
- **Autopilot always on for runs.** Nothing would wait, but the sentinel would decide alone on every
  run.

### 6. Overlap, missed runs and failures

- **One run at a time per schedule.** If the last run is still going when the next one comes due,
  the new one is skipped. The schedule then says "Skipped at 02:00: the last run was still going".
  - "Going" is the opposite of what finished work already uses (`idle_tree` and `is_busy`,
    `chat/engine/finished.rs:41-87`): a turn, an ask, a timer, a background command, or a pause
    for budget or turns.
  - So a run paused overnight blocks the next one until you answer it or stop it. You were told
    about the pause, and Stop counts as done.
- **Missed runs (my pick: one catch-up).** A run that came due while the server was down starts
  when it comes back, and says how late it is, as a timer does. If several were missed, only one
  runs. *Else:* missed runs are skipped.
- **A run that can't start** is recorded on the schedule and told once by push, and by email if
  you've turned that on: "Didn't run: Wiki lint: the machine is offline". The reasons are
  `create`'s own: no key, a folder's machine offline or locked, the team no longer yours, storage
  full.
- **A failure that lasts.** After 3 failed runs in a row, the schedule switches itself off and says
  so in that notice. Otherwise a schedule whose team, model or machine is gone would fail every
  night, silently after the first notice.

### 7. Who can make schedules

- **Any account, for itself, in a team it may use (my pick).** Runs pay from that team's keys, like
  any chat. Nobody sees another account's schedules.
- **A limited login** (signed in elsewhere, `plans/sign-in-anywhere.md`) can list schedules, switch
  them off and delete them, but can't create or change them. A schedule keeps acting after that
  login ends, so it is treated like a security setting.

## Design

- **The table** (migration 67): `schedules`.
  - Columns: `id`; `user_id` and `team_id` (deleted with the account or the team); `name` (1 to
    80 characters); `days` (1 to 127, one bit a day); `minute` (0 to 1,439, UTC); `budget_nanos`
    (above 0); `enabled`; `next_run_at` (null while off); `last_run_at`, `last_outcome` and
    `notified`; `created_at`.
  - `spec` is the saved new-chat request, as JSON: the message, model, provider, effort, folders,
    machine, memory and Autopilot, never files. The server reads it only to start a chat.
    - It is not `NewSession` itself. That type refuses unknown fields
      (`sessions.rs:275-277`), so renaming a field there would break every saved schedule.
    - Instead it is a lenient struct of its own that becomes a `NewSession` when a run starts. A
      round-trip test holds the two together.
    - Saving checks it as far as `create`'s own checks can without the moment: everything except
      a machine being online and storage.
  - The message is at most 19,500 characters, so the first line fits under a chat's 20,000.
  - `chat_sessions.schedule_id` points to the schedule (set to null if it's deleted), with an index.
    It finds a schedule's runs and its latest run.
- **`schedules.rs`:**
  - The store.
  - `next_run(days, minute, after)`, a plain function over seconds since 1970. The weekday comes
    from the day count, since 1 January 1970 was a Thursday. SQLite formats the result, as it does
    the timers' times.
  - Limits: 20 schedules per account, a name of at most 80 characters, a message of at most 19,500.
- **Starting a run.** `create` gains an internal way in. In create's own transaction it sets the
  chat's budget, its schedule and its title (the schedule's name and the date). The route's
  request doesn't change. The first message starts with one line: "Scheduled run: Wiki lint,
  Friday 28 November, 02:00 UTC." The manual says what that line means.
- **The loop.** `Chat::run_schedules` is spawned in `main.rs` beside `run_timers`. It sleeps until
  the next run, at most 60 s, or until a schedule changes. For each due schedule:
  - One transaction moves `next_run_at` forward before the run starts, so a crash never runs it
    twice.
  - A set in memory holds the schedules being started. Run now and the loop can't both pass the
    overlap check.
  - The loop stops before `create` once the server is shutting down. If `create` refuses because
    of the shutdown, `next_run_at` goes back, so the run starts at the next start, late.
  - Then it checks for overlap and calls `create`. The outcome goes on the schedule.
- **Routes:** `GET` and `POST /api/schedules`, `PATCH` and `DELETE /api/schedules/{id}`, and
  `POST /api/schedules/{id}/run` (Run now: a run with the same rules, for trying a schedule out).
  Each sees only the caller's own schedules.
- **Notifications:**
  - **Pauses in a run.** The pause rule adds `schedule_id IS NOT NULL` in both places that hold it:
    the sweep and the Needs you count (`apps/web/app/needs-you.ts:43-46`). The push count and the
    badge then agree.
  - **A run that didn't start** has no chat. The sweep's news, its `notified` mark and its link are
    all per chat (`sweep.rs:202`, `218`). So failures get a path of their own: told once per
    failure, linking to the Agents page.
- **`chat_sessions`' new column** changes the SQL text a test holds (`db.rs:4002-4008`). That test
  is updated in step 1.
- **The web app:**
  - **The Agents page** gets a Schedules section. Each row has the name, when it runs (in your time),
    the next run, and the last run linked to its chat. It also has the budget per run, an on/off
    switch, Run now, Edit and Delete.
  - **The editor** has the name, the message, the days, the time, the team, the model and effort,
    folders and machine (optional), the budget per run and Autopilot.
  - **A run's chat** is titled with the schedule's name and the date, and shows a Scheduled tag in
    the list and its header.
  - **The pause banner** says your limit, not 100.

## Steps

Each step is one or two commits of about 200 lines, with its tests.

1. **The table and `schedules.rs`:** migration 67, the store, `next_run`. Tests: next run across days
   and weeks, the checks, the migration.
2. **The routes:** list, create, change, delete; the limit of 20; the checks on saving; limited
   logins; the bindings.
3. **Starting a run:** `create`'s internal way in, the first line, and `Session.schedule_id`.
4. **The loop:** due schedules start runs; overlap; missed runs; shutdown; switching off after 3
   failures; outcomes. Tests on tokio's paused clock.
5. **Run now.**
6. **Notifications:** pauses in a run are pushed; a run that couldn't start is told once.
7. **Web:** the Schedules section (the list, the switch, Run now, Delete).
8. **Web:** the editor, for new schedules and changes. The new-chat controls live in the
   conversation page's draft state (`conversation.tsx:462-479`), not in a form. So the editor is
   its own form, and it reuses the pickers that are components. This step may take two commits.
9. **Web:** a run's chat shows its schedule; the pause banner says your limit.
10. **Docs:** the manual (`limits.md`, beside timers: what a scheduled run is, and to end it with a
    short report and keep what's worth keeping in notes), ARCHITECTURE (the decision, Agents) and
    the README.
11. **A local trial** on its own port and data folder, with the stand-in model:
    - A schedule set two minutes ahead runs.
    - Run now, while that run is going, is refused, and the next due run is skipped.
    - A run whose machine is offline is told.
    - A restart over a due run starts it late, once.

## Risks

- **Spend with nobody watching.** It is bounded by the budget per run times the runs. The editor
  shows the monthly figure, the switch stops it, and deleting a team deletes its schedules.
- **A chat a night.** Storage is counted in bytes (2 GB an account by default), and a run is small.
  You can archive or delete runs; cleaning them up automatically is not in this plan.
- **Timing.** A run starts within a minute of its time. A restart at that minute delays it, and it
  says so.
- **Your word.** The first message is yours: you wrote it. So the sentinel treats it as your
  instruction, exactly as if you'd typed it at 02:00. That's why limited logins can't create
  schedules.
- **Rollback.** Revert the commits. Migration 67 only adds. An older build refuses schema 67, so
  going back after a deploy means `upgrade.sh`'s pre-upgrade snapshot, as for every migration.
- **Deploy:** schema 66 to 67, with your OK.
- **What you'll see:**
  - A Schedules section on the Agents page, and its editor.
  - Runs as chats with a Scheduled tag.
  - Notifications for runs that didn't start.
  - The changed decision in ARCHITECTURE.
- **No new dependencies** with question 2's pick.

## Not in this plan

- **Agents setting schedules** (a tool). A schedule is a standing instruction from you. An agent
  that made one would be spending on its own indefinitely.
- **Cron expressions, every N hours, monthly.**
- **Writing into an existing chat on a schedule** (option 1's else).
- **Cleaning up old runs automatically.**
- **Caps per team or per key.** That is the "OpenRouter keys per project" plan.
- **HEARTBEAT.md as a note.** A schedule's message can say "read HEARTBEAT.md in the wiki and do
  what it says".

## Open questions (my pick first)

1. **A run:** *Pick:* a new chat each time. *Else:* one standing chat.
2. **Time zone:** *Pick:* UTC shown in your time, which moves an hour with daylight saving. *Else:*
   a time-zone library (a dependency) that keeps your local time.
3. **Asks during a run:** *Pick:* they wait for you with a push, and Autopilot is a switch per
   schedule, off by default. *Else:* Autopilot always on for runs.
4. **Missed runs:** *Pick:* one catch-up when the server comes back. *Else:* none.
5. **Who:** *Pick:* any account for itself, in teams it may use; limited logins can't create or
   change schedules. *Else:* the server's owner only, at first.
6. **Limits:** *Pick:* 20 schedules per account, and a budget per run that defaults to your
   allowance. *Else:* your numbers.

## Progress

- 2026-11-27: drafted on branch `scheduled-agents`, from `main` at `f57a914`. The facts come from a
  read of the timers, the allowance, `create`, the sweep and the web app's pages. The sweep rule
  and the banner were checked by hand.
- 2026-11-27: a read-only review against the code confirmed the claims about `create`, the
  allowance, finished work, limited logins (`Caller::require_full`, `auth.rs:104`), the cascades
  and the index guard. It found nine holes, now in the plan:
  - days shifting across midnight;
  - Run now racing the loop;
  - what "still going" means;
  - a run lost at shutdown;
  - the saved request breaking when `NewSession` changes;
  - failure notices with no chat;
  - the first line passing 20,000 characters;
  - a failure repeating every night;
  - the SQL-text test and the editor's form.
- 2026-11-28: built in 14 commits on `scheduled-agents` (server 5, web 6, docs 1, plan 2). Where it
  differs from the design above:
  - **Columns.** Besides `last_outcome` (`started`, `skipped`, `failed`) the table has
    `last_reason` and `failures` (in a row). A new failure clears `notified`, which the sweep sets
    once it's told; a timestamp mark could miss a second failure in the same millisecond.
  - **A third place holds the pause rule.** The Agents board (`agents::board`) lists a run from the
    start too, or a run that paused alone would push and count without showing under Needs you.
  - **Shutdown.** The loop starts nothing once the server is closing, so a due run stays due. If the
    shutdown refuses a run after its chat was made, that chat is deleted and `next_run_at` goes back.
  - **Run now** records a start, not a refusal: its refusal is the route's answer. It works on a
    schedule that's off and doesn't move the next run.
  - **Saving** checks the provider, model, reply limit, team, the model's machine, the key and the
    folders' machine; not the folders, which need that machine online.
  - **Tests** call the loop's step (`start_due`) on schedules made due in the database, as the
    timers' tests do, rather than on tokio's paused clock.
  - **Web.** The editor's pickers read the shell's open chat view, so the editor publishes a draft
    view while it's open; the right rail and the new-chat backdrop ignore it on the Agents page. A
    run is marked in the chat list with a calendar glyph, and in the chat's header with a tag.
- 2026-11-28: the local trial (port 7791, its own data folder, a stand-in model on the `ollama`
  provider) passed all four:
  - a schedule two minutes ahead ran at 06:00:00, titled "Nightly check, 28 Nov", with its $0.50
    budget and the first line, and its next run moved to the next day;
  - Run now while that run waited on a timer was a 409, and a run due then was skipped ("the last
    run was still going") with no second chat;
  - a run on a machine that wasn't linked failed with "qa-laptop is offline; …", recorded, with no
    chat left behind; the push itself wasn't seen (no device locally; the sweep's test covers it);
  - a restart over a run due 30 minutes before started it once, "30 min late".
  The Schedules section and the editor were checked in the built-in browser (Chromium), not Safari.
- 2026-11-28: a read-only review of the server diff found five defects, each now fixed with a test
  where it can have one:
  - **Stop didn't end a run.** Stop and Archive leave an ask unanswered and hires' reports queued,
    which `still_going` counted, so every later run would have been skipped. A run stopped or
    archived is now over once its own turn ends.
  - **A busy loop while shutting down:** the loop now waits its usual minute once the server is
    closing.
  - **One run's database error dropped the others** already taken: each run is started and
    recorded on its own.
  - **`told` could mark a newer failure,** and **`put_back` could undo an edit made meanwhile:** both
    now match the exact value they expect.
  - Also from it: a saved request that a later build can't read fails its own run, not every
    schedule's.
- 2026-11-28: merged as `459fbb7` (pull request 19), with `http-tests` merged after it. The two
  branches together passed `pnpm check` (1,119 server tests) before either landed. `main`'s CI then
  failed twice. On `459fbb7` it was a shutdown test that was already flaky
  (`stopping_stops_the_turns_ends_the_streams_and_returns`, not fixed here). On `aaf3cb2` it was
  this plan's own bug: a run due 95 minutes ago could say "94 min late", because `late` subtracted
  two `julianday` doubles, which can fall a hair short. Pull request 20, merged as `7ef1364`, counts
  whole seconds instead, with a test over every minute of a day. Deployed as
  director-0.1.0-7ef1364a16; the server's database went from schema 66 to 67. Not seen yet in real
  use: a schedule's run on the server, the failure push on a device, and the pages in Safari.
