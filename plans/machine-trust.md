# Machine trust

Status: **approved 2026-11-15, with passkeys (question 1); built the same day; merged (3b16de0)
and deployed to director.subash.us on 2026-11-16 ("Deployed", under Progress).**
Revised before approval the same day: you choose what each machine shares, whole drives included
(piece 5). This plan touches no server and doesn't change `plans/managed-deployment.md`; deploy
day continues separately. Progress, what isn't verified, and follow-ups are under "Progress" at
the end.

## Goal

Director is public at https://director.subash.us. Today, anyone who signs in as you, or anyone
who controls the server, gets a shell on every computer you joined. On TOWER that shell runs as
you. This plan makes five changes:

1. **New folder** in the web folder menu, so a phone can start a chat in a new repo under a
   shared parent such as `C:\dev`.
2. **Limits the machine enforces itself**, whatever the server says:
   - a shell switch;
   - a lock that only your passkey opens. The machine checks the passkey itself.
3. **Isolation:** `director-machine` runs as its own OS user, so its shell reaches only the
   shared folders. This is a documented setup.
4. **Passkeys at sign-in**, as a second factor after the password.
5. **Choosing what a machine shares**, when it joins and afterwards:
   - whole drives or folders, as the owner likes;
   - easy to pick, with the risk shown rather than steered;
   - changes apply without a restart.

Done means:

- the end-to-end check below passes;
- the README and `docs/machine-isolation.md` describe the setup;
- the full checks are green.

## What holds today

Checked in the code on 2026-11-15.

- **Shares are enforced on the machine.** Shares limit the file tools and where a shell starts.
  The machine checks every path again (`protocol::serve`, `protocol.rs:233-281`;
  `Roots::allows`, `folders.rs:39`; `fs_scope::resolve`), so a server can't widen them.
- **Approval is the server's word.** The machine obeys the server's `ask` and `approved` flags
  (`protocol.rs:142-155`, `:274`). A request with `approved: true` runs anything the path check
  allows, protected names included. Whoever controls the server decides what counts as approved.
- **The shell's checks all run on the server.** The shell's policy defaults to allow
  (`tools.rs:232`), and the sentinel reviews each call on the server (`chat.rs:3865-3881`). A
  compromised server skips both.
- **The shell can read anything its user can.**
  - It runs as the machine's user, with an allowlisted environment that includes `USERPROFILE`
    and `APPDATA` (`shell.rs:42-78`).
  - So it can read browser profiles, `~/.ssh`, folders that aren't shared, and
    `director-machine`'s own `machine.json`, which holds the machine's token.
  - README's "nothing in that folder is ever served" (`README.md:369`) is true of the file tools
    only.
  - `fs_scope.rs:10-11` says an OS sandbox is the real fix.
- **TOWER shares every local drive.** That's what the 2026-11-14 notes say. I didn't re-check,
  because reading its config would print its token.
- **Shares are picked one at a time, by hand** (`main.rs:238-323`):
  - `join` shares the home folder without asking;
  - every other folder or drive takes its own `director-machine share <folder>`, one folder per
    call;
  - a running `director-machine` applies a share only after a restart, because `run` reads the
    config once (`main.rs:399-419`).
  - That includes `unshare`: a folder you unshare stays served until the restart.
  - The server never learns what a machine shares, so the web can't show it.
- **Sign-in is a password alone** (`auth.rs:608`).
  - Passwords are Argon2id hashes, at least 15 characters.
  - At most 5 failures per email per 15 minutes, counted in memory, plus limits per client
    address.
  - The login cookie lasts 30 days, renewed while in use. It is HttpOnly, SameSite=Strict, and
    Secure on the public URL.
  - The owner makes reset links for other accounts, never for their own (`auth.rs:947`).
- **A machine's link proves only the machine.** It authenticates with the machine's token
  (`machines.rs:348`). Nothing in a request proves that you asked for it.
- **The folder menu can't create folders.** It lists folders (`Op::ListFolder`,
  `folder-menu.tsx`) and nothing more.

## Threats, before and after

| Attacker | Today | After, not isolated | After, isolated |
|---|---|---|---|
| **Stolen password** (reused, phished) | A shell on every machine, any time | Stopped at sign-in by the passkey | Same |
| **Stolen login cookie** (malware on one of your devices) | Same as above | Only while you have a machine unlocked; then everything you can reach | Only while unlocked, and only the shared folders |
| **Compromised server**, or a bug in its permission checks | Same as above | Locked machines give it folder names only. While unlocked, it gets everything you can reach, and can make that permanent: edit `machine.json`, replace the program, add an autostart entry. | Locked: folder names only. Unlocked: the shared folders only. The config and the program are read-only to it, so the lock still holds afterwards. |
| **Prompt injection** (a file tells the model to run something) | The sentinel and your approvals | Same | Same, and the damage stays in the shared folders |

**What nothing here stops:** code planted in a shared repo that you later run yourself, such as
a git hook, a build script or a `package.json` script. A shell that can write your repo can do
that. Reviewing changes is the defense. `docs/machine-isolation.md` also suggests a global
`core.hooksPath`, so repo hooks don't run for you.

## Assumptions and open questions (my pick first)

1. **The second factor is a passkey, not TOTP** (piece 4).
   - *Else:* TOTP, which is cheaper. Its trade-offs are in piece 4.
2. **The machine lock uses the same passkeys.**
   - The machine checks them against public keys it pinned when you turned the lock on at the
     computer.
   - *Else:* a TOTP code per machine. But its secret would sit in a file the machine's own shell
     can read, even when isolated (piece 2).
3. **The lock is on by default when a machine joins a server that offers passkeys** (question
   10).
   - On a server that doesn't offer them, `join` says it skipped the lock.
   - `join --no-lock` skips it.
   - For TOWER, you run `director-machine lock on` once.
4. **On a server with a public URL, making a join code needs a passkey on the account.**
   - So every new machine can pin one.
   - *Else:* a hint only.
5. **An unlock lasts 12 hours** by default, set at the computer with `--hours 1..72`.
   - Restarting `director-machine` locks it.
   - **Lock now** works from any signed-in device.
6. **While locked, a machine lists folders and answers model calls, nothing else.** No tool, no
   instruction files, no new folder.
   - *Else:* lock listing too. That hides folder names, but the menu stays blank until you unlock.
7. **A chat on a locked machine can't start a turn.**
   - The composer shows **Unlock** instead.
   - A call that meets a lock mid-turn ends the turn with a notice.
   - *Else:* an approval-style wait that carries on after the unlock. That's a follow-up.
8. **Isolation is documented, not automated, for now.**
   - I check the walkthrough in a disposable Windows Sandbox and a Debian container.
   - `install` support gets its own plan, after you've run the walkthrough on TOWER.
   - I won't create accounts or change permissions on TOWER.
9. **Recovering the owner's account after every passkey is lost** is
   `directord passkeys-off <email>`, run on the server.
   - *Else:* recovery codes.
   - A reset link, which is only for other accounts, also removes that account's passkeys.
10. **Passkeys need the server's https public URL.**
    - The relying party id is the URL's host.
    - On a loopback server it is `localhost`, any port, for QA.
    - Other ways in, such as a Tailscale address, can't use passkeys.
11. **The owner chooses shares at the computer, with no steering** (piece 5).
    - `join` lists the home folder and each local drive. You pick any of them, or type folders.
    - Each choice says what it includes.
    - `join --share <folder>`, repeatable, skips the list for scripts.
    - *Else:* only `--share`, with no list.
12. **Share changes apply without a restart.**
    - A running program re-reads `machine.json` within 2 seconds.
    - Removing a share therefore applies at once.
    - *Else:* keep the restart, but then `unshare` keeps serving the folder until someone
      restarts it.
13. **Shares can't be changed from the web, for now.** The server would be the one widening what
    a machine serves.
    - *Later:* a change signed by your passkey and checked on the machine, as an unlock is.

## Piece 1: New folder

**How it works.** In the folder menu, a folder being browsed ("In C:\dev") gets a **New
folder** row with an inline name box. On Enter:

- the web calls the machine's folder route;
- the machine creates the folder;
- the chat adds it to its folders.

The phone flow is: pick the machine, Open folder…, go to `C:\dev`, New folder, `my-repo`. The
chat is then in `C:\dev\my-repo`, and an agent can run `git init` there.

**The machine's rules.** They match `folders::check` and `fs_scope`:

- **`parent`** is resolved by `folders::resolve_folder`: absolute (or starting with `~`), local,
  existing, and a folder. It must be served (`Roots::allows`). It must not be, or be inside, the
  machine's data directory. (Corrected while building: the plan also refused a parent that
  *holds* the data directory, but the home folder holds `%APPDATA%\Director`, so that would have
  refused New folder in `~`. A new, empty folder can't hold the data directory.)
- **`name`** is one plain part:
  - not empty, `.` or `..`;
  - no separator (`/`, and on Windows also `\`) and no control character;
  - at most 255 bytes;
  - on Windows, a name the OS creates as given (`fs_scope::is_creatable`, made `pub(crate)`).
    That rules out device names, a trailing dot or space, and `:`.
- **It creates one level only.** `std::fs::create_dir` fails if the folder exists ("already
  exists"), so two clicks can't race.
- **The result is checked again.** The new folder is resolved and must still be served. If a
  link was swapped into `parent` between the check and the create, the answer is "isn't shared",
  and an empty folder is left behind. That is the same accepted limit as `fs_scope.rs:10`.

**Old versions.** An old machine can't read the new op. It answers that it "can't read that
request; update director-machine there" (`main.rs:974-1000`), and the menu shows that.

## Piece 2: Limits the machine enforces

### Options

| | What it stops | Hassle | Code | Verdict |
|---|---|---|---|---|
| **A. Today:** the server's policy, the sentinel and approvals | Model mistakes, when the server is honest | None | None | Not enough on a public server |
| **B. Machine-side shell switch:** `off` / `ask` / `allow` | `off`: all shell use, by anyone. `ask` would just require the server's `approved` flag. A compromised server sets that flag, and a stolen login clicks Allow, so `ask` adds nothing against threats 1-3. | None | Small | Take `off`/`on`. Drop `ask`. |
| **C. Lock, opened by your passkey and checked on the machine.** This is Tailscale SSH's check mode for machines. | A stolen login or a compromised server gets nothing until you unlock, and then only for the window | One Face ID or Windows Hello tap per window (12 h); a one-time pin at the computer | Medium: the passkey library in the machine, three ops, the UI | **Pick** |
| **D. A passkey approval per call, checked on the machine** | The same, plus every command is yours | A tap per shell call. People start approving blindly, and unattended agents can't use the shell at all. | Medium-large | No |
| **E. Like C, with a TOTP code per machine** | The same, until a shell reads the machine's secret from its config. The shell runs as the same user, even when isolated. Then unlocks can be forged at any time. | Typing a code per window, after scanning a QR code once | Small | No: the secret can be stolen |

**Pick: B's `off`/`on`, plus C.** They answer different needs:

- The switch is for a machine that only ever needs files.
- The lock is for a machine that needs the shell, but not while you're away.

### How the lock works

- **Turning it on, at the computer:** `director-machine lock on [--hours N]`.
  - It fetches the account's passkeys over `GET /api/machine/passkeys`, with the machine's token.
  - It pins their public keys in `machine.json` and prints each one's name and date, so you can
    see they're yours.
  - Trust comes from that moment: the server is believed honest while you sit at the computer, as
    it is when you join. A later compromise can't change the pinned keys.
  - The relying party is the config's `server` origin. It must be https, or `http://localhost`
    for QA.
  - A new passkey (a new phone, say) means running `lock on` again at the computer.
- **Unlocking, from any signed-in device:**
  1. **Unlock** calls `POST /api/machines/:id/unlock`, which sends `Op::UnlockStart` over the link.
  2. The machine starts a passkey check against its pinned keys and keeps that check's state.
     At most 4 are pending, each for 2 minutes.
  3. The browser asks your authenticator, with user verification (Face ID, Windows Hello or a
     PIN).
  4. The answer goes back through `POST …/unlock/finish` and `Op::UnlockFinish`.
  5. The machine verifies it: the signature, the challenge it issued (used once), the origin, the
     relying party, and user verification.
  6. It is then unlocked for `hours`, measured on its own monotonic clock. No two machines' clocks
     are compared.
- **What the lock gates.** While locked, `Run`, `LoadContext` and `MakeFolder` answer
  `NeedsUnlock` and touch nothing. `ListFolder`, `CheckFolders`, `Cancel` and model calls still
  work. Stopping a command is always allowed.
- **Locking.** The machine locks on `Op::Lock`, a restart, a change to its lock settings, or the
  window running out.
- **What the server sees.**
  - The machine reports its state in `Hello`, and again with each unlock or lock answer.
  - The server shows that state and works out when the window ends, for display only. The
    machine enforces it.
  - The server refuses to start a turn in a chat whose machine it sees as locked.
  - If the server's view is stale, the machine's `NeedsUnlock` still stops the call. The turn
    then ends with a notice.
- **`run` never writes `machine.json`.**
  - The machine doesn't store passkey counters. Synced passkeys report 0 anyway; skipping counter
    updates only gives up clone detection.
  - It keeps no failure counters either: a forged unlock fails on the signature, so there is
    nothing to guess at.
  - So isolation can make the config read-only to the program.
- **Old versions.** An old program ignores the config's `lock` field. Downgrading the program
  removes the lock. The web shows such a machine as "Lock off", since its `Hello` has no `lock`.

### The shell switch

`director-machine shell off|on` (default `on`) is stored in `machine.json`. A running program
applies it within 2 seconds (piece 5). With the switch off:

- shell calls are refused with a message that says how to turn it back on;
- the file tools still work;
- `status` shows the setting.

The server keeps offering the shell tool in v1; hiding it per machine is a follow-up.

## Piece 3: Isolation

### Options

| | Blocks the shell from reading | Setup | What breaks | Code | Verdict |
|---|---|---|---|---|---|
| **Today** | Nothing | None | Nothing | None | |
| **Dedicated standard user, documented** (GitHub runners' advice) | Your profile (browsers, `.ssh`, cloud credentials), folders not shared, and writes to `director-machine`'s config and program | A local account, folder permissions on each share, a second set of per-user toolchains, its own git credentials | Per-user toolchains until they're installed for it. Git's ownership check on repos it creates. | None | **Pick, now** |
| **The same, done by `install`** | Same | One elevated command; toolchains and credentials stay manual | Same | Windows: create the account, a Task Scheduler task or a service, permission grants on `share`/`unshare` (minutes on big trees), the config moved to `ProgramData`. Linux: a system unit and `setfacl`. | **Next plan**, after the walkthrough shows which steps go wrong |
| **Windows AppContainer** | Everything not granted to it | Grants for every share and toolchain folder | Many dev tools. Children inherit it, and network needs a capability. | Large | No |
| **Windows restricted token** (Codex's way) | Writes only. Codex's elevated mode creates local sandbox users with a write-restricted token, a synthetic SID and folder grants; its unelevated mode is a weaker fallback; OpenAI marks it experimental. | An elevated one-time setup | Paths writable by Everyone | Large | No: reads stay open, and in threats 2-3 the reader is the attacker |
| **Linux Landlock** | What isn't on an allowlist (kernel 5.13 or later, no privileges needed) | A per-machine list of toolchain paths | It can't exclude a secret inside a granted folder (`~/.cargo/credentials.toml`), and granting `/proc` exposes other processes' environments | Medium | Later, as a second layer under the dedicated user |
| **Linux bubblewrap** | Paths it hides | The `bwrap` binary and unprivileged user namespaces, which some distros restrict | Same as Landlock | Medium | No |

The pick also covers the hole the lock leaves. As a dedicated user with a read-only config and
an admin-only program folder, the shell can't edit the pinned keys or replace the program. So
the lock's window still holds after a compromise inside it. The shell can still read the
machine's token. That lets an attacker pose as the machine to the server: it could see what
your chats send to the machine and answer falsely, but it can't touch the computer.

### The walkthrough (`docs/machine-isolation.md`)

**Windows:**

1. **Create the account.** In an elevated PowerShell, create a standard local account
   `director-machine` with a long random password, and keep the password in your password
   manager. It is not an admin.
2. **Install the program** in `C:\Program Files\Director\`. Only admins can write there, and
   `/inheritance:r` stops a grant on the drive from reaching it.
3. **Put the config where it can read but not write.**
   - The config goes in `C:\ProgramData\Director\machine.json`: Administrators and SYSTEM have
     full control, `director-machine` has read only (`icacls … /inheritance:r /grant …`).
   - You run `join`, `share`, `lock` and `shell` elevated, with `DIRECTOR_MACHINE_CONFIG`
     pointing there.
4. **Grant the account what you share**, whether a drive or a folder:
   `icacls D:\ /grant "director-machine:(OI)(CI)M"`, or `C:\dev` in place of `D:\`.
   - This walks the tree, which takes minutes on a big one.
   - A whole drive gives the account, and its shell, everything that drive's own permissions
     allow it. The isolation then protects what's left: the other drives, and the folders whose
     permissions keep it out.
5. **Toolchains.**
   - Machine-wide installs work as they are: Git, Node and PowerShell 7 from their installers.
   - Per-user ones (rustup, the pnpm store, cargo's registry) are installed again for the
     account, from `runas /user:director-machine pwsh`.
6. **Git for the account.**
   - Trust the shares: `git config --global --add safe.directory "C:/dev/*"`. The `/*` form
     ("all repositories under the named directory") is documented by git 2.52, TOWER's version.
     Older gits need each repo listed, or `*`.
   - Set `user.name` and `user.email`.
   - Credentials are its own: a fine-grained GitHub token limited to the repos it may push to,
     which Git Credential Manager keeps in that account's vault, or a deploy key per repo in its
     `.ssh`. Never copy yours.
7. **You, in a repo the account created** (a New folder plus `git init`). Git reports "dubious
   ownership". Read `.git/config` and `.git/hooks` first, then trust that one repo:
   `git config --global --add safe.directory C:/dev/<repo>`. This is git's check working as
   intended; trusting `C:/dev/*` for yourself would switch it off. A global `core.hooksPath`
   also keeps repo hooks from running for you.
8. **Start it at boot.** A Task Scheduler task runs as `director-machine`: at startup, whether or
   not anyone is signed in, restarted on failure, with `DIRECTOR_MACHINE_CONFIG` set. The
   sandbox run checks what Windows needs for this (the "log on as a batch job" right) and how
   restarts behave.
9. **Check the setup.** As the account:
   - listing `C:\Users\<you>` is denied when only folders are shared. With `C:\` shared, this
     check shows whether the grant reached your profile. The sandbox run records the answer, and
     the doc states it;
   - writing `machine.json` is denied;
   - `git status` works in a shared repo;
   - `git push` works with its own token.

**Linux:**

1. **Create the user:**
   `useradd --system --create-home --home-dir /var/lib/director-machine --shell /usr/sbin/nologin director-machine`.
2. **Program and config.** The program goes in `/usr/local/bin`. The config is
   `/etc/director-machine/machine.json`, owned `root:director-machine`, mode `0640`.
3. **Grants on what you share** (`~/dev` in this example):
   - `setfacl -R -m u:director-machine:rwX ~/dev`;
   - the same with `-d`, so new files inherit it;
   - `setfacl -m u:director-machine:x ~`, which lets it pass through your home without listing
     it.
4. **A system unit:**
   - `User=director-machine`, `Restart=on-failure`;
   - `NoNewPrivileges=yes`, `PrivateTmp=yes`;
   - `ProtectSystem=strict`, with `ReadWritePaths=` listing the shares and
     `/var/lib/director-machine`.

   The deploy kit's unit for `directord` already uses this pattern.
5. **Git and credentials** work as on Windows.

## Piece 4: Passkeys at sign-in

### Options

| | Phishing | Use | Works on | Server stores | Dependency | Machine lock |
|---|---|---|---|---|---|---|
| **TOTP** (authenticator app) | A real-time fake site can relay a code | Open the app, type 6 digits | Any origin, http too | A secret, which must be sealed (`keys.rs` has AES-256-GCM) | `totp-rs =6.0.0` plus `qrcodegen =1.8.0`: 8 new crates | Its secret can be stolen (piece 2, E) |
| **Passkeys** (WebAuthn) | Resistant: the browser binds them to the origin | One Face ID or Windows Hello tap. iCloud and Google passkeys sync. | A secure context: the https public URL, or localhost | Public keys only | `webauthn-rs =0.6.2`: about 83 new crates | The same passkeys, checked on the machine |

**Pick: passkeys.** They're safer on both counts that matter here:

- they resist phishing;
- the machine lock has no secret to steal.

They are also less work per use, which matters for the user's phone. The cost is the dependency
(below). Sign-in comes about once a month per device, because login cookies last 30 days.

### How it works

- **Add a passkey:** Settings → Account → Passkeys → Add.
  - You enter your password, the browser creates the passkey, and you name it.
  - Your first passkey signs out every other login, since those were made with the password
    alone. That's what a password change does today (`auth.rs:732-746`).
  - Removing a passkey needs the password. Removing the last one turns the second step off.
- **Sign in:**
  1. You send your email and password, as today.
  2. If the account has passkeys, a correct password doesn't sign you in yet. The answer is a
     sign-in attempt and its challenge. Attempts live in memory: a 256-bit token, 5 minutes,
     single use, at most 256 pending, and past that a 503.
  3. The page shows **Continue with passkey**. It's a button because Safari wants a user gesture
     before it asks the authenticator.
  4. `POST /api/auth/signin/passkey` checks the answer and sets the cookie.
  - The new route is public and counted by `public_limit`, like sign-in.
- **Recovery:**
  - A reset link (`auth.rs:947`) also removes the account's passkeys and says so.
  - The owner, who has no reset link, runs `directord passkeys-off <email>` on the server. It
    deletes the account's passkeys and logins. The README's deploy section gets the exact
    command.
  - Settings suggests adding a second passkey.
- **Join codes:** on a server with a public URL, `POST /api/machines/join-codes` answers 403
  "add a passkey first" until the account has one (question 4).

## Piece 5: Choosing what a machine shares

### Options

| | Picking | Seeing the risk | Code | Verdict |
|---|---|---|---|---|
| **A. Today** | The home folder at join, then one `share` per folder, then a restart | Nowhere | None | Slow for several drives, and `unshare` waits for a restart |
| **B. `join --share <folder>`**, repeatable; `share` and `unshare` take several folders | Scriptable, but you must know the paths | Nowhere | Small | Part of the pick |
| **C. B, plus a list at join:** the home folder and each local drive, each saying what it includes | One prompt | Before you choose, then in `status` and Settings → Machines | Small to medium | **Pick** |
| **D. Picking in the web UI** | Easiest, from any device | In the web | Medium | Not yet. The machine would be taking a wider share from the server. It's safe only once the machine checks your passkey on each change (Later, on piece 2's lock). |

### How it works

- **At join, without `--share`, on a terminal**, it asks:

  ```
  Share which folders? Chats' file tools and shell work in what you share.
    1  C:\Users\you   your home folder: documents, browser data, SSH keys
    2  C:\            whole drive: your home folder, other programs and their data
    3  D:\            whole drive
  Numbers or folder paths, separated by spaces [1]:
  ```

  - Pressing Enter alone shares the home folder, as today.
  - A typed folder is resolved as `share` resolves it (`folders::resolve_folder`): it must be
    local, exist and be a folder.
  - Which drives are listed:
    - on Windows, fixed and removable drive letters (`GetLogicalDrives`, `GetDriveTypeW`, both
      in a `windows-sys` feature the crate already enables);
    - network drives are left out, since `resolve_folder` refuses them;
    - elsewhere, `/`.
  - With neither a terminal nor `--share`, it shares the home folder and says so, as today.
- **Changing shares later:**
  - `director-machine share` with no folder shows the same list, marking what is shared.
  - `share <folder>...` and `unshare <folder>...` take several folders, all or none: one that
    doesn't resolve changes nothing.
- **The risk, shown rather than steered:**
  - each line of the list says what it includes;
  - `status` marks whole drives;
  - the machine reports its shares to the server, in `Hello` and in `Changed` after a reload;
  - Settings → Machines lists them, with a "whole drive" tag.

  This is for display only: the server can't change shares.
- **No restart:**
  - The running program checks `machine.json`'s modified time and size every 2 seconds, in its
    link loop.
  - On a change, it reads the file again. Its shares, shell switch and lock settings are
    replaced as one set, and each request uses the set it started with.
  - The server, token and model server still need a restart, since they belong to the link.
  - A change to the lock settings locks the machine. Any other change keeps an unlock.
  - It then sends `FromMachine::Changed`. An older server skips that message, as it skips any
    message it can't read (`machines.rs:479-488`).
  - **A file that doesn't parse** (a hand edit; the program's own writes replace the file whole)
    makes it refuse every request with the parse error until the file is fixed. The link stays
    open. Serving the old shares instead would quietly keep a folder the owner meant to remove.
- **Isolation and whole drives:**
  - The walkthrough grants the machine's account exactly what you share, drive or folder.
  - A whole drive gives the account, and its shell, everything that drive's own permissions
    allow it. That's your call, and the walkthrough says so plainly.
  - The config and program folders keep `/inheritance:r`, so a grant on their drive doesn't
    reach them, and the lock still holds.

## Interfaces

### The machine protocol (`crates/director-machine/src/protocol.rs`)

```rust
pub enum Op {
    // ...today's ops...
    /// The folder menu's New folder: creates the folder `name` (one plain part) in `parent`,
    /// which must be served and is resolved as `ListFolder`'s path is. One level only; an
    /// existing folder is refused. Answered `Made`, or `NeedsUnlock`.
    MakeFolder { parent: String, name: String },
    /// Begins unlocking a locked machine: answered `Challenge`. Refused when the lock is off.
    UnlockStart,
    /// Ends the unlock `challenge` began, with the browser's answer: answered `Lock`, or
    /// `Refused` (unknown or expired challenge, a key that isn't pinned, wrong origin, no user
    /// verification, a bad signature).
    UnlockFinish { challenge: u64, credential: webauthn_rs::prelude::PublicKeyCredential },
    /// Locks the machine now. Answered `Lock`.
    Lock,
}

pub enum Answer {
    // ...today's answers...
    /// To `MakeFolder`: the new folder as the OS resolves it, or why not (for the client).
    Made(Result<String, String>),
    /// To `Run`, `LoadContext` and `MakeFolder`: nothing ran; the machine is locked.
    NeedsUnlock,
    /// To `UnlockStart`: what the browser must sign, or why not (for the client).
    Challenge(Result<Challenge, String>),
    /// To `UnlockFinish` and `Lock`: the machine's lock now.
    Lock(LockState),
}

/// A challenge the machine issued, valid once, for 2 minutes.
pub struct Challenge {
    pub id: u64,
    pub options: webauthn_rs::prelude::RequestChallengeResponse,
}

/// A machine's lock, as it reports it. `Off`: no lock (or a program too old to have one).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LockState {
    #[default]
    Off,
    Locked,
    /// Unlocked for this many more seconds, by the machine's own clock.
    Unlocked { for_secs: u64 },
}

pub enum FromMachine {
    /// `lock` defaults to `Off` and `shares` to none: what an older machine's hello means.
    Hello {
        models: Option<Offered>,
        #[serde(default)] lock: LockState,
        #[serde(default)] shares: Vec<SharedFolder>,
    },
    /// After `machine.json` was read again and its shares or lock changed. Older servers skip it.
    Changed { lock: LockState, shares: Vec<SharedFolder> },
    // ...
}

/// A folder a machine serves, as `share` resolved it, for the web to show.
pub struct SharedFolder {
    pub path: String,
    /// It is a filesystem root: a whole drive.
    pub whole_drive: bool,
}

/// What a machine's owner set on it, which no server can change.
pub struct Limits {
    /// `director-machine shell off` makes this false: every shell call is refused.
    pub shell: bool,
    /// `director-machine lock on`.
    pub lock: Option<Lock>,
}

impl Lock {
    /// A lock opened by `passkeys`, made on `server` (the config's origin: https, or
    /// http://localhost), for `hours` (1 to 72) per unlock. Starts locked.
    pub fn new(server: &str, passkeys: Vec<Passkey>, hours: u32) -> Result<Lock, String>;
}

impl Shared {
    /// Today's `new` keeps its meaning (shell on, no lock): the server's own disk uses it.
    pub fn with_limits(data_dir: PathBuf, roots: Roots, limits: Limits) -> Self;
    /// Replaces the roots and limits as one set, behind one `RwLock`. Requests already running
    /// keep the set they started with. An unchanged lock keeps its unlock; a changed one starts
    /// locked.
    pub fn reload(&self, roots: Roots, limits: Limits);
    /// Refuses every request with `why` (a config that doesn't parse) until the next `reload`.
    pub fn refuse_all(&self, why: String);
}
```

### `director-machine` commands

```
director-machine join <server> <code> [--name <name>] [--share <folder>]... [--no-lock]
director-machine share [<folder>...]        # no folder: the list of home and drives
director-machine unshare <folder>...
director-machine shell on|off
director-machine lock on [--hours <1-72>]   # pins the account's passkeys
director-machine lock off
```

Every setting except the server, the token and the model server applies to a running program
within 2 seconds. Those three still need a restart.

`machine.json` gains `shell: bool` (default `true`) and
`lock: { hours, passkeys: [{ name, created_at, passkey }] }`. Both are skipped when they're the
default, so an older program reads the file.

### The server (`crates/directord`)

| Route | Who | Answer |
|---|---|---|
| `POST /api/folders` `{parent, name}` | The operator, on a server without a public URL | 201 `{path}`; 400 with the refusal; 403 |
| `POST /api/machines/{id}/folders` `{parent, name}` | The machine's owner | 201 `{path}`; 400; 404; 423 locked; 503 offline or busy; 504 no answer |
| `POST /api/machines/{id}/unlock` | Owner | 200 `Challenge`; 400 lock off; 503; 504 |
| `POST /api/machines/{id}/unlock/finish` `{challenge, credential}` | Owner | 200 `MachineLock`; 400 refused |
| `POST /api/machines/{id}/lock` | Owner | 200 `MachineLock` |
| `GET /api/machine/passkeys` | A machine's token (public in `is_public`, checked in the handler) | 200 `[{name, created_at, passkey}]` |
| `GET /api/me/passkeys` | Signed in | 200 `[PasskeyInfo]` |
| `POST /api/me/passkeys` `{password}` | Signed in | 200 `{registration, options}` |
| `POST /api/me/passkeys/finish` `{registration, name, credential}` | Signed in | 201 `PasskeyInfo`; the first one signs out other logins |
| `DELETE /api/me/passkeys/{id}` `{password}` | Signed in | 204 |
| `POST /api/auth/signin` | Public, limited | 200 `SignInAnswer` (below); 401; 429 |
| `POST /api/auth/signin/passkey` `{attempt, credential}` | Public, limited | 200 `User` and the cookie; 401 |

```rust
/// What a correct password gets.
#[serde(tag = "step", rename_all = "snake_case")]
pub enum SignInAnswer {
    SignedIn { user: User },
    /// The account has passkeys: sign the challenge, then `POST /api/auth/signin/passkey`.
    Passkey { attempt: String, options: RequestChallengeResponse },
}

/// A machine's lock as the web shows it. `until` is the server's estimate, UTC RFC 3339.
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MachineLock { Off, Locked, Unlocked { until: String } }
// `Machine` gains `lock: MachineLock` and `shares: Vec<SharedFolder>`: what the machine last
// reported while online. Empty while it's offline, or for a program too old to report them.
```

**Migration 33** only adds; nothing existing changes:

```sql
ALTER TABLE users ADD COLUMN passkey_user TEXT; -- the WebAuthn user handle, a random UUID, set with the first passkey
CREATE UNIQUE INDEX users_passkey_user ON users (passkey_user) WHERE passkey_user IS NOT NULL;
CREATE TABLE passkeys (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    credential_id BLOB NOT NULL UNIQUE,
    passkey TEXT NOT NULL,     -- webauthn-rs `Passkey` as JSON: the public key, its id, its counter
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_used_at TEXT
);
CREATE INDEX passkeys_user ON passkeys (user_id);
```

**One wrapper module.** All WebAuthn goes through one module per crate:
`crates/directord/src/passkeys.rs` and `crates/director-machine/src/lock.rs`. The library's API
(`WebauthnBuilder`, `start_/finish_passkey_registration`, `start_/finish_passkey_authentication`)
is as 0.5's docs describe it; step 6 checks it against 0.6.2's source before writing code. The
web converts base64url to `ArrayBuffer` and back in a few lines, rather than relying on
`PublicKeyCredential.parseRequestOptionsFromJSON`, which not every browser has.

## New dependencies

**`webauthn-rs = "=0.6.2"`**, in `directord` and in `director-machine`.

- **Why the existing ones won't do.** `aws-lc-rs` 1.19.0 is in both builds already, through
  rustls (checked with `cargo tree`). It could verify the signatures, but WebAuthn needs much more
  than that:
  - the challenge's binding to the request;
  - origin and relying-party checks;
  - user-verification flags;
  - COSE keys at registration.
  Building that on `aws-lc-rs` is assembling cryptography, which the rules forbid.
- **Evidence it's the real package:**
  - crates.io `webauthn-rs`, repository `github.com/kanidm/webauthn-rs` (Kanidm's);
  - published by Firstyear;
  - 9,348,738 downloads, 3,429,861 of them recent;
  - MPL-2.0;
  - its README says it "has passed a security audit performed by SUSE product security";
  - 0.6.2 was released 2026-10-31.
- **Why 0.6.2:**
  - 0.5.5 has `openssl` and `openssl-sys` as required dependencies, and building OpenSSL is a
    chore on Windows. 0.6's core has neither and uses `crypto-glue`, Kanidm's facade over
    RustCrypto.
  - 0.6.0-dev and 0.6.1-dev were pre-releases, so 0.6.2 is the first stable 0.6.
- **What it adds:**
  - 83 crates beyond today's 304, from resolving it in a scratch project.
  - These include `p256`, `p384`, `p521`, `ecdsa`, `aes-gcm`, `x509-parser`, `der-parser`,
    `nom` 7, `serde_cbor_2`, `uuid`, `base64` 0.21 (a second copy), `sha2` 0.11 (a second copy),
    and `rsa 0.10.0-rc.19`, a release candidate.
  - Verifying signatures doesn't expose `rsa`'s known timing issue (that's in decryption). Still,
    a release candidate is a maturity flag to re-check at each upgrade.
  - MPL-2.0 is copyleft per file: fine to depend on unchanged; changes to its files would have to
    be shared.
- **Rejected alternatives:**
  - **`webauthn_rp` 0.3.0:** 51,700 downloads, a self-hosted repository, last released
    2025-04-03, built on `rsa` 0.9.
  - **TOTP:** `totp-rs =6.0.0` with `default-features = false, features = ["std"]` (by
    constantoine, 12.9M downloads), plus `qrcodegen =1.8.0` (Nayuki, 11.7M downloads, no
    dependencies). That adds 8 crates: `base32`, `constant_time_eq`, `hmac` 0.13, `sha1` 0.11,
    `sha2` 0.11 and the two named. It's the fallback if you choose TOTP (question 1).

## Tests

These are Rust unit tests in the module each change touches, and route tests in `http.rs` and
`machines.rs`, sized like the ones beside them.

- **Making folders** (`protocol.rs`, `folders.rs`):
  - it creates inside a share and answers the resolved path;
  - it refuses outside a share and through `..`;
  - it refuses a bad name: empty, `.`, `..`, a separator, a control character, 256 bytes, and on
    Windows a device name, a trailing dot or space, or `:`;
  - it refuses an existing folder, a parent that's missing or a file, the data directory or
    something inside it, and a network share; a parent holding the data directory is allowed;
  - a locked machine creates nothing.
- **The shell switch:** off refuses a shell call with how to turn it back on; `read_file` still
  runs.
- **The lock** (`lock.rs`, `protocol.rs`). A software authenticator for tests signs ES256 with
  `aws-lc-rs`. That's test-only code that plays the user's device.
  - Locked: `Run`, `LoadContext` and `MakeFolder` answer `NeedsUnlock` and touch nothing, while
    `ListFolder`, `CheckFolders` and `Cancel` answer as usual.
  - A good unlock runs calls.
  - These are refused:
    - a challenge used twice, or after 2 minutes (the clock is passed in, so no sleeping);
    - a fifth pending challenge;
    - a key that isn't pinned;
    - another origin or relying party;
    - user verification missing;
    - a changed signature.
  - The window ends exactly at `hours`; `Lock` locks; a new `Shared` starts locked.
  - A config without `lock` is `Off` and runs. `Hello` without `lock` reads as `Off`.
- **Server, machines:**
  - New folder and unlock answer 404 for another account's machine.
  - A turn on a machine shown as locked is refused with the unlock message.
  - `NeedsUnlock` mid-turn stores the call as not run, skips the reply's later calls, and ends
    the turn with a notice.
  - `GET /api/machine/passkeys` needs a valid machine token.
- **Server, passkeys:**
  - Adding needs the password, and the first passkey signs out other logins.
  - With passkeys, a correct password sets no cookie and answers `Passkey`.
  - A good answer sets the cookie.
  - An attempt works once and expires after 5 minutes; the 257th pending attempt gets a 503.
  - The passkey route is counted by `public_limit`.
  - Removing the last passkey turns the step off; a reset link removes them.
  - `passkeys-off` deletes passkeys and logins.
  - On a public server, a join code needs a passkey.
- **Mutation testing.** The lock's gate in `serve` and the sign-in gate are where a mistake opens
  the door. Each is mutated by hand-written mutants, as in earlier phases (a scratch script kept
  outside the repo), and every mutant must be caught.
- **Choosing shares** (`main.rs`, `protocol.rs`):
  - `join --share` given twice shares exactly those two folders;
  - with neither a terminal nor `--share`, it shares the home folder;
  - the list's answer is parsed by a pure function: numbers, typed folders, a mix, Enter alone
    (the home folder), an out-of-range number, an unresolvable folder;
  - on Windows, the list has `C:\` and no network drive;
  - `share` and `unshare` with several folders are all or none;
  - `Hello` carries the shares, with the `whole_drive` flag.
- **Reloading the config:**
  - after `unshare`, the next request in that folder is refused within one check, with no
    restart;
  - a change to the lock settings locks the machine, and a share change keeps an unlock;
  - a request that started before a reload finishes with the old set;
  - a file that doesn't parse refuses every request and keeps the link;
  - `Changed` reaches the server, and an old `FromMachine` reader skips it.
- **Web:** `scripts/check-folder-picker.mjs` covers any pure helper that New folder adds. The
  type checks cover the bindings.

## End-to-end check

It's free and runs locally:

- QA uses a copy of the database on port 7787, never the real data directory;
- tool calls are scripted by the fake Ollama;
- the passkeys are Chrome's virtual authenticator, through the DevTools protocol;
- a local `director-machine` joins `http://localhost:7787`;
- the browser runs at phone width.

1. Sign in with password, then **Continue with passkey**.
2. `lock on` at the machine pins the passkey. In the folder menu, **Unlock**, then New folder
   `e2e-repo` under a share. The chat runs `git init` there through the shell. Both work.
3. **Lock now**. Sending is refused with Unlock offered. Unlock, and it runs.
4. `shell off`, with no restart: within 2 seconds the shell is refused, and `read_file` still
   works.
5. A second account can't unlock, lock, or make folders on the first's machine (404).
6. Join with `--share` given for two folders, one of them a whole drive. Settings → Machines lists
   both and tags the drive. `unshare` one of them while the program runs, and within 2 seconds
   the folder menu refuses it, with no restart.

**Isolation** is checked by hand, by me in a disposable Windows Sandbox and a `debian:trixie`
container, following `docs/machine-isolation.md` step by step and recording each check's output.
The systemd unit can't be checked in a container: that is listed under "not verified", for a real
host.

## Steps

Each step leaves everything green and is its own commit. `cargo test` always runs under a time
limit, as earlier phases did with their `run-tests.ps1`, which is kept outside the repo.

What can run in parallel:

- Pieces 1, 3 and 5 depend on nothing else, so they can go in parallel sessions.
- 2a follows 5, because it uses the reload.
- 2b and 2c follow 4 and 5.

1. **Baseline.** Record `pnpm check` and the workspace test counts.
2. **New folder, machine side.** `Op::MakeFolder`, `Answer::Made`, `folders::make_folder`,
   `is_creatable` made `pub(crate)`, and tests.
3. **New folder, server and web.** The two routes, the menu row, the bindings, tests, a check at
   phone width, and the README.
4. **(5) Choosing shares, machine side.**
   - `join --share` and the list at join.
   - `share` and `unshare` with several folders, and `share` alone showing the list.
   - `Shared::reload` and `refuse_all`, with the 2-second check in the link loop.
   - The shares in `Hello`, and `Changed`.
   - Tests.
5. **(5) Choosing shares, server and web.** The relay keeps each link's shares;
   `Machine.shares`; the Machines page lists them; the README's machine section; tests.
6. **(2a) The shell switch.** Config, `status`, the refusal (applied by the reload), tests, the
   README.
7. **(3) The isolation walkthrough.**
   - `docs/machine-isolation.md`, and the README's machine section: what holds at each level,
     drive or folder.
   - Checked in Windows Sandbox and the container, including what a whole-drive grant reaches.
   - This is docs only.
8. **(4) Passkeys at sign-in, part 1.**
   - Add `webauthn-rs`, after checking its API.
   - Migration 33, `passkeys.rs`, and adding and removing passkeys in Settings → Account.
9. **(4) Passkeys at sign-in, part 2.**
   - The sign-in step, the passkey route in `is_public` and `is_limited`.
   - Reset links remove passkeys; `directord passkeys-off`.
   - Join codes need a passkey on a public server.
   - Tests and the README.
10. **(2b) The lock, machine side.**
    - `lock.rs`, `Limits`, `lock on|off` (which pins over `GET /api/machine/passkeys`), and
      `join --no-lock`.
    - The gate, the unlock ops, the lock in `Hello` and `Changed`.
    - Tests and mutants.
11. **(2c) The lock, server and web.**
    - The relay keeps each link's lock; `Machine.lock`; the unlock and lock routes.
    - A turn on a locked machine is refused, and `NeedsUnlock` ends a turn.
    - The UI: the Machines page, the chat's composer, the folder menu.
    - Tests and the README.
12. **End-to-end check,** then a read of the whole diff.

Deploying to director.subash.us is not a step. It needs your approval. When it happens, the
server goes first: old machines refuse the new ops with "update director-machine", and an old
`Hello` reads as lock off.

## Risks, rollback, observable changes

- **Locking yourself out.**
  - Losing every passkey: the owner runs `directord passkeys-off` on the server. Others use a
    reset link.
  - Losing every pinned passkey for a machine: at that computer, `lock off`, then `lock on`.
  - Settings suggests a second passkey, such as one in Windows Hello and one on the phone.
- **A passkey works only on director.subash.us.** Other ways in (Tailscale, an IP) can't sign in
  with it. Moving the domain means re-adding passkeys and re-pinning machines.
- **The cost of the dependency:** 83 crates in both builds, longer builds, a bigger
  `director-machine`, and an `rsa` release candidate. All are pinned exactly in `Cargo.lock`.
  Re-check on each upgrade.
- **The lock isn't a sandbox.** Without isolation, one unlocked window under a compromised
  server can be made permanent. While unlocked, the server's rules apply as today. Code planted
  in a repo runs when you run it. Folder names and model calls stay reachable while locked.
- **Unattended agents** stop when a window ends: their calls end the turn and they report. Long
  jobs need a longer `--hours`.
- **Downgrading `director-machine` drops the lock** without a word on the machine. The web shows
  "Lock off".
- **Isolation's friction:** a second toolchain, folder grants that take minutes on big trees, and
  a git ownership question for each repo the account creates.
- **Whole-drive shares are allowed, and they're wide.** On a drive that holds your profile,
  isolation protects only what that drive's permissions keep from the account. The list at
  join, `status` and Settings → Machines all say "whole drive", so the choice is never hidden.
- **The reload.** Without isolation, a shell can edit `machine.json`, and its edit now applies
  within 2 seconds instead of at the next restart. That doesn't widen what the shell can do: it
  already runs as the user. A file that doesn't parse stops the machine until it's fixed,
  instead of quietly serving the old shares.
- **Rollback:**
  - Each step reverts on its own.
  - Migration 33 only adds, but this project's builds refuse a database newer than they know. So
    rolling the server back after it ran means restoring the backup taken before the deploy, as
    on deploy day.
  - Turning things off needs no rollback: remove your passkeys to go back to password-only;
    `lock off` and `shell on` on the machine.
- **Observable changes:**
  - accounts with passkeys sign in in two steps;
  - Settings → Account lists passkeys;
  - Settings → Machines shows each machine's lock, with Unlock and Lock now;
  - a chat on a locked machine shows Unlock instead of sending;
  - the folder menu has New folder;
  - Settings → Machines lists each machine's shares, tagging whole drives;
  - `join` asks what to share (home folder and drives) unless it's given `--share`;
  - `share` and `unshare` take several folders, and with no folder `share` shows the list;
  - share, shell and lock changes apply without a restart, and `unshare` applies at once;
  - `director-machine` gains `shell`, `lock` and `join --no-lock`, and `status` shows both
    settings and marks whole drives;
  - on a public server, join codes need a passkey;
  - new routes, migration 33, and `webauthn-rs` in `Cargo.lock`.

## Later

- **`install` support for the dedicated user** (Windows: the account, a task or service, folder
  grants on `share`/`unshare`; Linux: a system unit). Its own plan, after the walkthrough.
- **Keeping the shell away from `director-machine`'s own files without a second account,** for
  example a restricted token for the shell alone.
- **Landlock under the dedicated user** on Linux.
- **macOS:** the same walkthrough with a standard user, and a look at `sandbox-exec`.
- **Waiting on a lock like an approval** and carrying on after the unlock (question 7).
- **Hiding the shell tool** for chats on a machine with the shell off.
- **Adding a passkey without the computer,** signed by a passkey the machine already pinned.
- **Changing shares from the web,** each change signed by your passkey and checked on the
  machine, as an unlock is (question 13).
- **Model-server changes without a restart.** They belong to the link's `Hello`, so they would
  need the link reopened, or a message of their own.
- **Passwordless sign-in** with a passkey alone.

## Sources

- [webauthn-rs on crates.io](https://crates.io/crates/webauthn-rs) and its
  [repository](https://github.com/kanidm/webauthn-rs); dependencies of
  [webauthn-rs-core 0.6.2](https://crates.io/api/v1/crates/webauthn-rs-core/0.6.2/dependencies)
  and [0.5.5](https://crates.io/api/v1/crates/webauthn-rs-core/0.5.5/dependencies);
  [crypto-glue](https://crates.io/crates/crypto-glue);
  [webauthn_rp](https://crates.io/crates/webauthn-rp).
- [totp-rs](https://crates.io/crates/totp-rs) and its
  [Cargo.toml](https://github.com/constantoine/totp-rs/blob/master/Cargo.toml);
  [qrcodegen](https://crates.io/crates/qrcodegen).
- Codex's Windows sandbox: [OpenAI's Windows docs](https://developers.openai.com/codex/windows.md),
  [sandbox docs](https://developers.openai.com/codex/sandbox), and a third-party
  [walk-through of the elevated mode](https://codex.danielvaughan.com/2026/07/18/codex-cli-windows-sandbox-architecture-powershell-ast-safety-elevated-unelevated-appcontainer-restricted-tokens/)
  (secondary; OpenAI's [own write-up](https://openai.com/index/building-codex-windows-sandbox/)
  refused the fetch).
- `safe.directory`: `git-config` documentation installed with git 2.52.0 on TOWER.

## Progress

Approved 2026-11-15 with passkeys (question 1) and the other picks as written.

1. **Baseline, done.** `cargo fmt --check`, clippy and every web check pass. Tests:
   director-machine 58 + 6, directord 605. One of those,
   `http::tests::a_request_logs_its_route_pattern_and_status_never_its_path`, failed once in the
   full parallel run (it captured no log lines) and passed when run alone: a flaky log capture,
   left alone. The time-limited check script and the mutant script are in the session's
   scratchpad, outside the repo.
2. **New folder, machine side, done.** `Op::MakeFolder`, `Answer::Made`, `folders::make_folder`;
   `fs_scope::is_creatable` is `pub(crate)`. Five mutants of `make_folder`, all caught.
   - A parent holding the data directory is allowed (the correction in piece 1).
   - Found while testing: on Windows, a path past 260 characters comes back from the OS in its
     `\\?\` form, which never compares equal to a share stored in its plain form, so such a path
     is refused as not shared. That's true of every tool today, not just New folder; it's listed
     under follow-ups, and the longest-name test uses `Roots::All` for that reason.
3. **New folder, server and web, done.** `POST /api/folders` and `/api/machines/{id}/folders`
   (`NewFolder`, `MadeFolder`); the folder menu's New folder row under the listing, its name box
   starting with the name typed after the path.
   - A 504 says the folder may or may not have been made, as a write tool's does
     (`unanswered_tool`). An older machine's "update director-machine" is a 400 with that text.
   - Checked on a QA daemon (port 7787, a fresh data directory in the scratchpad) at 375 px:
     made `e2e-repo` under a scratch folder; it was on disk, ticked in the listing and named on
     the folder button; making it again showed "… already exists".
   - Escape closes the whole menu, not just the name box: Chromium doesn't let the box cancel
     the popover's close. Closing resets the box, so that's kept.
4. **Choosing shares, machine side, done.** `join --share` (repeatable) and the list at join;
   `share`/`unshare` with several folders, all or none; `share` alone shows the list; `status`
   marks whole drives; `Shared::reload` and `refuse_all`; `ConfigWatch` checks `machine.json`
   every 2 s in the link's read loop; `Hello` carries the shares, and `Changed` follows a change.
   Nine mutants, all caught.
   - `join` asks before it trades the code, so a typo doesn't use up the single-use code.
   - **Refined while building:** a config that doesn't parse refuses everything that touches
     the disk, but stopping a shell still works, and model calls still go to the model server
     (it belongs to the link, like the token). The server is told a fixed message; the parse
     error, which names the file's path, stays in the program's log.
   - A deleted `machine.json` counts as one that doesn't parse: nothing is served.
   - The read loop's silence limit now runs from when the server was last heard, so the 2 s
     check doesn't keep resetting it. That timing isn't covered by a unit test.
   - `Shared::reload` takes roots only for now; step 6 adds the shell switch to the set.
   - The flaky log test failed once more in the full run and passed three times alone.
5. **Choosing shares, server and web, done.** The relay keeps each line's shares from `Hello`
   and `Changed` (at most 100, for display); `Machine.shares`; Settings → Machines lists them
   under the status, tagging whole drives; the join help says `join` asks what to share.
   - The README's machine section changed in step 4, with the commands it describes.
   - The page's look is checked in the end-to-end run (item 6), with a real machine.
6. **The shell switch, done.** `director-machine shell on|off`; `machine.json`'s `shell`
   (written only when off); `Limits`, `Shared::with_limits`, and `reload(roots, limits)`; the
   refusal (`SHELL_OFF`) comes before any path check; `status` shows it. Three mutants, all
   caught.
   - The set a request takes is now `Serving { roots, limits }`; step 10 adds the lock to
     `Limits`.
   - An older program ignores `"shell": false`, as it will the lock: downgrading turns the
     shell back on. Listed under risks already, for the lock.
7. **The isolation walkthrough, done for Linux; Windows not run.** `docs/machine-isolation.md`
   and the README's "Running it as its own user".
   - **Found and fixed while writing it (730b663):** `save` replaced `machine.json` as a new
     0600 file owned by whoever ran the command, so a root `share` would have locked the
     isolated program out of its config. It now keeps the owner and mode on Unix. And the watch
     re-reads an unusable config every check, since a permission fix changes neither the file's
     time nor its size.
   - **Linux, checked** in the pinned `rust:1.98-trixie` container: the crate's tests (61 + 14,
     the Unix-only ones included), then steps 1-3 and 5-6 with a config written in place of
     `join`. Every check came out as the doc says; the results are in the doc. The systemd
     unit, and a push with a real GitHub token, are not checked.
   - **Windows, not run:** Windows Sandbox isn't enabled on TOWER, and turning it on is a
     Windows feature change for the owner, so I didn't. The doc says which steps are
     unverified: whether a `C:\` grant reaches the profile, and the batch logon right for the
     scheduled task. To check: enable Windows Sandbox (Turn Windows features on or off), or run
     the steps in another disposable Windows VM.
   - A second flaky test turned up under load,
     `tests::stopping_stops_the_turns_ends_the_streams_and_returns`; it passed three times
     alone, and the next full run passed it. Both flaky tests predate this plan.
8. **Passkeys, part 1, done.** `webauthn-rs =0.6.2` (82 new crates in `Cargo.lock`, no
   OpenSSL, `rsa 0.10.0-rc.19` as expected; its API checked against the downloaded source: as
   0.5's docs describe). Migration 33; `passkeys.rs`; adding, listing and removing in Settings
   → Account.
   - **Added to the interfaces:** `AuthState.passkeys`, the domain passkeys work at (or
     `null`), so Settings can say "open this page at <domain>" instead of failing in the
     browser. Three tests that compare the whole `AuthState` now expect it.
   - The relying-party id must be a domain: on a loopback server passkeys work at
     `http://localhost:<port>`, not `127.0.0.1`. A public URL with an IP address turns them off,
     with a warning.
   - A credential another account holds is refused ("added already"); one already on this
     account is refused by webauthn-rs itself, from the exclude list.
   - Tests use a software authenticator (`passkeys::soft`, ES256 on aws-lc-rs, hand-built CBOR),
     which webauthn-rs accepts for registration and sign-in and refuses from another origin,
     without user verification, or signed by another key.
   - **Checked in a browser:** headless Chrome over CDP with its virtual authenticator, at
     390 px, against the QA daemon at `http://localhost:7787`: Settings → Account → Passkeys →
     Add made a passkey, listed it, and said the other devices were signed out. (The
     scratchpad's `cdp.mjs` drives it; its Chrome profile is a fresh temp folder.)
9. **Passkeys, part 2, done.** `SignInAnswer` (`signed_in` or `passkey`), `POST
   /api/auth/signin/passkey` (public, limited), reset links remove passkeys, `directord
   passkeys-off <email>` (`passkeys::turn_off`), and join codes need a passkey on a server with
   a public URL. Eight mutants of the sign-in gate, all caught.
   - **Changed:** `POST /api/auth/signin` answers `SignInAnswer` instead of `User`. The web is
     the only client; its sign-in page shows **Continue with passkey** for the second step.
   - A passkey removed between the two steps signs nobody in (`mark_used` finds no row).
   - An account with passkeys on a server that can no longer offer them (its address lost its
     domain name) gets a 503 that names `passkeys-off`, rather than a way around the passkey.
   - The server keeps each passkey's signature counter as webauthn-rs updates it.
   - **Checked in a browser** at 390 px: `passkeys-off` on the QA data cleared the step-8
     passkey (refusing an unknown email, and a missing database without making one); then a
     password-only sign-in, a new passkey, sign-out, the password step (no cookie yet),
     **Continue with passkey**, and `/chat`, with the passkey's last use recorded.
   - The deploy command for `passkeys-off` in the README is untested on a real server, since
     this plan touches none.
10. **The lock, machine side, done.** `lock.rs` (`Lock`, `LockState`, `Challenge`,
    `AccountPasskey`), `Limits.lock`, the gate in `serve`, `Op::UnlockStart`/`UnlockFinish`/
    `Lock`, `Answer::NeedsUnlock`/`Challenge`/`Lock`, the lock in `Hello` and `Changed`; the
    program's `lock on|off`, `join --no-lock` (the lock is on by default), `status`; and the
    server's `GET /api/machine/passkeys`, which `lock on` pins from. Thirteen mutants of the gate
    and the lock, all caught once a test was added for the one that survived.
    - **The survivor, fixed:** dropping the lock while the program built its limits from
      `machine.json` went unnoticed; `a_configs_lock_holds_from_the_first_request` now catches it.
    - The software passkey moved to `director-machine` (`lock::soft`), built for its own tests
      and, through the `test-passkey` feature, for directord's. The program's tests compile the
      same file with `#[path]`.
    - `UnlockFinish` carries the credential boxed, to keep `Op` small.
    - The server only records `NeedsUnlock` as a refused call for now; step 11 ends the turn.
    - A config whose lock can't be made (no passkey, a server without a domain name) serves
      nothing, as a config that doesn't parse does.
    - A first lock test was flaky: changing the signature's last base64url character sometimes
      made an encoding the strict decoder refused. It now flips a bit in the decoded signature.
11. **The lock, server and web, done.** The relay keeps each line's lock (from `Hello`,
    `Changed`, lock answers and `NeedsUnlock`); `Machine.lock`; `POST /api/machines/{id}/unlock`,
    `/unlock/finish` and `/lock`; New folder on a locked machine is a 423; a turn is refused
    (423) on a machine the server sees as locked, and `NeedsUnlock` mid-turn ends it
    (`CallStep::Locked`) with the reply's later calls not run and a notice. The web: Settings →
    Machines shows the lock with Unlock or Lock now; the composer shows Unlock in place of Send;
    the folder menu offers Unlock.
    - **Changed from the plan's interface:** `Machine.lock` is the machine's own `LockState`,
      with an unlock's seconds counted down on the server's monotonic clock since its report,
      rather than a `MachineLock` with an `until` timestamp. It needs no date formatting on the
      server and compares no clocks; the web shows "11 h 59 m left".
    - The relay counts an unlock down on tokio's clock, so its test runs on a paused clock.
    - The browser check of Unlock is part of the end-to-end run (step 12).
12. **End-to-end check, passed; diff read.**
    - **Found while preparing it (e439728):** a new chat's first turn (`POST /api/sessions`)
      skipped the up-front lock check that a message to an existing chat had. Both now go
      through `check_unlocked`, and the locked-machine test covers the new chat too.
    - **The run:** the QA daemon on `http://localhost:7787` with a fresh data directory and no
      provider keys; a fake Ollama scripting the model's calls (free); the real
      `director-machine` joining it; headless Chrome with a virtual authenticator at 390 px.
      The scratchpad's `e2e-machine-trust.mjs` runs it all; every item passed on the first run:
      1. Password, then Continue with passkey; no login after the password alone.
      2. `join --share <dev> --share C:\` turned the lock on, pinning the passkey by name; the
         machine linked locked with both shares. In the folder menu, Unlock opened it (43,200 s
         left), New folder made `e2e-repo` there and added it, and the chat ran `git init` in it
         through the shell (allowed by hand: no OpenRouter key, so the sentinel left it to me).
      3. After Lock now, Send answered "this chat's machine is locked…" and Unlock took Send's
         place; Unlock there, and the message ran.
      4. `shell off` with no restart: the shell call was refused ("the shell is off on this
         machine"), and `read_file` of `.git/HEAD` in the same reply worked.
      5. A second account, signed up with an invite: 404 for unlock, lock and New folder on the
         first's machine.
      6. Settings → Machines listed both shares and tagged `C:\` "whole drive"; `unshare C:\`
         with no restart: within 3 s the machine reported one share and listing `C:\` was
         refused "isn't shared".
    - **Read the whole diff** (fb43e27..HEAD, deleted lines included): no permission check,
      validation, limit or timeout was removed or loosened. Every new route checks its caller
      beside the route; the two new public ones check their own credential (a sign-in attempt,
      a machine's token). The silence limit on the program's link now runs from the last message
      heard instead of restarting with each 2-second config check.

### Review before pushing

One code review of the whole branch (direct-providers...HEAD) found seven candidates. Fixed, each
with a test that fails without it:

- Waiting passkey ceremonies were capped at 256 across all accounts, so one account could fill
  them and every other account's passkey step answered 503. Now one per account (1a914b1).
- `lock on` said a running machine locks, but kept its unlock when the settings matched, which
  hung on the passkeys' signature counters. The config now records when `lock on` pinned the
  passkeys, so pinning again always locks (94f621d; `LockConfig.pinned_at`, `Lock::new` takes it).
- Lock now left running shells running. Lock now and a new lock stop them (0d50ef9).

Said, not changed: removing a passkey in Settings doesn't remove it from machines' locks, which
trust only what they pinned. The remove form and the README now say to run `lock on` again
(816437a); letting the server tell machines to drop a key is a follow-up below.

Left as they are: while `machine.json` doesn't parse, the web shows the lock as off (every request
says why itself; showing it would need a new `LockState`); a `Changed` read late on a link being
replaced could overwrite the new link's report (the machine closes the old socket before it
reconnects); New folder leaves the folder it made when a directory swapped mid-request fails the
second check (it takes someone already able to write there).

### Not verified

- **Windows isolation** (step 7): Windows Sandbox isn't enabled on TOWER. Whether a `C:\` grant
  reaches a profile folder, and whether the scheduled task needs the batch logon right granted
  by hand, are untested.
- **The systemd unit** for an isolated Linux machine: containers have no systemd.
- **Passkeys on a real phone or Windows Hello,** and on Safari: only Chrome's virtual
  authenticator and the software authenticator signed. The relying party on the public server
  (`director.subash.us`) is untested; nothing here touched it.
- **`passkeys-off` on the deploy kit's server:** the README's command is untested there.
- **A push with the isolated account's own GitHub token:** the container pushed to a local
  repository.
- **Deploying:** not part of this plan; done 2026-11-16, below.

### Deployed 2026-11-16, with your go-ahead

- **Merged** as 3b16de0, a merge commit whose tree is the PR head's (subashc2023/Director#1).
  `pnpm check` passed on it, 632 directord tests among them.
- **Server first:**
  - release `director-0.1.0-3b16de01ee` from `scripts/release-linux.ps1`, its sum checked on
    the box;
  - `upgrade.sh` took `pre-upgrade-20261116T064934Z.db` (schema 32, integrity `ok`), switched,
    and health answered within its 30 s;
  - the live database is at schema 33 with the `passkeys` table.
- **TOWER:**
  - The old program relinked first with `shares=0`, as an old `Hello` reads.
  - The new `director-machine` was relinked once the old one stopped. It read the existing
    `machine.json` unchanged: machine 2, `C:\Users\meeet` and `C:\` (whole drive), shell on,
    lock off.
  - It linked with `shares=2`.
- **After:**
  - public `/api/health` and `/` answer 200;
  - the other sites give deploy day's baseline codes: `subash.us` 200, `app` 307, `api`
    `/healthz` 200, `docs` 200, `pandecta` 307;
  - the journal has no warnings or errors, and 0 restarts.
- **Found:** `upgrade.sh` runs `backup.sh pre-upgrade` as the director user in the caller's
  folder. From `/root`, its pruning `find` warns "Failed to restore initial working directory".
  The snapshot is written before that step, and the hourly timer, which runs from `/`, does the
  real pruning. A `cd /` in `upgrade.sh` would quiet it.
- **Still yours:**
  - The account has no passkey yet, so sign-in is still password only, and join codes on this
    public server need one. Add one in Settings → Account.
  - Then `director-machine lock on` on TOWER pins it.
- **Rollback:** point `current` at `director-0.1.0-893dcdbb66`, which stays in `releases/`, and
  put `pre-upgrade-20261116T064934Z.db` back, as `upgrade.sh`'s own rollback does. Anything
  written since would be lost.

### Follow-ups found while building

- On Windows, a path longer than 260 characters comes back from the OS in its `\\?\` form and
  never matches a share stored in its plain form, so it's refused as not shared (step 2).
- `save` replaces `machine.json` with `std::fs::rename`, not `MoveFileExW` with
  `MOVEFILE_WRITE_THROUGH` as ENGINEERING.md asks for files that must survive a crash; it did
  before this plan too.
- A chat folder that is itself a `.git` directory lets writes inside it skip the `.git`
  protection, since `fs_scope` checks the path below the folder (pre-existing; New folder
  doesn't make this easier, but the folder menu can pick such a folder).
- Removing a passkey reaches no machine: a `Changed`-like message from the server naming keys to
  drop would be safe to obey (it can only take access away), and would end the "run `lock on`
  again" step.
- There's no cap on how many passkeys an account holds; each needs the password and an
  authenticator, but a cap (20, say) would bound the lock's allow list.
- Two flaky tests predate this plan: `http::tests::a_request_logs_its_route_pattern_and_status_never_its_path`
  (tracing's log capture under parallel tests) and
  `tests::stopping_stops_the_turns_ends_the_streams_and_returns` (a timing window under load).
- The plan's Later list stands: `install` support for the dedicated user, changing shares from
  the web with a passkey-signed change, waiting on a lock like an approval, hiding the shell
  tool when it's off, adding a passkey to a machine without the computer.
