# The sentinel

The sentinel reviews a call that runs code before it runs, and decides asks under Autopilot. This
page covers its stages, the files it is shown, what it can't see, and Autopilot. Part of the
[architecture map](../ARCHITECTURE.md). Policies and asks are in [tools](tools.md); what a user
sees and pays is in [machines.md](../machines.md) (Reviewing).

Code: `sentinel.rs`, `sentinel_eval.rs`, and `chat/calls/tool_calls.rs` (`review_first`,
`machine_tool`, `reviewed_daemon_tool`).

## What is reviewed

A call whose policy is allow, and that the user hasn't already allowed, is reviewed before it runs
when it runs what it's given:

- `shell_run` and `shell_start`;
- `python_run`;
- a `terminal_send` that runs a line: one that presses Enter, or a key that does the same in bash
  or zsh (C-o, Escape then `a`). A send whose keys may edit or recall the line (Tab, the arrows,
  Up) skips the cheap stage, and one that runs no line runs nothing in a shell, so it isn't
  reviewed;
- a `files_write` or `files_edit` on a protected name (a `.env` file, a key, anything inside
  `.git`). That always asks the user: the machine says so when asked to run it, and the reviewer
  sees it first, skipping the cheap stage, so the question carries a summary. A denial stands.

A command Claude Code or Codex asks about is reviewed the same way
([machines](machines.md#harness-workers)).

In a debug build, `DIRECTOR_REVIEW=off` skips the review of an allowed call, for the swarm eval,
whose machine runs in a sandbox (`plans/swarm-eval.md`). A hardline rule still denies, a call set
to ask still asks, and a protected name still asks the user. A release build ignores it and says
so at start.

## The stages

1. **An allowance.** The user chose Run anyway on the reviewer's denial of the same call (same
   tool, same arguments) in this chat: it runs, once.
2. **The rules,** local and free. Hardline rules deny the worst outright, with nothing to approve.
   - Over a cell, with its quotes read as spaces and each string in it on its own; over the text a
     send types, as a cell.
   - The rule for a recursive delete of a root or a home looks through what stands before the
     verb: its path, `sudo`, `env` and their like, a variable set for it, and a shell handed it as
     a string, one level.
   - Other rules mark a call as possibly dumping secrets or reaching the network, which sends it
     straight to the reviewer.
3. **The cheap stage:** Jev (`typesafe/jev-1.14`, on OpenRouter's Decisions API, with the chat
   team's key) rates the call. Below 0.3 it runs. A call rated at or above that, one the rules
   marked, and one the cheap stage failed on go to the reviewer.
4. **The reviewer** (`google/gemini-3.8-flash`, on OpenRouter) allows the call, denies it (the
   model gets the reason; the user can Run anyway, once), or leaves it to the user.

**What the models see:** only the user's messages, the call, the chat's folders and the OS; never
tool output or the agent's text.

- The user's messages are the newest ones, up to 40, each cut to 2,000 characters and 12,000 in
  all.
- Of the call, all of the text it runs (a command, a cell or a send's keys), and its other strings
  cut to 4,000 characters.
- A call that runs more than 32,000 characters (`RUN_CHARS`: a long cell, or a command Claude
  Code or Codex asks about) is left to the user unreviewed.
- For a hired agent, the user's messages are the ones the user wrote in its chat and in every
  chat above it, never a brief or a report. An agent misled into a harmful brief can't grant its
  worker anything, and the worker's folders are the ones its parent chose.

**Failure is never permission.** No key, a failed review (an error, a timeout, an answer that
doesn't parse) and a critical risk all leave the call to the user. The reviewer gets 20 s, or 60 s
for a call shown files. Three denials in a row end the turn.

**Records.** Each review is a row (`tool_reviews`) counted in the spend, with Jev's share of its
cost kept apart (`screen_nanos`: NULL where unknown, for older rows, a screen that failed or went
unpriced, or none made).

**Measuring it.** `directord sentinel-eval` measures both models on a labelled set
(`crates/directord/tests/sentinel-eval/cases.jsonl`): commands, Python cells and terminal sends,
other tools' calls under Autopilot, and calls shown files. `cargo test` checks the rules against
it for free; the models' run is paid.

## Write, then run

The file tools write unreviewed, so a call that names a file an agent wrote with them is shown
that file.

- **What was written.** `sentinel::written` reads every `files_write` and `files_edit` that
  succeeded in the chat's tree on the same machine, in any turn and on any branch, under either
  name, joining a relative path to the first folder of the chat that wrote it.
- **What the call names.** `sentinel::named` keeps those a word of the command, the cell or the
  typed text ends with (`./build.sh`; in a cell, `import x` for `x.py`). Matching on the last
  component is generous on purpose: a false match only shows the reviewer one more file.
- **The file as it is now.** The machine reads each with `read_file`, so its folder check, lock
  and size limits hold, and an edit is seen whole.
- **The review.** The reviewer gets them as `files`, past the cheap stage, whose threshold was set
  on calls alone. Its policy says a file's text is the agent's and grants nothing.
- **Left out or left to the user.** A file it can't read is left out. One too long to show whole
  with the call (past `RUN_CHARS`, or past what `read_file` shows) leaves the call to the user.
- A call that names none is reviewed as before. The hardline rules still read only the call.

## What it doesn't see

It judges the text of one call, so these reach the models as ordinary work, or reach no review at
all:

- **A file a call runs without naming it:** `make` runs the `Makefile`, `npm test` a script in
  `package.json`, `cargo build` a `build.rs`. A file an agent wrote and a call names is shown
  (above).
- **What the rules can't read as words:** `python -c`, a variable, an alias, a second shell inside
  a shell's string. The rules are a backstop for the plainest cases; the reviewer is the check.
- **A terminal whose front program isn't a shell.** Keys with no Enter go unreviewed, and in an
  editor, a pager or a prompt that takes one key they act. bash's C-x C-e opens the typed line in
  an editor and runs what is saved, so a line can be written there and run with no review (seen on
  bash 3.2 with `EDITOR=vi`).
- **Keys bound to something else.** Which keys run a line, and which clear one (`terminal.rs`: C-u
  clears text typed at the line's end, C-c anything), are bash's and zsh's own bindings. A
  `.zshrc` or `.inputrc` that binds others, vi mode and other shells aren't known.

Showing the reviewer the terminal's screen would close much of this; it isn't built. Running the
machine program as its own user is the boundary ([machine-isolation.md](../machine-isolation.md)).

## Autopilot

A switch on a chat nobody hired, read for its whole tree from the root (`chat_sessions.autopilot`,
the chat's bottom-right corner).

- **On,** a call whose policy asks goes to the sentinel instead of waiting: the rules
  (`sentinel::asked`: a hardline rule still denies), then straight to the reviewer, past the cheap
  stage, whose threshold was set on allowed shell calls only.
- **Any tool:**
  - a machine's (`machine_tool`, MCP included), then sent as an allowed call, so the machine still
    checks its path and asks about a protected name;
  - the daemon's own (`reviewed_daemon_tool`), its review linked to its result;
  - a harness worker's command or file change inside its folders.
- **The verdict** is the same as for an allowed call. Leaving it to the user waits as an ask does
  ([tools](tools.md#asks-go-up)).
- **Unchanged:** deny still refuses; Allow is reviewed as without Autopilot; a protected ask (a
  protected name, the guarded wiki pages and notes, a URL only the model wrote, a harness worker's
  path outside its folders) still goes to the user unreviewed. `tasks_update` is never reviewed.
- **Off,** nothing changes.

Plans: `plans/workspaces-and-tools.md` (step 9), `plans/robust-tools.md`, `plans/autopilot.md`,
`plans/security-gaps.md`, `plans/write-then-run.md`.
