# Machines that update themselves

Status: **approved 2026-11-19 (UTC) as written; built, pushed and deployed the same day (see
Progress); TOWER and fedora updated by hand to it, so both update from the Machines page now.**

## Goal

After a deploy, you update every machine from Settings → Machines with one click, without
logging in to any of them. Each machine's row says whether it runs the server's build. **Update**
replaces the program on that machine and restarts it in place, whether it runs under systemd,
launchd, a Startup shortcut or a terminal tab. **Update all** does them one at a time and stops at
the first that doesn't come back.

Why now: every build since wake timers has left a machine behind (fedora still runs a program
from before them), and a harness that evolves has to reach its machines without a person going
to each one. machine-downloads.md left this out on purpose: "telling a machine its program is
older than the server's … and updating itself".

## What happens now

- **No version anywhere.** `director-machine` has no version command (`--version` prints the
  usage). Every build is `0.1.0`; releases differ only by name (`director-0.1.0-<commit>`). The
  link's `Hello` carries models, shares and lock, nothing about the program.
- **Updating is by hand on each computer:** download from the Machines page (a login, or a live
  join code, `machines.rs` `download`), replace the file, restart. On director.subash.us a join
  code needs a passkey on the account (`new_join_code`).
- **The shell can already do it** where the shell is on and the machine unlocked: the program is
  the user's own file. That's how fedora is being updated today, through a chat. Steps it needed
  that a self-update can do better:
  - `systemctl --user` fails from the shell, which passes only `PATH`, `HOME` and a few other
    variables (`shell.rs` `ALLOWED_VARS`), so `XDG_RUNTIME_DIR` was set by hand.
  - Stopping the service kills the shell that asked, so the restart had to be scheduled outside
    it (`systemd-run --on-active`).
  - A program started by hand (a terminal, tmux, TOWER's tab) wouldn't come back at all.
- **What stops on a restart:** shells, background jobs (reported "lost"), harness runs, Python
  kernels and terminals, all held by the program (`protocol::Shared`).
- **What stays out of reach on purpose:** an isolated machine's program and config belong to an
  administrator (docs/machine-isolation.md: "The program itself | Its shell can replace it | Only
  an administrator can"). A shell that's off or a locked machine also keeps the program out of the
  server's reach (machine-trust.md).

## Assumptions and open questions (my pick first)

1. **When does a machine update?**
   - *Pick:* when you click Update or Update all. After a deploy each row shows the program is
     out of date.
   - *Else:* automatically, for idle machines, after each deploy. That's a server setting I'd add
     once the button has worked for a few deploys.
2. **Which machines may the server update?**
   - *Pick:* only those where the server could already replace the program through the shell:
     shell on, unlocked, and the program writable by the user it runs as. That gives the server
     no power it doesn't have today. Isolated installs, shell-off machines and locked machines
     refuse, saying how to update at the computer (locked: Unlock first).
   - *Else:* signed releases. A signing key lives on the PC that builds releases, and its public
     key is compiled into the program, so a machine trusts the build rather than the server. That
     would let shell-off machines update too, and a compromised server couldn't push its own
     program. It means a key to guard and a release step, so it gets its own plan if you want it.
3. **What if work is running there?**
   - *Pick:* the machine answers what an update would stop ("1 job, 2 terminals"), and the page
     asks "Update anyway?".
   - *Else:* wait until it's idle, then update by itself.
4. **What is "the server's build"?** The SHA-256 of the file the server offers for the machine's
   OS and architecture. The machine hashes its own file at startup.
   - So "differs" can't tell older from newer. The server is the source of truth, and Update
     installs its build. After a rollback of the server, machines show "differs" and Update takes
     them back too.
   - *Else:* a build id compiled in (the commit). That needs build plumbing, and still has to
     match the file the server offers.
5. **The first update of each machine is by hand.** No program out there has Update yet. So after
   this ships, fedora and TOWER need one more by-hand update to the first self-updating build.
   Today's chat-driven update of fedora still gets it the terminal, Python and workers now.

## Options for getting the program to the machine

| | How | For | Against | |
|---|---|---|---|---|
| **A. The machine downloads it** | `Op::Update` over the link names the SHA-256. The machine fetches its build over HTTPS with its own token, checks the hash, swaps the file and restarts | Reuses the file serving that downloads already have. 16 MB never goes through the link's message path | One more route (token-only, like the link) | **Pick** |
| B. The server sends it over the link | Binary messages to the machine | No new route | The server→machine direction carries only text today. A 16 MB message sits in memory on both ends, and the link stays busy with it | No |
| C. A separate updater program | A small launcher that swaps and restarts the real one | Swapping is easier from outside | A second program to build, ship, install and update | No |

**Restarting:** on Linux and macOS the program `exec`s the new file. It keeps its process id, so
systemd, launchd, a terminal or tmux all keep it, with no unit change. Windows has no `exec`: there
it starts the new file with the same arguments, console and environment, then exits. A Startup
shortcut's window and a Terminal tab keep running the new one. In a tab, the prompt comes back
while the new program keeps printing there.

**Swapping the file:**
- **Linux and macOS:** copy the program to `<exe>.old`, then rename `<exe>.new` over it. A rename
  over a running program is allowed there (writing into one isn't), and the path is never missing.
- **Windows:** a running exe can't be replaced but can be renamed. So the program is renamed to
  `<exe>.old`, then `<exe>.new` is renamed into place. If the second rename fails, `.old` is
  renamed back.
- **Both:** the renames go through `file_tools::rename_durably` (made `pub(crate)`), which
  `write_file` and `edit_file` already use. `.old` stays as the by-hand rollback, and the next
  update replaces it.

## Interfaces

**director-machine** (`protocol.rs`):

```rust
/// The program a machine runs, read from its own file once at startup.
pub struct Build {
    /// `std::env::consts::OS`-`ARCH`: "linux-x86_64", "windows-x86_64", "macos-aarch64", ...
    pub target: String,
    /// The SHA-256 of its file, 64 lowercase hex digits.
    pub sha256: String,
}

FromMachine::Hello {
    // ...as now, plus:
    /// `None` from a program too old to say: it can't update itself.
    #[serde(default)]
    build: Option<Build>,
}

/// Replace this program with the server's build for its target, whose SHA-256 is `sha256`, and
/// restart. `force`: even if something is running. Answered `Updated`, `Busy`, `NeedsUnlock` or
/// `Refused(why)`. An older machine refuses it as a request it can't read.
Op::Update { sha256: String, force: bool }

/// The new program is in place; this one now stops as on Ctrl+C and starts it.
Answer::Updated
/// What an update would stop, when `force` wasn't given and any of it is running.
Answer::Busy(Running)

pub struct Running { pub shells: u32, pub jobs: u32, pub harnesses: u32, pub kernels: u32, pub terminals: u32 }
```

- `serve` refuses `Op::Update`, so "This computer" never replaces `directord`. The program takes
  it in `serve_link`'s read loop, before `serve`, where it already takes model calls and harness
  runs.
- **New module `update.rs`.** It holds the decisions in pure functions and the effects at the
  edges:
  - `this_build(exe) -> io::Result<Build>`
  - `running(&Shared) -> Running`
  - `install(client, origin, token, exe, &Build) -> Result<(), String>`: download, hash, the
    `version` check, swap
  - `restart(exe) -> io::Error`: `exec`, which returns only on failure; on Windows, start the new
    program and exit
- **The gate,** in this order:
  1. Shell off: refused, with the `SHELL_OFF` wording plus "update it at the computer".
  2. Locked: `NeedsUnlock`.
  3. Busy and no `force`: `Busy`.
  4. Program folder not writable: refused, naming the path: "only an administrator can replace
     the program here".
- **`install`, step by step:**
  - Write `<exe>.new` beside the program, so the rename stays on one filesystem. Hash it as it's
    written, capped at the link's `MAX_BODY_BYTES` (64 MB), with a 4-minute timeout. Then fsync
    it, and set mode 0755 on Unix.
  - Refuse on a hash mismatch and remove `.new`.
  - Run `<exe>.new version` with a 10 s limit. It must exit 0 and print the same target and
    hash. That catches a file the OS won't run (Windows Smart App Control, a wrong architecture)
    before anything is swapped.
- **The order of events:**
  1. The reply `Updated` is written first.
  2. The link loop ends as on Ctrl+C (`Ended::Restart`).
  3. `serve_server` stops shells, jobs, MCP calls and MCP servers, as it does today.
  4. For a restart it also ends harness runs, kernels and terminals (`cancel_all` / `end_all`,
     as a new lock does). On an ordinary exit, closing their pipes and pseudo-consoles ends them.
     `exec` keeps the process and its children, so a kernel left running would outlive the
     program that knew about it.
  5. `run` calls `restart` last.
- **New command `director-machine version`.** It prints `director-machine 0.1.0 <target>
  <sha256>`.
- **Dependencies:** `sha2 =0.10.9` moves from optional to a normal dependency. It's already in
  the build, at that version, for `directord`.

**directord** (`machines.rs`):

```rust
/// How a machine's program compares with the build this server offers for its target.
pub enum Program {
    Same,
    Differs,
    /// Its program doesn't say: update it by hand once.
    TooOld,
    /// This server offers no build for its target (macOS, or a server without downloads).
    NoBuild,
}

// Machine gains:
/// `None` while it's offline.
pub program: Option<Program>,

/// Pure: what `program` shows.
fn program_of(build: Option<&Build>, offered: &[(DownloadTarget, PathBuf, String)]) -> Program
```

- **`with_downloads` hashes each build once** and keeps the hash beside its path. A release's
  files don't change while it runs, so the hashes never go stale. Step 2 measures what that adds
  to startup on the box. If it's over 50 ms, it moves off the path before the daemon binds.
- **The relay keeps each link's `Build`** from its hello, as it keeps shares and lock.
- **`POST /api/machines/:id/update`** takes a login and a body `{ "force": bool }`. The handler
  checks that the machine is the caller's (`find`), as the lock routes do. Answers:
  - 202 when the machine answered `Updated`;
  - 409 with `Running` when it's busy;
  - 400 with why when it refused, was locked, or the server has no build for its target;
  - 404 when the machine isn't the caller's;
  - 503 while it's offline;
  - 504 when it doesn't answer within 5 minutes (the download plus the check).

  Each update logs `machine updating machine_id from to`.
- **`GET /api/machine/download/{target}`** takes the machine's token, as `/api/machine/link`
  does: it's public, checked by a SHA-256 alone, and not counted by `public_limit`. That limit
  (10 a minute per address) is for sign-ins, joins and anonymous downloads, and machines behind
  one router shouldn't share it with them. It answers the file, 401 or 404. A login or join code
  doesn't open it; those keep using `/api/machines/download/{target}`.

**Web** (`machine-settings.tsx`):
- **Each row** shows "Up to date", **Update**, or "Update by hand once" for `TooOld`. `NoBuild`
  shows nothing.
- **Busy:** the page asks "Stops 1 job, 2 terminals. Update anyway?" and sends `force`.
- **While updating,** the row shows "Updating…" until the list (which already reloads every 5 s)
  shows the machine back online with `Same`, or 60 s pass ("Didn't come back").
- **Update all** shows when two or more differ. It runs the same steps one machine at a time and
  stops at the first that doesn't come back.

## Tests

The rule is that each test must fail when its change is reverted.

- **director-machine units:**
  - The gate's order: shell off, locked, busy, unwritable.
  - `install` in a temp folder:
    - it puts the new bytes in place and the old ones in `.old`;
    - a hash mismatch leaves the program untouched and no `.new`;
    - a file that fails `version` leaves the program untouched;
    - a second update replaces `.old`.
  - `this_build`: its hash matches `sha2` over the file.
  - `version` prints its target and hash.
- **Protocol compatibility:**
  - A hello without `build` parses as `None`.
  - An older machine answers `Op::Update` with "can't read that request" (the existing
    unknown-op test pattern).
- **directord units:**
  - `program_of`, over every case.
  - The update route: someone else's machine gives 404; offline gives 503; no build gives 400;
    busy gives 409 with the counts.
  - The machine download route: the right token gives the bytes; a wrong token gives 401; a login
    alone gives 401; and it isn't counted by the public limit.
- **End to end, free, before any deploy:**
  - **Linux,** in the `rust:1.98-trixie` container:
    - Set up a QA `directord` whose `downloads/` holds build B. B is build A with 16 bytes
      appended, so it still runs but its hash differs.
    - With a machine running A by hand, Update moves it to B. The process id stays the same, the
      link reopens with B's hash, and `.old` is A.
    - The same under systemd as PID 1 (the restart-gap image): the unit stays active with the
      same main PID.
  - **Windows, on TOWER:**
    - A QA daemon on 7787 and a scratch machine (`DIRECTOR_MACHINE_CONFIG`) running A.exe from a
      scratch folder.
    - Update from the page in the built-in browser. The new process runs B and relinks, and
      `version` shows B.
  - **Busy:** a `shell_start` job (`sleep 60`) makes Update answer 409 with one job. Update anyway
    stops it, and the chat reports the job lost.
  - **Refusals:** the shell off, a locked machine, and a read-only program folder each refuse
    with their text.
- **The real check, each with your OK:**
  - Deploy, then update fedora and TOWER by hand one last time.
  - At the next deploy, use Update all from the page and watch both come back on the new build.

## Steps

Each step leaves `pnpm check` and the tests green.

1. **director-machine: `Build` and `version`.** It hashes itself at startup; `sha2` becomes a
   normal dependency. (Behavior: a new command.)
2. **Hello carries `build`; `directord` reads it.** The server hashes its downloads and fills
   `Machine.program`, and the row shows "Up to date" or "Update by hand once". An older server
   ignores the new field, and an older machine sends none. (The new field is read before anything
   depends on it.)
3. **directord: `GET /api/machine/download/{target}`** on the machine's token.
4. **director-machine: `Op::Update`** (`update.rs`): the gate, `Busy`, `install`, then stopping
   and `restart`.
5. **directord and the web: `POST /api/machines/:id/update`,** Update, Update all, and the busy
   prompt.
6. **Docs.**
   - README: updating a machine, and that an isolated one updates as an administrator.
   - docs/machine-isolation.md's table: Update is refused there.
7. **The end-to-end runs above.** Then push and deploy, each with your OK.

## Risks

- **A bad build reaches every machine.** If a build starts but can't link, the machines it
  reached need a by-hand fix (`mv <exe>.old <exe>`, then restart). Update all goes one at a time
  and stops at the first machine that doesn't come back, so a bad build strands one machine, not
  ten.
- **`exec` fails after the `version` check passed.** The program exits with the error. A service
  manager starts it again from the new file (which ran in the check); a terminal is left stopped.
  This is rare, and the log says so.
- **Running work stops:** shells, jobs, kernels and terminals. The busy prompt names them first.
- **Going back to an older build drops config fields it doesn't know.** Every build since
  3b16de0 knows the lock, so a server rollback doesn't drop it.
- **Trust:** Update needs everything a shell already needs (shell on, unlocked, the program
  writable by its user), so it adds no reach. A server that's compromised while you have a machine
  unlocked could already replace the program through the shell; signed releases (open question 2)
  are what would close that.
- **Not covered:** macOS (no build is offered, so it shows nothing) and Linux on ARM (the same).

## Rollback and observable changes

- **Rollback:** revert the commits.
  - The routes go, and the page loses the column.
  - Machines on the new build keep working with an older server: the server ignores the extra
    hello field, and `Op::Update` never comes.
  - On a machine, `<exe>.old` is the previous program.
- **Observable changes:**
  - a new `director-machine version` command;
  - `build` in the hello;
  - `Machine.program` in `GET /api/machines`;
  - two new routes;
  - the Machines page's Update column, with Update all;
  - log lines on both sides;
  - a `.old` file beside each updated program;
  - a little more work at startup (measured in step 2).

## Not in this plan

- Signed releases (open question 2).
- Automatic updates without a click (open question 1).
- Telling the model about updates, or letting a chat update machines.
- Builds for macOS or Linux on ARM.

## Progress

Built 2026-11-19 (UTC) on direct-providers, pushed (908a60b..0a1382d) and deployed (below):

| Step | Commit |
|---|---|
| Plan | 59793c2 |
| 1. `Build`, `version`, sha2 optimized in dev builds | eda219d |
| 2. (refactor) `Started` gathers what `run` starts with | 010dc7c |
| 2. Hello's `build`, `Machine.program`, the row's label | b4e1b93 |
| 3. (refactor) `serve_download` | 1ca8f22 |
| 3. `GET /api/machine/download/{target}` | 5bc0ea3 |
| 4. `Op::Update`: gate, install, restart | 892ddb2 |
| 5. `POST /api/machines/:id/update`, Update, Update all | 4cba752 |
| 6. Docs | ddfe81d |

**Checks:** fmt, clippy (Windows, and director-machine on Linux), 142 + 17 + 1 director-machine
tests (Windows; Linux 141 + 18 + 2, the read-only folder case as a plain user), 843 directord
tests, every web check and the web build.

**End to end, free:**
- **Windows** (`scratchpad/e2e-update.mjs`, QA daemon on 7787, fake-wake on 11538): the row says
  differs; shell off → 400 saying so; a 60 s background job → 409 "qa-update-1 would stop 1
  background job"; force → 202, back on B 1.3 s later as a new process, the file B, `.old` A,
  `version` B; the job's end reaches its chat as lost. Then in the built-in browser, two machines
  out of date: Update all showed "Updating…" on the first with the second's button disabled, and
  both read "Up to date" within 4 s; both files are C, each with a `.old`.
- **Linux** (`scratchpad/e2e-update-linux.py` in the restart-gap image, systemd as PID 1): one
  machine by hand and one as a unit with Restart=on-failure each came back on B in about 1.3 s
  in the same process (157, 159), the file B and mode 755, `.old` A; the unit kept its main PID,
  stayed active, NRestarts 0.
- **Hashing the downloads at startup:** 185 ms for a 175 MB debug build on Linux, so about 27 ms
  for a release's two (about 26 MB); the deploy's `hashed_ms` gives the box's figure. On Windows a
  file written moments before took up to 1.1 s, which is Defender scanning a new executable; the
  same file hashes in about 35 ms after.

**Departures from the plan:**
- **The download cap is 256 MB, not 64 MB,** and the download goes to `<exe>.new` as it arrives
  instead of into memory. A Linux debug build is 169 MB with its debug info (a release about
  10 MB), and the 64 MB came from the link's message limit, which has nothing to do with it.
- **409 says what it would stop as text** ("1 background job, 2 terminals"), which the page puts
  in its prompt, rather than the `Running` counts: the page's `api()` keeps only the message.
- **Locked answers 423,** as the lock routes do, not 400.
- **`program_of` takes the machine's OS too:** a program too old to say its build is `too_old`
  only where this server offers a build for its OS, and `no_build` otherwise (a Mac).
- **Ctrl+C now ends harnesses, kernels and terminals too** (`stop_running`), not only a restart:
  a running cell or terminal wait held Ctrl+C until it ended.
- **`api()` takes a timeout:** an update can take longer than the page's usual 45 s.
- **An update that finishes after its link dropped still restarts** (`Updating`), so a machine
  never runs an old program over a new file.

**Not verified:** a locked machine and a read-only folder on Windows end to end (the route test
covers 423, the gate's unit test the order, and the Linux test the read-only folder); macOS.

**Found:** a machine with a lock comes back locked after an update, as after any restart; the
README says so.

**Deployed** 2026-11-19 04:09:23 UTC as director-0.1.0-0a1382d2ef by `upgrade.sh` (snapshot
pre-upgrade-20261119T040923Z.db; rollback: `upgrade.sh` with director-0.1.0-56e307b441, no
migrations in between). On the socket the new daemon listened 0.25 s after the old one stopped;
no 5xx since. `hashed_ms=22` for the two downloads (11.8 MB Windows, 16.2 MB Linux). TOWER
(machine 2) and fedora (machine 3) relinked within 1.7 s, neither hello carrying a build, and
`/api/machines` reports both online and `too_old`. Publicly, the page and health answer 200 and
`/api/machine/download/{target}` 401 without a token, for an unknown target too.

**TOWER updated by hand** 2026-11-19 04:12 UTC: the running program renamed to
`director-machine.exe.old` (ea5910be…), the release's Windows build copied in (c34e1fe2…, its
`version` line matching), then Ctrl+C in its Terminal tab and `run` again in a new one. Offline
9 s; it relinked with `build` set, and `/api/machines` reports it `same`.

**fedora updated by hand** 2026-11-19 04:30 UTC, through a Director chat using fedora's shell. The
message finds the running program through `$PPID`, downloads with the machine's own token from
`/api/machine/download/linux-x86_64`, checks the SHA-256 and `version`, keeps `.old` and
restarts. It was first run in the restart-gap image against a stand-in machine with the release's
real Linux build: 28 checks covering a systemd user unit, a program started by hand, and a unit
under another name, which step 1 refuses. The box logged "machine downloading its update" at
04:30:27, then the link closed at 04:30:46.008 and relinked at 04:30:46.602 with `build`
000a8772…, so fedora was offline 0.6 s. `/api/machines` reports both machines online and `same`.
Which restart line step 1 printed wasn't seen here. The 0.6 s gap fits the systemd unit; the
detached restart waits at least 2 s. An earlier attempt in that chat left a spare download in
fedora's `~/dev` that nothing uses.

**Next:** from the next deploy on, Update all on the Machines page. No machine needs a by-hand
update.
