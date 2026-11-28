# The repo cleanup: a trunk named main, a check that runs, releases you can name

Status: approved 2026-11-25 with every pick as written; done 2026-11-25. Steps 1 to 8 reached
`main` in pull request #3; step 9, and the terminal fix it led to, on branch
`terminal-session-kill`. Open question 9 was answered yes on 2026-11-28, for
plans/collapse-migrations.md.

You asked why the repo is still on `direct-providers`, and for a cleanup that sets it up for
success, no holds barred. The 2026-11-19 cleanup (plans/cleanup.md) swept the code; this one is
about what surrounds it: the trunk, the gate before the server, releases, and whether the plans and
docs say what's true. It also fixes the few real risks the reviews found.

## Goal

1. The trunk is `main`, and nothing reaches it, or the server, without `pnpm check` passing on
   Linux, and the machine program building and passing its tests on macOS and Windows.
2. Each deploy is a tag and a GitHub release, built with pinned toolchains from a clean checkout.
3. The plans index and the docs say what's true, and a check keeps the index complete.
4. A poisoned lock restarts the daemon. The machine program stops what it started on SIGTERM and
   finds Homebrew's tools when it runs as a service. The docs say plainly what a machine trusts its
   server with.

Not the goal: restructuring the code. That is in Next plans, one plan each, once the gate exists.

## How this was checked

- A fresh clone on macOS (Apple silicon; Rust 1.99.1, Node 26.12.1, pnpm 12.3.4).
  `cargo build --workspace` failed: `openpty`'s pointers are `*mut` on macOS (fixed in 418684b).
  With the fix, `pnpm check` passed in 5 min 3 s: 1,202 Rust tests, 122 web tests, the web build,
  and no change to the bindings.
- Four read-only reviews: the server crate, the machine program with deploy/, the web app, and the
  docs, plans and process. Every claim used here was checked again by hand. The line numbers are
  from 418684b.
- GitHub: one branch, no Actions, no branch protection or rulesets, no tags or releases, and two
  merged pull requests (#1, #2).

## What's there now

### The branch

`direct-providers` began 2026-11-13 as the branch for plans/direct-providers.md (c59135a). Other
work kept merging into it ("Merge branch 'worktree-agent-…' into direct-providers", ce3a4b8, the
same day). On 2026-11-15 the GitHub repo was created by pushing it, so it is the default branch and
the only one; a `main` never existed there. Nothing outside plans/ names it (29 plans do). The
self-fix loop looks up the default branch each time (docs/manual/self-fix.md:49), so a rename
doesn't break it.

### What runs before code reaches the server

Nothing automatic. `pnpm check` (package.json:7) is the only gate, run by hand or by an agent.
There were 752 commits in 10 days, 75 a day on average and 185 on 2026-11-19, and all of them
landed on the branch that gets deployed.

The machine program didn't compile on macOS, a documented platform (docs/machines.md:302), and
nothing noticed. The release builds Linux and Windows only (scripts/release-linux.ps1:33,
scripts/release-linux.sh:22-23) and runs no tests.

Toolchains aren't pinned in the repo. README.md:70 says Rust 1.90+ and Node 22+. The release uses
Rust 1.98.1 (scripts/release-linux.ps1:10-12, docs/hosting.md:112), and this check used 1.99.1.

### Releases

scripts/release-linux.ps1 builds a release on the Windows PC. You copy it to the server by hand, and
deploy/upgrade.sh installs it.

What's good:
- The Linux binaries build in a Rust image pinned by digest, with `--locked`.
- upgrade.sh takes a snapshot first and rolls back on a failed health check.

The gaps:
- **A deploy is known only by a commit message.** The version is always 0.1.0 (Cargo.toml:6).
  17 commits record a deploy ("Plan: … deployed as director-0.1.0-<sha>"); there are no tags or
  GitHub releases.
- **The web UI is built from whatever is in node_modules.** There is no
  `pnpm install --frozen-lockfile` before the build (release-linux.ps1:44). The clean-checkout
  check skips untracked files outside deploy/ (release-linux.ps1:15), so a stray file the web app
  imports can ship.
- **The `.sha256` beside the tarball catches a bad copy, not a swapped file.** Machines then
  update to whatever the server offers.
- **upgrade.sh's rollback loses attachment files.** It moves the database aside
  (deploy/upgrade.sh:102-105) but not the attachment files, as restore.sh does
  (deploy/restore.sh:63). The daemon's startup sweep then deletes files uploaded between the
  upgrade and the rollback, so the database set aside can't be restored whole.

### Plans and docs

The docs match the code: module names, env vars and migration numbers all check out. The index
doesn't match the plans:
- **8 plans have no row in plans/README.md:** autopilot, cheap-compaction, compaction-warnings,
  hire-asks, prompt-layers, storage-limits, ui-system and unified-director.
- **2 rows are out of date.** chat-attachments and team-view are listed as active and not merged
  (plans/README.md:20, :56); both are deployed (3ab1d96, ba41fdd).
- **AGENTS.md:25's "don't touch plans/shared-machine-models.md" is obsolete.** It kept two sessions
  apart on 2026-11-16, and that work is merged and deployed.
- **2 README lines are wrong.** README.md:63 names only release-linux.ps1, though release-linux.sh
  is its other half. README.md:64 lists docs/ as ARCHITECTURE and machine-isolation.md, leaving out
  hosting.md and machines.md.
- **Status updates are a fifth of the history.** 164 of the 726 non-merge commits touch only
  plans/, and 122 of them are "Plan:" status updates. A status moves through approved, built on
  branch X, merged, pushed and deployed as …, and each move is a commit.
- **AGENTS.md:22's "about 200 lines of diff" isn't the rule in practice.** 241 of 525 commits that
  touch code go over it; the biggest are moves.

### Risks in the code

- **A poisoned lock stops the daemon from working without stopping it.**
  - Every database call takes one `Mutex<Connection>` and `expect`s that it isn't poisoned
    (crates/directord/src/db.rs:1642-1644). The chat's turn lock works the same way
    (crates/directord/src/chat.rs:326).
  - A panic inside a query's closure poisons the database lock, and after that every call panics.
    Tokio catches each panic in its own task, so the process stays up, and systemd's
    `Restart=on-failure` (deploy/directord.service:40) never fires.
  - There is no release profile or panic hook.
- **The machine program handles only Ctrl+C** (crates/director-machine/src/link.rs:314, :363,
  :560).
  - launchd's stop, `uninstall` and logging out all send SIGTERM.
  - Its children run in their own process group or session. On macOS its shells, kernels,
    terminals and Claude Code runs keep running after it exits.
  - Under the Linux service, systemd stops the whole cgroup, so Linux is covered there.
- **The service runs with launchd's minimal PATH.**
  - Neither the systemd unit (crates/director-machine/src/service.rs:181-197) nor the launchd
    plist (:211-242) sets a PATH.
  - `claude`, `codex` and `python3` are looked up on PATH (harness_runs.rs:516, :587;
    kernels.rs:235-247).
  - Under launchd that PATH is `/usr/bin:/bin:/usr/sbin:/sbin`. So Homebrew's tools and
    npx-started MCP servers work from a terminal but aren't found under the service, and
    `python3` becomes Apple's.
- **On Linux a machine can share `/`** (crates/director-machine/src/share.rs:168-170). The file
  tools can then read `/proc/<pid>/environ` for the machine program, which gets past the
  environment allowlist (crates/director-machine/src/process.rs:11-49).
- **The docs promise more than the shell switch gives.**
  - docs/machines.md:280-281 tells a machine that "must hold against its server" to turn its
    shell off.
  - With the shell off, the file tools still work (docs/machines.md:39-40). So a server can still
    write a shell's startup file, a LaunchAgent, a git hook, or a project's own scripts in any
    folder the machine shares. That code runs later, as the user.
  - A deny-list can't close this, because there are too many places where code runs later.

## Options and picks

1. **The trunk's name.**
   - **`main`** (my pick). It's what tools and people expect. GitHub's rename sets the default
     branch, retargets open pull requests and redirects web links.
   - Keep `direct-providers`. No churn, but it names a plan from 2026-11-13, and it misled you.
2. **How work lands on `main`.**
   - **Pull requests that must pass CI** (my pick).
     - Agents and worktree tracks already work on branches. A track or plan step becomes a pull
       request, merged when it's green.
     - Merge or fast-forward as now, not squash, so per-step commits stay bisectable.
     - On GitHub Free a private repo can't make the check required. It still runs and shows on
       each pull request, and landing through pull requests is a habit, not a lock.
   - Push to `main` as now, and CI reports afterwards. No friction, but a red build is already on
     the branch that gets deployed.
   - A local pre-push hook that runs `pnpm check`. Free, but 5 minutes per push, easy to skip,
     and it can't cover macOS or Windows.
3. **What CI runs.**
   - **Split by platform** (my pick).
     - **Ubuntu:** `pnpm check` on every pull request and every push to `main`.
     - **macOS and Windows:** clippy and the tests for `director-machine`, which holds the
       platform code. They run on pull requests that touch `crates/director-machine/`,
       `Cargo.lock` or `.cargo/`, and nightly.
     - Cargo and pnpm caches. One run per branch at a time, with a newer push cancelling an older
       run. Third-party actions pinned by commit.
   - All three platforms running everything on every push. Thorough, but macOS and Windows minutes
     count several times over on a private repo.
4. **Releases.**
   - **Tags now, a CI build later** (my pick).
     - Now: tag each deploy with its release name and make a GitHub release with the tarball.
       Pin the web install (`--frozen-lockfile`) and refuse any untracked file.
     - Later, in a plan of its own: build releases in CI when a tag is pushed.
     - The first half is small, and the tags replace the "Plan: deployed as" commits. The second
       half moves a Windows build, a Docker build and the copy to the server, which deserves its
       own look.
   - Build releases in CI now.
5. **A poisoned lock.**
   - **Exit when a lock is found poisoned** (my pick). systemd restarts the daemon in 2 s, and
     `directord.socket` holds connections meanwhile. Other panics stay confined to their request,
     as now.
   - `panic = "abort"` in the release profile. Simplest, but any panic in any handler restarts the
     daemon, with its running turns.
   - Take the connection back (`PoisonError::into_inner`) when SQLite shows no open transaction
     (`is_autocommit`). No restart, but it trusts that nothing else was left half-done in memory.
6. **What a machine trusts its server with.**
   - **Say it plainly** (my pick). A machine trusts its server with whatever its shares expose.
     The shell switch limits what runs without you; it isn't a wall against a compromised server.
     To hold against a server, share nothing it may write, or don't link the machine.
     docs/machines.md:277-281 changes, and docs/machine-isolation.md where it leans on the switch.
   - Enforce it. With the shell off, refuse writes to startup files, LaunchAgents, systemd user
     units, git hooks and the program itself, and sign releases. The deny-list can't be complete,
     since a project's own scripts run later too, and signing needs a key and someone to keep it.
7. **Keeping the plans index true.**
   - **A check in `pnpm check` that every plans/*.md has a row in plans/README.md** (my pick).
     Also, a plan's Status is written when it's approved and when it ends, not at each move, and
     deploys are recorded as tags instead.
   - Fix the index by hand, now and whenever it drifts.

## Steps

Each step leaves `pnpm check` green and is about 200 lines or less. Steps 1, 3 and 5 change GitHub,
and each waits for your OK at that point. Deploying waits for your OK, as always.

1. **Merge the macOS fix and rename the trunk.** Fast-forward `direct-providers` to 418684b, then
   rename it to `main` on GitHub. Each clone then runs:
   `git branch -m direct-providers main`, `git fetch origin --prune`,
   `git branch -u origin/main main` and `git remote set-head origin -a`. That means this Mac, the
   Windows PC and the self-fix loop's clone. Old plans keep the old name; they're history.
2. **Pinned toolchains.**
   - `rust-toolchain.toml` at 1.98.1, the release image's version.
   - `.node-version` and `engines.node` (Open questions).
   - README.md:70 and docs/hosting.md agree with them.
   - release-linux.ps1 checks the image against `rust-toolchain.toml` instead of keeping its own
     copy of the version.
3. **CI** per pick 3. Add `.github/workflows/ci.yml`, then the ruleset that requires it on `main`
   where the GitHub plan allows (pick 2). README's checks section names the workflow. The first
   macOS and Windows runs may turn up more platform-only code that has never been linted there;
   fixing it is part of this step.
4. **The docs say what's true.**
   - plans/README.md: the 8 missing rows, chat-attachments and team-view done, and this plan's row.
   - `scripts/check-plans.mjs`, run first in `pnpm check` (pick 7).
   - AGENTS.md: drop the shared-machine-models rule, and state the 200 lines as a target that
     excludes moves.
   - README.md:63-64.
   - docs/machines.md and docs/machine-isolation.md per pick 6.
   - Old plans' own Status lines stay as written; the index already says they record the day they
     were written.
5. **Releases you can name.**
   - release-linux.ps1 runs `pnpm install --frozen-lockfile` before the web build, and refuses
     untracked files anywhere.
   - docs/hosting.md's upgrade ends with tagging the deployed commit and
     `gh release create <name> <tarball> <sha256>`. That replaces the "Plan: deployed as" commit.
   - upgrade.sh's rollback links the attachment files aside, as restore.sh does.
   - With your OK, tags for the 17 deploys the log records.
6. **A poisoned lock exits** (pick 5). db.rs and chat.rs log it and exit. A test runs a poisoned
   call in a child process and sees it exit.
7. **The machine program stops what it started.** SIGTERM and SIGHUP end it the way Ctrl+C does
   (link.rs), with a test that sends SIGTERM to a running program and finds no child left.
8. **The machine program as a service, and Linux shares.**
   - `install` writes the installing shell's PATH into the unit and the plist (service.rs).
   - A share refuses `/proc`, `/sys` and `/dev` on Linux (share.rs, fs_scope.rs).
   - Each gets a test.
9. **The end-to-end check.**
   - CI is green on all three platforms.
   - On this Mac: `director-machine install`; a terminal and a Python kernel started through the
     server; then `launchctl bootout`, after which `ps` shows nothing it started. The kernel uses
     Homebrew's `python3`, and a Claude Code run finds `claude`.
   - The results go in Progress.

## Next plans (not in this run)

One plan each, after CI exists, so each refactor is checked on all three platforms.

- **Collapse the 62 migrations** into one baseline, plus a `schema.sql` snapshot that `cargo test`
  writes, like the bindings. This is only safe if the Debian server's database is the only one
  (Open questions).
- **Split the chat module.** It is about 11,900 lines of code in 22 files; `impl Chat` spans 14 of
  them, and 20 use `use super::*`. Split it into the turn engine, the agent tree and the API, with
  explicit imports.
- **A lib.rs for directord,** so the API tests can move to tests/. crates/directord/src/http.rs is
  655 lines of code and about 5,100 lines of tests from :656 on.
- **One definition per tool.** Adding a tool means editing the `Tool` enum, `TOOLSETS`,
  `WRITING_TOOLS`, `SUMMARIES`, a `*_specs` function and the dispatch (tools.rs,
  chat/tool_calls.rs). A mismatch shows only at run time.
- **Read connections beside the writer.** Each open chat re-reads its state every second
  (chat.rs:190) on the one connection. The load line's wait counts show when that matters.
- **One `read_capped`** for the 4 copies (arena.rs:604, chat_completions.rs:962,
  openrouter.rs:408, web.rs:405).
- **The web app,** in plans/web-structure.md:
  - Biome for lint and format in `pnpm check`.
  - Component tests (vitest and Testing Library), starting with the event stream.
  - `Conversation` (one 684-line function, conversation.tsx:104) split into a `useSessionEvents`
    hook and a `Transcript`.
  - One `useEventSource` for the 3 streams (conversation.tsx:208, sessions-stream.ts:23,
    team-stream.ts:39).
  - The `ShellContext` in shell-state.tsx split by concern.
  - app.css (4,130 lines) split by area.
- **Releases built in CI,** from pick 4: plans/ci-releases.md.
- **Signed releases,** if pick 6 goes the other way.

## Considered, and left alone

- **Moving finished plans to an archive.** ARCHITECTURE cites plan paths 38 times, and the code
  128 times in 67 files.
- **An `llm/` folder, or renaming module pairs.** The 2026-11-19 cleanup turned renames down as
  churn.
- **Deleting the code for old stored shapes.** Frozen chats and old tool names are kept on purpose
  (plans/cleanup.md), and deleting it would mean rewriting stored chats.
- **A version number per deploy.** The tag names the commit, and nothing reads a version yet.
- **LICENSE, CONTRIBUTING and CHANGELOG.** The repo is private, with one owner, and the GitHub
  releases serve as the changelog.

## Risks, rollback and what you'll see

- **The rename.** GitHub redirects web links but not `git pull` of the old name. Each clone needs
  step 1's four commands once.
- **CI minutes.** A cold Rust build on a hosted runner is slow, and frequent pushes can use up a
  private repo's free minutes. Cancelling superseded runs and filtering macOS and Windows runs by
  path keep that down. Usage shows in GitHub's billing settings.
- **Tests that lean on the dev box.** Tests that need Python, a shell or git may need setup on a
  runner; step 3 finds out.
- **Pull requests add a step** for agents that merge locally today. The self-fix loop already works
  this way.
- **Exit on poison.** A bug that panics inside a query now restarts the daemon (2 s, with
  connections held by the socket), where today it leaves the daemon up but broken.
- **Rollback.** Revert each step's commits. The branch can be renamed back, and tags can be deleted.
- **What you'll see:**
  - `main` on GitHub, with a check on every pull request and every push to it.
  - Releases on the repo page instead of "Plan: deployed as" commits.
  - A complete plans index.
  - On macOS, stopping the machine service stops what it started.

## Open questions (my pick first)

1. Trunk name: `main`.
2. How work lands: pull requests that must pass CI.
3. CI: split by platform.
4. Releases: tags now, a CI build later.
5. Poisoned lock: exit.
6. Machine trust: say it plainly.
7. Plans index: a check.
8. Which Node to pin. Not answered, so: `engines.node` is the floor the dependencies need
   (react-router 8 asks for 22.22 or later), and `.node-version` (26, the current LTS) is what CI
   and a new clone use. The Windows PC only has to be at or above the floor.
9. Is the Debian server's database the only Director database? Collapsing the migrations depends on
   it. Answered 2026-11-28: yes (plans/collapse-migrations.md).
10. Tag the 17 past deploys too: yes.

## Progress

- 2026-11-25: drafted from a fresh clone on macOS and four read-only reviews. The macOS build fix
  it depends on is 418684b, on branch `macos-openpty`, not merged.
- 2026-11-25: approved with every pick as written. Question 8 settled as above; question 9 waits,
  since only Next plans need it.
- 2026-11-25, on branch `repo-cleanup` (not pushed):
  - **Step 2:** rust-toolchain.toml (1.98.1), `.node-version` (26), `engines.node` (>=22.22.0);
    release-linux.ps1 reads the version from rust-toolchain.toml.
  - **Step 3:** two workflows rather than one: `ci.yml` (Ubuntu, `pnpm check`, every pull request
    and push to `main`) and `machine.yml` (macOS and Windows, clippy and tests for
    director-machine, on pull requests that touch it, weekly and by hand). Weekly, not nightly:
    a nightly macOS run alone would use more than the free plan's monthly minutes, since macOS
    minutes count ten times over. Nothing on GitHub yet, so neither has run.
  - **Step 4:** 8 rows added and 2 corrected in plans/README.md; `scripts/check-plans.mjs` runs
    first in `pnpm check`; AGENTS.md, README.md:63-64 and docs/machines.md (pick 6, plus the
    lines for step 8) fixed. docs/machine-isolation.md didn't lean on the shell switch, so it is
    unchanged. `.claude/worktrees/` is ignored, since release-linux.ps1 now refuses untracked
    files.
  - **Step 5, local half:** `pnpm install --frozen-lockfile` and the untracked-file refusal in
    release-linux.ps1, which now prints the `gh release create` line; hosting.md says to run it
    after a healthy deploy; upgrade.sh's rollback links the files aside.
    The log names 41 builds: 17 in "deployed as" commit subjects, 9 more that plans call
    deployed, and 15 test builds that stay untagged.
  - **Step 1, with your OK:** 418684b pushed to `direct-providers` as a fast-forward, then the
    branch renamed to `main` on GitHub, which made it the default; it is still the only branch.
    This Mac's clone ran the four commands. The Windows PC and the self-fix loop's clone still
    need them.
  - **Step 5's tags, with your OK:** the 26 deployed builds are tagged `director-0.1.0-<commit>`
    on their commits and pushed. The 15 test builds aren't tagged.
  - **The ruleset isn't made.** On GitHub Free a private repo's rulesets aren't enforced, so CI
    shows on each pull request without blocking a merge (pick 2).
  - **Step 6:** `crates/directord/src/poison.rs`'s `exit_on_poison` logs and exits with 70 at
    the database lock (db.rs) and the chat turns (chat.rs), and at seven more locks every request
    shares: the key store, the sign-in throttle, the slots, the passkeys, the public limit and the
    relay. Caches that only feed one page (arena, pricing, a machine's model list) still panic in
    their request. A test poisons an in-memory database in a child process and sees it exit 70.
  - **Step 7:** Ctrl+C already stopped everything the program started; SIGTERM and SIGHUP killed
    it before any of that ran. `link/shutdown.rs` now listens for all three (and Windows' console
    close and shutdown) from the start, and the three waits in link.rs take its notice, so a
    signal between two waits isn't missed. A test runs a background command with a child, sends
    SIGTERM, and finds the child gone. It fails without the listener.
  - **Step 8:** the service's PATH (service.rs) and the `/proc`, `/sys` and `/dev` refusal
    (fs_scope.rs, folders.rs, through which every share is resolved). The Linux-only tests run
    only on Linux, so CI is their first run.
- 2026-11-25: pull request #3 passed CI on Ubuntu, macOS and Windows, the Linux-only tests
  included, and was merged with your OK (8ad01ef).
- 2026-11-25, step 9 on this Mac, on branch `terminal-session-kill`:
  - **How it ran:** a local server with its own data folder; the machine joined it as `e2e-mac`
    (`--no-lock`), with `harness add claude`, then `install`. This Mac has no model or API key,
    so a scripted OpenAI-compatible server on localhost (`DIRECTOR_OLLAMA_URL`) made the
    agent's tool calls. With no OpenRouter key the sentinel asks about each, so each was approved
    through the API.
  - **PATH:** the plist holds the install shell's PATH in place of launchd's
    `/usr/bin:/bin:/usr/sbin:/sbin`. A `shell_run` through the service found `claude`
    (`~/.local/bin`), `node` (`/opt/homebrew/bin`) and `python3`. This Mac has no Homebrew
    Python, so the kernel ran `/usr/bin/python3` (Xcode's 3.9.6); the Homebrew half of the check
    couldn't run here.
  - **Claude Code:** a worker hired on the machine (haiku) answered in about 2 s.
  - **Stopping:** `launchctl bootout` ended the program, the Python kernel and a `sleep` it
    started, the terminal's zsh and a `shell_start` job. A `sleep 600 &` typed in the terminal
    outlived them all: zsh's job control gives each job a process group of its own, and a
    terminal was killed by its shell's group. Every way a terminal ends had that gap, not only a
    stop. Windows' Job Object takes the whole tree, so it didn't.
  - **Fixed:** on Unix a terminal is now killed by its session (`Tree::kill_session` in
    process.rs: the shell's group, then every process whose session is the shell's, listed from
    `/proc` on Linux and `proc_listallpids` on macOS). A pty.rs test starts a background job in
    a job-control shell and sees it end with the terminal; it fails without the fix. Run again
    with the fix, `bootout` left nothing running. A program that starts a session of its own
    (`setsid`) still outlives its terminal.
