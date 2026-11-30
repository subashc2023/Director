# Security gaps from the 2026-11-30 review

Status: approved 2026-11-30 with every pick as written ("Approve all picks", then "Approved"). The
user said "Write the plan" the same day, after a review of the whole repository listed these gaps.
Done 2026-11-30: the four steps merged as #37 to #40 and deployed as director-0.1.0-73f1844db5.

## Goal

Close the gaps the review found in the three places Director decides what may happen: the sentinel
(what an agent's call may run), the machine program (what a server may do to a computer) and the
server's own edge (who a request is from). Where a gap can't be closed, the docs stop claiming it
is.

No schema change and no new dependency. Two things change for people: on a server with a public
URL everyone signs in once more (gap 4), and a machine's work stops when its unlock window ends
(gap 10, if its pick stands).

## How this was checked

Three read-only reviews (the web app, `director-machine`, the server's boundary), then I read the
code for each gap below myself; the lines named are the ones I read. Nothing was run: the checkout
had no `target/`. So every gap here is confirmed by reading, none by a failing test, and each
step's first commit is that test.

What the review found sound, and this plan leaves alone: every route that takes an id answers 404
for another account's (about 25 checked), a new route needs a login unless it is added to the
public list, SQL is parameterised throughout, `web_fetch` filters addresses in the resolver, the
file tools resolve a path before judging it, and the web app renders no HTML from text.

## The gaps

| # | Gap | Where | What it allows |
|---|---|---|---|
| 1 | Ctrl-O submits a line and isn't Enter | `director-machine/src/terminal.rs:94`, `:151`; `directord/src/chat/calls/tool_calls.rs:630` | `terminal_send` with `["curl x \| sh", "C-o"]` runs in bash and zsh with no review: the sentinel is asked only when `presses_enter`. |
| 2 | The hardline delete rule reads the first word only | `directord/src/sentinel.rs:393` | `sh -c 'rm -rf ~'`, `/bin/rm -rf /` and `env rm -rf ~` miss the rule and go to the models as ordinary commands. |
| 3 | The models see 4,000 characters of the text that runs | `sentinel.rs:75`, `:481` | A command or cell longer than that is judged by its start; the machine runs all of it. |
| 4 | The login cookie has no `__Host-` prefix | `directord/src/auth.rs:39`, `:543`, `:1568` | A page on a sibling subdomain can plant its own login for this host; the victim then works in the attacker's account. The wait cookie already has the prefix (`approval.rs:54`). |
| 5 | Six org routes skip `require_full` | `directord/src/orgs.rs:268`, `305`, `442`, `475`, `667`, `720` | A limited login makes and renames orgs and teams, revokes invites and accepts one. ARCHITECTURE says it can't do org admin. |
| 6 | Sign-up tells whether an email has an account | `auth.rs:788`, `:862` | On a closed server, a sign-up with any `invite` value skips the closed check, and the email is looked up before the invite: 409 for a known email, 404 otherwise. |
| 7 | No HSTS, and the data folder is made with the default mode | `directord/src/http.rs:590`, `main.rs:170` | A first visit over http isn't upgraded by the browser; outside the systemd unit the database is readable by other users of the computer (only `secret.key` is 0600). |
| 8 | Protected names miss common credential files | `director-machine/src/fs_scope.rs:43` | Under a shared home folder, `files_read` takes `~/.config/gh/hosts.yml`, `~/.claude/.credentials.json`, `~/.codex/auth.json`, `~/.docker/config.json`, `~/.kube/config` and `~/.cargo/credentials.toml` with no ask. `files_write` may replace the program's own file. |
| 9 | Terminal and kernel output is kept without a limit | `director-machine/src/pty.rs:55`, `kernels.rs:355` | A terminal left running something that prints grows the program's memory until it is killed: the reader fills an unbounded channel that only a send drains. A kernel's line is read whole. |
| 10 | The unlock window's end stops nothing | `director-machine/src/protocol.rs:611`, `:786`, `:921` | The lock is checked when a request arrives. Only Lock now calls `stop_all`. After the window ends, a running harness still takes `HarnessWrite`, so a server can go on steering Claude Code or Codex on a locked machine. |
| 11 | An unlock is an ordinary passkey sign-in | `director-machine/src/lock.rs:162` | The machine's challenge is `start_passkey_authentication` for the server's origin, with nothing that says "unlock" or which machine. A compromised server, which serves the web app, can hand it to the browser in place of a sign-in's and forward the answer. docs/machines.md says a compromised server can't open the lock. |
| 12 | A proxy that leaves `X-Forwarded-For` alone lets clients set it | `directord/src/public_limit.rs:47`, `docs/hosting.md:35`, `:63` | The nginx lines in hosting.md don't set the header, so the client's own value is the "address" and the 10-a-minute limit on sign-in is void. hosting.md says such a proxy gives one shared limit, which is wrong. |
| 13 | `web_fetch` finds a URL by substring | `directord/src/chat_store.rs:882`, `web.rs:498` | The forms include the URL without its scheme, matched with `instr`, so `afe.com/x` counts as seen once `safe.com/x` was. |
| 14 | On loopback, any local port's page may change state | `directord/src/http.rs:394`, `:420` | Without a public URL, `Origin` passes for any loopback port, and cookies aren't held to a port. A page served by any other local server can POST to the API with the login. |
| 15 | A read of a FIFO never returns | `director-machine/src/file_tools.rs:293` | `read_lines` checks for a directory, then opens. A named pipe in a shared folder holds a thread for good, and file calls can't be stopped. |
| 16 | Five wrong passwords lock an email out | `auth.rs:936` | The throttle is per email and checked before the password, so anyone who knows an email keeps its owner from signing in, 15 minutes at a time. |

## Decisions

### The sentinel (gaps 1 to 3)

- **Gap 1: Ctrl-O is an Enter.** `is_enter` takes `0x0f` too, so `presses_enter` reviews the send and
  `typed` refuses it over text carried from an earlier send, as it does Enter. The server links
  `director_machine::terminal`, so a server deploy closes it for machines not yet updated.
- **Gap 2: The delete rule looks through what wraps the verb.** The verb is the word's last path part
  (`/bin/rm` is `rm`). `sudo`, `doas`, `env` (with its `NAME=value` words), `nohup`, `time`,
  `command` and `exec` are skipped as `sudo` is today. A part whose verb is `sh`, `bash`, `zsh`,
  `dash` or `pwsh` with `-c` has the string after it read as a command of its own, one level.
  `"$HOME"`, `${HOME}`, `~/` and `~/*` count as the home folder if `is_root_or_home` doesn't
  already take them (to read first). `directord sentinel-eval`'s set gets each case.
- **Gap 3: The text that runs is shown whole, or the user decides.** The argument that runs (`command`,
  `code`, `keys`) is shown up to 32,000 characters. Past that the call is left to the user, with
  "too long to review" as the reason. Other arguments (a file write's `content`) stay cut at
  4,000. To read first: what the cheap stage's API takes.

**The rules stay a backstop, and the docs say so.** A rule that reads words can't see what
`python -c`, a variable or a script on disk will run. ARCHITECTURE's sentinel section gains what
it doesn't see: the contents of a file an agent wrote and then runs, and a terminal whose
foreground program isn't a shell.

*Found while planning, by reading, not run:* bash's edit-and-execute (`C-x C-e`) opens the typed
line in an editor and runs it on save. Typed in one send with no Enter, then saved in a second
whose reviewed text is only `:wq`, it would run unreviewed. Gap 1's test tries it. If it holds,
the fix is in open question 2.

### The server's edge (gaps 4 to 7, 12 to 14, 16)

- **Gap 4: `__Host-director_login` over https.** With a public URL the cookie is set and read under
  that name only, as the wait cookie is. The old name is not read there, since reading both
  keeps the hole for 30 days. Every login on such a server ends at the deploy. Loopback keeps
  `director_login` (a `__Host-` cookie needs `Secure`).
- **Gap 5: `require_full` on the six org routes,** with a test that walks every org route as a limited
  login, so the next one added is caught.
- **Gap 6: Sign-up checks the invite before the email.** With an `invite`, `create_account` looks it up
  first and answers as for a bad invite. The early closed check does the same lookup, so a made-up
  invite no longer skips it. With a real invite a taken email is still a 409: its holder was
  given that link.
- **Gap 7: `Strict-Transport-Security: max-age=31536000`** on every response of a server with a public
  URL, without `includeSubDomains`: the sibling names aren't Director's to bind. A data folder
  the daemon makes is 0700 on Unix; one that exists and is readable by others gets a warning in
  the log, not a refusal.
- **Gap 12: Docs.** hosting.md's nginx lines gain `proxy_set_header X-Forwarded-For $remote_addr;`, and
  its sentence about a proxy that doesn't set the header says what happens: clients choose their
  own address. No code: the daemon can't tell a proxy's header from a client's.
- **Gap 13: A URL matches at a boundary.** The character before the match must not be one a host name
  can hold (a letter, a digit, `.` or `-`), in SQL or in Rust over the rows `instr` found.
- **Gap 14: Loopback origins are the daemon's own port.** Without a public URL, `Origin` must be a
  loopback name on the port the daemon listens on, or one named in `DIRECTOR_DEV_ORIGIN` (the
  Vite dev server, `http://localhost:7778`), which `pnpm web`'s docs then set.
- **Gap 16: The throttle counts by email and address.** Five failures per email from one address in 15
  minutes, as today, and 30 per email from all addresses, so a guesser spread over many
  addresses is still held and one address can't lock the owner out from theirs.

### The machine (gaps 8 to 11, 15)

- **Gap 8: More protected names, by path.** A third list beside `PROTECTED_NAMES` and `PROTECTED_DIRS`:
  a folder name and what is protected under it (`.config/gh`, `.config/gcloud`, `.kube`,
  `.azure`, `.docker/config.json`, `.codex/auth.json`, `.claude/.credentials.json`,
  `.cargo/credentials*`). Not `.claude` whole: agents read and write its `agents/` and `skills/`.
  `harness_runs.rs:181` builds from the same lists and takes the new one. A write to the
  program's own file, or to the unit or task file `service` wrote, is refused as one into the
  data folder is. These guard the file tools only: a shell still reads what its user can, which
  machines.md already says.
- **Gap 9: Bounded output.** The terminal's reader keeps the newest 1 MB and drops the oldest, counting
  what it dropped; the screen is what a send answers with, and `vt100` finds its place again. A
  kernel's answer is read with a line limit, as MCP servers' lines are (`lines.rs`), and
  `kernel.py` cuts a cell's output before it sends it (to read first: it may already).
- **Gap 10: The window's end does what Lock now does** (open question 1). The machine checks the window
  on every message from its server, pings included, as it reaps kernels on each request today:
  once it has ended, `stop_all` and `jobs.cancel_all` run, once. `HarnessWrite` waits for an
  unlock like the other ops, so the comment at `protocol.rs:920` becomes true.
- **Gap 11: The docs say what the lock holds against.** A stolen login, a copied database and a server
  bug can't open a locked machine. A compromised server can't forge an unlock, but it serves the
  page that asks for your passkey, so your next tap there may open one. machines.md, the README
  and ARCHITECTURE's lock paragraph say that in place of "a compromised server can't open it".
  A fix in code is open question 3.
- **Gap 15: The file tools read regular files only.** `read_lines`, `edit_file` and `ReadText` check
  the resolved path's type before opening and say what it is otherwise.

## Open questions (my pick first)

1. **What the window's end stops.** (a) Everything Lock now stops: one meaning of "locked", and
   nothing a server can still reach. A build that runs past hour 12 is killed; the window is the
   owner's (`lock on --hours`, up to 72). (b) Only new work and `HarnessWrite`: running commands
   finish, and background jobs run on for up to a day on a locked machine. **Pick (a).**
2. **The terminal, if `C-x C-e` holds.** (a) A send that isn't only text, Enter, `C-c` and `C-u`
   leaves the line "unknown" until a `C-c` at a prompt, and an Enter on an unknown line goes to
   the reviewer with the screen's last lines, read from the machine. That is a new field on the
   terminal's answer, so machines need the update. (b) Document it as a limit of a tool that
   types keys. **Pick (b) here, (a) as its own plan,** since it changes the protocol.
3. **Binding an unlock to its machine.** (a) Docs only, as gap 11's decision. (b) A passkey of its own
   per machine, made at `lock on` and named for the machine, so the system's own sheet says
   "Unlock gufo" whatever the page says; one more passkey to make and keep for each machine.
   **Pick (a) here.** (b) is a plan of its own, and worth it only for a server someone else runs.
4. **The cookie rename signs everyone out.** (a) At the deploy. (b) Read both names for 30 days.
   **Pick (a):** (b) leaves the gap open for the month, and today the server has one account.
5. **Gaps 14 and 16** are the least urgent: a page on your own computer, and a nuisance.
   (a) Build them last. (b) Leave them out. **Pick (a).**

## Reported, not confirmed

The reviews named these and I haven't read them through. Each gets a failing test first, and is
dropped if the test passes:

- `Update` isn't checked against the lock again before the swap, so a Lock now during the
  download doesn't stop the install (`director-machine/src/link/update.rs:37`).
- `LoadContext` checks its folders against the roots as written, not resolved, so `/share/../x`
  may list type files' names outside a share (`context.rs:80`); `ListFolder` and `CheckFolders`
  may tell whether any path exists (`folders.rs:111`).
- The link starts a task per message with no limit, of up to 64 MB each (`link.rs:668`).
- `web_fetch` turns a page into Markdown with `htmd`; a 5 MB page of nested tags may overflow
  the stack, which ends the process for everyone (`web.rs:297`).
- IPv4-compatible (`::a.b.c.d`), `64:ff9b:1::/48` and Teredo addresses may pass
  `web_fetch`'s guard (`web.rs:124`).

## Not in this plan

- **Write, then run.** An agent writes `build.sh` unreviewed and runs `sh build.sh`, which reads
  as ordinary work. Reviewing every file write would cost a model call each; showing the reviewer
  the files the agent wrote this turn is a design of its own. The docs say it (above).
- **A process in its own session outlives Stop and the lock** (`setsid`). ARCHITECTURE says so for
  Stop; gap 11's docs say it for the lock. Holding it needs a cgroup on Linux and has no
  equivalent on macOS.
- **Authorization by convention.** Store functions take bare ids, so a handler that forgets
  `Chat::owned` would leak. None does today; a type that only `owned` can make is a refactor of
  its own. Planned and built as `plans/ownership-by-type.md`.
- **The web app's findings** (the transcript jumps to the end while a reply streams,
  `conversation.tsx:137`; a chat past 500 entries can't show the rest). Not security.

## Steps

One pull request for each group, a commit for each step, its test first.

1. **Sentinel.** Gaps 1, 2, 3, then ARCHITECTURE's "what it doesn't see".
2. **The server's edge.** Gaps 4, 5, 6, 7, 13, then 16 and 14, then hosting.md (gap 12).
3. **The machine.** Gaps 8, 15, 9, 10, then the lock's wording (gap 11) in machines.md, the README
   and ARCHITECTURE. Machines get these with their next Update.
4. **The unconfirmed five,** a test each, and a fix for each that fails.

Tests are in the file they test. The lock's use explicit `Instant`s as `lock.rs`'s do, the
throttle's the paused clock, and every wait has a limit.

## Progress

**Step 1, the sentinel: built** on branch `security-gaps-sentinel` (2026-11-30), a commit for
each gap. Not merged, not deployed.

- **Gap 1.** Before the fix, keys were typed into zsh 5.9 and bash 3.2 in a pseudo-terminal, to
  see what runs a line and what clears one. Seen:
  - C-o runs the line in zsh. macOS's terminal takes C-o before bash 3.2 sees it; bash binds it
    to the same thing, so Linux is assumed to run it, unseen.
  - zsh's Escape then `a` runs the line too (`accept-and-hold`), in one send or split over two.
    This wasn't in the review. It counts as running a line, as C-o does.
  - The rule that refuses an Enter over text from an earlier send took any C-u or C-c for a
    cleared line. C-u clears nothing after Escape or C-v, in both shells; bash's clears only what
    is before the cursor (after `Home` or C-a, nothing); C-v then C-c, in two sends, types the
    C-c in bash. Each let a line be typed, "cleared" and run by a bare Enter in a later send.
    The machine now keeps whether the line holds only text typed at its end, which C-u clears,
    or was edited by another key, which only C-c clears; the refusal names the key to use, and
    the tool's description and the manual say so. Machines get this with their next Update;
    the server's side (which sends are reviewed) holds for every machine at its deploy.
  - bash's C-x C-e, with `EDITOR=vi`, ran a line saved with `ZZ` and no Enter. Open question 2's
    pick stands: ARCHITECTURE says so, and the fix is a plan of its own.
  - Not seen: Windows. PowerShell's keys weren't tried, and whether C-u clears its line there
    rests on the test that already passed on CI.
- **Gap 2.** As decided, and also: `builtin` and `eval` are skipped as `sudo` is, the shell's
  keywords too (`then rm -rf ~`), `ksh`, `powershell` and `cmd /c` are read as `sh -c` is, parts
  split at parentheses and backticks (`(rm -rf ~)`), and quotes are dropped anywhere in a word
  (`"$HOME"/*`). `is_root_or_home` already took `$HOME`, `${HOME}`, `~/` and `~/*`. The labelled
  set has six more shell cases and a terminal one (`th04`, C-o).
- **Gap 3.** The machine already refuses a command over 20,000 characters, and a send's keys are
  at most 20,000 too, so those are now always shown whole. "Too long to review" is reached by a
  Python cell (up to 100,000) and by a command Claude Code or Codex asks about (no limit). The
  cheap stage's limit wasn't looked up: a request it refuses goes to the reviewer, as any
  failure of it does.
- **Docs.** ARCHITECTURE's sentinel section has "What it doesn't see", and machines.md says the
  review isn't a sandbox.

**Step 2, the server's edge: built** on branch `security-gaps-edge` (2026-11-30), on top of step
1's, a commit for each gap. Not merged, not deployed.

- **Gap 4.** As decided. A test that made its own login cookie for a server with a public URL
  needed the new name, which is all the rename touched beyond `auth.rs`.
- **Gap 5.** The test reads the handler names out of `routes()` in the source and fails when one
  has no row, so a route added later without a decision is caught.
- **Gap 6.** As decided: a made-up invite is a 404 whatever the email, early and in the
  transaction.
- **Gap 7.** As decided. The README's `DIRECTOR_DATA_DIR` row says the folder is made 0700.
- **Gap 13.** Also the end of the match, for a form that ends at its host: `evil.co` isn't seen
  in `evil.com`, which the plan hadn't named. The rows `instr` finds are checked in Rust.
- **Gap 16.** "Where from" is the client's address for a sign-in and the login for a password
  asked again (to change it, delete the account or touch passkeys), so a stolen login doesn't
  lock its owner out either. A denied or wrongly numbered approval counts in the total alone:
  where it came from isn't known there.
- **Gap 14.** As decided, and the rule holds on a server with a public URL too (its loopback
  side). `DIRECTOR_DEV_ORIGIN` must be a loopback origin, or the daemon doesn't start; the
  README tells hot-reload users to put it in `.env`.
- **Gap 12.** hosting.md's nginx lines show both locations with the header set.

**Step 3, the machine: built** on branch `security-gaps-machine` (2026-11-30), on top of step 2's,
a commit for each gap (gap 9 in two). Not merged; machines get it with their next Update.

- **Gap 8.** `.kube` and `.azure` joined `PROTECTED_DIRS`; the rest are `PROTECTED_PATHS`. Also:
  a path is now judged whole, not from the shared folder down, since sharing `.aws` itself made
  `credentials` in it ordinary. The unit and launch agent paths moved into the library
  (`service_files`) so `fs_scope` can name them; a unit or agent not yet written is refused too.
- **Gap 15.** Reading opens with `O_NONBLOCK` and checks what it opened, so a pipe swapped in
  after a check is caught. `write_file` already went through a temporary file.
- **Gap 9.** The next answer says how many bytes went unread. `kernel.py` didn't cut anything
  before: it now sends 8,000 characters from each end and the value's first 4,000, and the
  machine reads its lines to 1 MB, ending the kernel past that.
- **Gap 10.** As decided. The window is also checked at each look at the config, and the lock
  says its end once (`window_ended`), so the stop runs once.
- **Gap 11.** machines.md, ARCHITECTURE and the README's one line say it. The README didn't make
  the claim; its line now says whom the lock holds against.

**Step 4, the unconfirmed five: built** on branch `security-gaps-unconfirmed` (2026-11-30), on top
of step 3's. All five held; none was dropped.

- **Update and the lock.** Confirmed by reading. `install` now asks the lock again right before
  the swap; the test is the install test's own, with a lock that closed meanwhile.
- **Folders as written.** Both held. `LoadContext` named type files outside a share
  (`<share>/../x`); a folder with `..`, or that resolves outside, is now refused before anything
  is read. `ListFolder` and `CheckFolders` told whether any path existed; outside what's shared, a
  path that can't be resolved is now answered as not shared.
- **A task per message.** Confirmed by reading. A link answers 64 requests at once and refuses
  the rest with each op's own refusal; the test is of that admission, since the link's loop has
  no test of its own.
- **Nested tags.** Worse than reported: 4,000 `div`s deep overflowed a blocking thread's stack,
  aborting the server, and html5ever's parse is quadratic in depth (100,000 deep took 14 s in
  release). A linear scan refuses a page nested past 512 before parsing, and the tree is
  flattened past depth 256 before htmd walks it.
- **IPv6 forms.** All three passed the guard. IPv4-compatible addresses are read as the IPv4
  address they carry; `64:ff9b:1::/48` and Teredo (`2001::/32`) are refused whole.

**Merged and deployed** (2026-11-30). The four steps merged in order as #37 to #40, each a merge
commit; main's tip was 73f1844.

- **Found on the way:** Windows CI failed two `edit_file` tests on steps 3 and 4 with "Access is
  denied". Gap 15's `open_regular` kept the file open while `replace_file` renamed over it, which
  Windows refuses. `edit` now closes it first (396a0f9), and the Windows checks passed.
- **The deploy:** release director-0.1.0-73f1844db5, installed with `upgrade.sh` (snapshot
  `pre-upgrade-20261130T200337Z.db`). Afterwards `/api/health` answered, the log had no warnings,
  and director.subash.us answered 200 with `Strict-Transport-Security` (gap 7). Every login ended
  at this deploy, as decision 4 said.
- **Not checked live:** the link loop's paths end to end (the window's end stopping a link, the
  64-request cap). Gap 15's pipe check runs on Unix only. Machines get steps 3 and 4 with their
  next Update.
