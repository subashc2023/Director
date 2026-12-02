# Running director-machine as its own user

`director-machine` runs chats' file tools and their shell on your computer. By default it runs as
you, so its shell can read whatever you can: browser profiles, `~/.ssh`, folders you didn't share,
and its own `machine.json`, which holds the machine's token. The machine checks every file tool's
path against what you share, but a shell command is a program, and nothing stops a program from
reading what its user may read.

Running it as a separate, unprivileged user changes that. The operating system then keeps its
shell to what that user may touch: the folders you grant it, its own home, and what every user may
read.

- **Linux:** one command does it ([below](#on-linux-one-command)).
- **Windows:** by hand, for now ([Windows](#windows-by-hand)).
- **macOS:** not covered yet; it runs as you.

## What each setup protects

| | Runs as you (the default) | Runs as its own user |
|---|---|---|
| Your profile: browser data, `~/.ssh`, cloud credentials | Readable by its shell | Out of reach, unless a share or a drive grant includes it |
| Folders you didn't share | Readable by its shell | Out of reach, unless every user may read them. On Linux the homes are hidden whole, but for the shares in them |
| `machine.json` (the token, the shares, the shell switch) | Its shell can change it, and the change applies within 2 seconds | Read-only to it: only an administrator changes it |
| The program itself | Its shell can replace it, and so can Update on the Machines page | Only an administrator can: Update is refused, so update it at the computer |
| Its machine token | Readable by its shell | Still readable: the program has to read it. Someone holding it can pose as this machine to the server: see what your chats send it and answer falsely, but not touch the computer. |

**What this doesn't stop:** code planted in a shared repo that you later run yourself, such as a
git hook, a build script or a `package.json` script. Review changes before you run them. A global
`core.hooksPath` keeps a repo's own hooks from running for you ([Git](#git)).

## On Linux: one command

First join as yourself, as [machines.md](machines.md) says, and share what chats should work in.
Install `acl` if `setfacl` is missing (the command says so before changing anything). Then:

```bash
sudo director-machine install --own-user
```

It does, in order:

1. **Checks.** It refuses without root. It takes the first config that exists:
   `DIRECTOR_MACHINE_CONFIG`; yours (`~/.config/director/machine.json` in your home, found from
   the password database, since sudo may set `HOME` to root's); root's own; the system config
   from an earlier run. With none, join first. If your own service is installed (`director-machine
   install` without sudo), it refuses, so two copies never run on one token: run
   `director-machine uninstall` as yourself first.
2. **The user:** `director-machine`, a system user with its own home, `/var/lib/director-machine`,
   and no login shell, unless it exists.
3. **The program:** copied to `/usr/local/bin/director-machine`, `0755`, root's, through a temp
   file and a rename, so a running copy isn't changed under it.
4. **The config:** `/etc/director-machine/machine.json`, its folder `0750` and the file `0640`,
   root's, with the user's group: the user reads it, only root changes it. Your own copy is then
   removed, so one config holds the token.
5. **Grants,** for each share:
   - every file and folder in it gets `u:director-machine:rwX`, and each folder the same as a
     default, with you keeping `rwX` too, so new files either of you makes stay editable by both;
   - links are neither followed nor changed;
   - what the file tools protect (`.ssh`, `.aws`, keys, `.env` files and the like) gets
     `u:director-machine:---`, which counts before "other": a `.env` every user may read stays
     out of its reach, and so do the secrets of a shared home folder;
   - nothing above the share changes: the service is shown the share instead (step 6);
   - a share of `/` is refused: granting the whole filesystem is a decision to make by hand;
   - the user's git trusts the share and the repositories under it (`safe.directory` in its own
     `~/.gitconfig`, when git is installed), since you own them.
6. **The service:** `/etc/systemd/system/director-machine.service`, which runs the program as that
   user at boot, with nobody signed in, and again 10 s after a failure (not after a removed
   machine's exit). It sees `/home`, `/root` and `/run/user` empty but for the shares in them
   (`ProtectHome=tmpfs`, then `BindPaths=` for each), and a closed folder above a share elsewhere
   the same way (`TemporaryFileSystem=`): the user never passes through your home, so nothing else
   in it that every user may read is in reach. It keeps `/usr`, `/boot` and `/etc` read-only
   (`ProtectSystem=full`), and runs
   with the PATH `install` ran with, which under sudo is usually sudo's `secure_path`. Then
   `systemctl daemon-reload`, `enable` and `restart`.

Its log: `journalctl -u director-machine`.

**Afterwards:**

- **Change what it shares with sudo:** `sudo director-machine share <folder>` grants what it adds
  (and grants an already-shared folder again, for files moved in since), and
  `sudo director-machine unshare <folder>` takes the user's entries off what it removes, then
  grants the remaining shares again, in case one was inside another. Either then rewrites the
  unit and restarts the service if what it sees changed, which ends the chats' shells and
  terminals on this machine.
- **The other commands that read or change `machine.json`,** such as `shell`, `lock` and
  `status`, take sudo too: without it they can't read the config, and say to use sudo. A running
  program applies a change within 2 seconds.
- **To update the program,** run `sudo director-machine install --own-user` again with the new
  one: it brings everything up to date and restarts the service. Update on the Machines page is
  refused, since the user can't replace the program.
- **To undo it,** `sudo director-machine uninstall` stops and removes the system service, and
  prints how to remove the rest: the user and its home, the program, the config with the token,
  and the grants. To run the program as yourself again, move the config to
  `~/.config/director/machine.json`, owned by you, and run `director-machine install` without
  sudo.

**Caveats:**

- **A shared home folder** still reaches everything in it but its secrets, and the command warns
  of it. Share the folders the chats work in instead.
- **A secret made after sharing** (a new `.env`) takes the folder's grant like any new file, until
  `sudo director-machine share <folder>` runs again and denies it. The file tools refuse it
  meanwhile; a shell command doesn't.
- **Claude Code, Codex, `python3` and `npx` must be where that user can run them,** such as
  `/usr/local/bin` or `/usr/bin`: a copy in your home (`~/.local/bin`, nvm's folder) is out of its
  reach. A harness added with `--program` in your home needs adding again with the new path.
- **Sign Claude Code and Codex in as that user,** since it runs them with its own sign-in and its
  own CLI settings: `sudo -u director-machine -H claude auth login`, or `codex login` the same
  way. The command prints this.
- **Git:** pushing, and you in a repository the user made, are below ([Git](#git)).

## Git

**The user's push credentials are its own.** Give it a fine-grained GitHub token limited to the
repositories it may push to, or a deploy key per repository in its `.ssh`. Never copy yours. Its
`user.name` and `user.email` are set as that user too, in its own `~/.gitconfig`.

**Trusting the shares.** Git refuses repositories its user doesn't own ("dubious ownership"). The
Linux command adds the entries for the program's user. By hand, as that user:

```bash
git config --global --add safe.directory '/home/you/dev/*'
```

The `/*` entry trusts every repository under that folder (git 2.52's documentation: "all
repositories under the named directory"); an older git needs each repository listed, or `*`.

**You, in a repository the user made** (a New folder plus `git init`): git now reports dubious
ownership to you, since the user owns it. Read `.git/config` and `.git/hooks` first, then trust
that one repository:

```bash
git config --global --add safe.directory /home/you/dev/<repo>
```

That is git's check doing its job; trusting the whole folder for yourself would switch it off. To
keep any repository's hooks from running for you, point your hooks at a folder of your own:

```bash
git config --global core.hooksPath "$HOME/.git-hooks"
```

**Claude Code and Codex** (`director-machine harness add`) run as the same user. Both CLIs run some
commands without asking Director: Codex anything its own rules (`~/.codex/rules`) allow, and
read-only commands. As its own user, those reach only what that user may; as you, they reach your
profile, and your own Codex rules apply.

## Windows, by hand

Run these in an elevated PowerShell (Run as administrator) unless a step says otherwise. Group
names are given by their well-known SIDs (`*S-1-5-32-544` is Administrators, `*S-1-5-18` is
SYSTEM, `*S-1-5-32-545` is Users), so the commands work in any Windows language.

1. **Create the account:** a standard local user, not an administrator. Keep its password in your
   password manager; the scheduled task in step 8 needs it.

   ```powershell
   $password = Read-Host -AsSecureString "Password for director-machine"
   New-LocalUser -Name director-machine -Password $password -PasswordNeverExpires `
       -Description "Runs director-machine"
   Add-LocalGroupMember -SID S-1-5-32-545 -Member director-machine
   ```

2. **Install the program** where only administrators can write, cut off from anything a drive
   grant could add:

   ```powershell
   New-Item -ItemType Directory -Force 'C:\Program Files\Director' | Out-Null
   Copy-Item .\director-machine.exe 'C:\Program Files\Director\'
   icacls 'C:\Program Files\Director' /inheritance:r /grant:r `
       '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX'
   ```

3. **Put the config where the account can read it but not change it,** and join from there:

   ```powershell
   New-Item -ItemType Directory -Force 'C:\ProgramData\Director\logs' | Out-Null
   icacls 'C:\ProgramData\Director' /inheritance:r /grant:r `
       '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' 'director-machine:(OI)(CI)RX'
   icacls 'C:\ProgramData\Director\logs' /grant 'director-machine:(OI)(CI)M'
   $env:DIRECTOR_MACHINE_CONFIG = 'C:\ProgramData\Director\machine.json'
   & 'C:\Program Files\Director\director-machine.exe' join https://director.example.com <code>
   ```

   Run `share`, `unshare`, `shell` and `lock` the same way from now on: elevated, with
   `DIRECTOR_MACHINE_CONFIG` set. A running program applies them within 2 seconds, and a replaced
   `machine.json` takes the folder's permissions again.

4. **Grant the account what you share,** a folder or a whole drive, with modify rights:

   ```powershell
   icacls 'C:\dev' /grant 'director-machine:(OI)(CI)M'
   icacls 'D:\' /grant 'director-machine:(OI)(CI)M'
   ```

   Windows applies the grant to everything inside that inherits its permissions, which takes
   minutes on a big tree. Do it for each folder or drive you share, and remove it with
   `icacls <folder> /remove director-machine` when you unshare it.

   **Whole drives.** Granting a drive reaches whatever on it inherits from it, and its shell then
   reaches everything there that the drive's permissions let the account reach. The isolation
   still protects the other drives, the folders whose own permissions keep the account out, and
   the program's config and program folders, which steps 2 and 3 cut off from what a drive grants.
   Before relying on a grant of `C:\`, check with step 9 whether it reaches your profile.

5. **Toolchains.** Programs installed for all users (Git, Node.js, PowerShell 7, from their
   installers) work as they are. Per-user ones (rustup, the pnpm store, cargo's registry) are
   installed again for the account, from a shell running as it:

   ```powershell
   runas /user:director-machine pwsh
   ```

6. **Git, as the account** (in that `runas` shell):

   ```powershell
   git config --global --add safe.directory 'C:/dev/*'
   git config --global user.name 'Director machine'
   git config --global user.email 'you+director@example.com'
   ```

   Its push credentials: a fine-grained token, which Git Credential Manager keeps in the account's
   own vault on first push, or a deploy key ([Git](#git)).

7. **You, in a repository the account made:** as in [Git](#git), with
   `git config --global --add safe.directory 'C:/dev/<repo>'` and your own `core.hooksPath`.

8. **Start it at boot,** as the account, whether or not anyone is signed in. The task runs a script
   with the loop `install` writes for its own task, and this config and log: it sets the config's
   path, keeps a log, starts the program again a minute after a failure, and doesn't after a
   removed machine's exit (0). `conhost --headless` holds what the script runs, so ending the task
   (`Stop-ScheduledTask`, or End in Task Scheduler) ends the program and all it started. Task
   Scheduler's own restart can't be used: `conhost` exits 0 whatever the program did. `-Priority 4`
   runs it at normal priority; the default, 7, is below normal, and so is everything it starts.

   ```powershell
   Set-Content 'C:\Program Files\Director\director-machine-run.cmd' -Encoding ascii -Value @'
   @echo off
   set "DIRECTOR_MACHINE_CONFIG=C:\ProgramData\Director\machine.json"
   set "DIRECTOR_MACHINE_TASK=1"
   :run
   "%~dp0director-machine.exe" run >> "C:\ProgramData\Director\logs\director-machine.log" 2>&1
   if %errorlevel% equ 0 exit /b 0
   if %errorlevel% equ 75 goto run
   ping -n 61 127.0.0.1 >nul
   goto run
   '@
   $action = New-ScheduledTaskAction -Execute 'conhost.exe' -Argument `
       '--headless cmd.exe /d /c call "C:\Program Files\Director\director-machine-run.cmd"'
   $trigger = New-ScheduledTaskTrigger -AtStartup
   $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -Priority 4
   $credential = Get-Credential director-machine
   Register-ScheduledTask -TaskName 'Director machine' -Action $action -Trigger $trigger `
       -Settings $settings -User director-machine `
       -Password $credential.GetNetworkCredential().Password -RunLevel Limited
   Start-ScheduledTask -TaskName 'Director machine'
   ```

   The program opens its link again by itself whenever it drops. A task that runs as an account
   with a stored password needs that account to have the "Log on as a batch job" right; if
   `Register-ScheduledTask` or the first start says so, grant it in Local Security Policy (Local
   Policies → User Rights Assignment).

9. **Check it,** in the `runas` shell from step 5:

   ```powershell
   Get-ChildItem C:\Users\<you>                          # denied
   Add-Content C:\ProgramData\Director\machine.json x   # denied
   git -C C:\dev\<repo> status                           # works
   git -C C:\dev\<repo> push                             # works, with its own token
   ```

   With `C:\` shared, the first line shows whether the drive grant reached your profile: denied
   means your profile's own permissions keep the account out.

## Linux, by hand

What `install --own-user` does, if you'd rather do it yourself, as root, with `~you/dev` as the
shared folder:

```bash
useradd --system --create-home --home-dir /var/lib/director-machine \
    --shell /usr/sbin/nologin director-machine
install -m 0755 director-machine /usr/local/bin/director-machine
install -d -m 0750 -o root -g director-machine /etc/director-machine
export DIRECTOR_MACHINE_CONFIG=/etc/director-machine/machine.json
director-machine join https://director.example.com <code> --share /home/you/dev
chgrp director-machine "$DIRECTOR_MACHINE_CONFIG"
chmod 0640 "$DIRECTOR_MACHINE_CONFIG"
setfacl -R -m u:director-machine:rwX /home/you/dev
setfacl -R -d -m u:director-machine:rwX,u:you:rwX /home/you/dev
```

- `setfacl -R` grants everything in the share, secrets included; the command denies those
  (`setfacl -m u:director-machine:--- <each>`).
- Sharing `/` is allowed by hand; the user then reaches whatever every user may read, plus what
  you grant it.
- A replaced `machine.json` keeps its owner and mode. Run `share`, `unshare`, `shell` and `lock`
  as root with `DIRECTOR_MACHINE_CONFIG` set, and grant (or `setfacl -R -x`) each share you add or
  remove yourself.
- The unit is the command's (step 6 above): `User=` and `Group=director-machine`,
  `Environment=DIRECTOR_MACHINE_CONFIG=/etc/director-machine/machine.json`,
  `ExecStart=/usr/local/bin/director-machine run`, `Restart=on-failure`, `RestartSec=10`,
  `NoNewPrivileges=yes`, `PrivateTmp=yes`, `ProtectSystem=full`, `ProtectHome=tmpfs`, and
  `BindPaths="-/home/you/dev"` for each share in a home. Then `systemctl daemon-reload` and
  `systemctl enable --now director-machine`. Without the last two, the user needs
  `setfacl -m u:director-machine:x /home/you` to reach the share, and then reads whatever in your
  home every user may read.
- Git and credentials as in [Git](#git), from a shell as the user:
  `runuser -u director-machine -- env HOME=/var/lib/director-machine bash`.

## What was checked

On 2026-12-01, `sudo director-machine install --own-user` under systemd 257 in a privileged
`rust:1.98.1-trixie` container (Debian trixie), with a config written in place of `join`. The
owner `ann` had a `0750` home and shared `~/dev/app` (a repository holding a `0644` `.env` and a
`.ssh` key, and a link to `~/secret`), `/srv/team/app` inside a `0700` `/srv/team`, and
`/opt/open`. `~/dev/other` held another project's `0644` `.env`. Checked as `director-machine`,
inside the running service's own view:

| | Result |
|---|---|
| Read and write in each share; `ann` edits what it made, and it edits what `ann` made | Works |
| `git status` in the shared repository | Works (`safe.directory` set) |
| The share's `.env` and `.ssh` key, `~/dev/other/.env`, `~/secret` (`0755`), the link to it | Permission denied, or not there |
| `ls /home/ann` | Only `dev` |
| `/srv/team/private` | Not there |
| Change the config, replace the program | Refused |
| `sudo share ~/dev/other`, then `unshare` it | Restarts the service each time, with the folder in view, then out of it; sharing it again doesn't restart it |
| A `.env` made after sharing | Readable until `share` runs again, then denied |
| `uninstall` | Stops the service and removes the unit |

Two faults were found and fixed in that run. The first build let the user pass through the
closed folders above a share (`setfacl -m u:director-machine:x`), which let it read `~/secret/x`
and `~/dev/other/.env` by their paths. It also left the secrets out of the grant without denying
them, so a `0644` `.env` stayed readable as "other".

On 2026-11-15, the by-hand Linux steps but the unit ran in a `rust:1.98-trixie` container (Debian
trixie, git 2.47), with a `director-machine` built then and a config written in place of `join`,
since no server ran there. The owner `you` had a 0700 home with an SSH key and a repository in
`~/dev`, shared as above.

| As `director-machine` | Result |
|---|---|
| `director-machine status` (reads the config) | Works |
| `ls /home/you`, `cat /home/you/.ssh/id_ed25519` | Permission denied |
| Append to `/etc/director-machine/machine.json`, replace `/usr/local/bin/director-machine` | Permission denied |
| `ls /home/you/dev` | Works |
| `git status` in the shared repository, before `safe.directory` | "detected dubious ownership" |
| The same after `safe.directory '/home/you/dev/*'` | Works |
| Write a file in the shared repository | Works; the default ACL gives `you` read and write on it, and `you` could append to it |
| `git init` a new repository there, then `git status` as `you` | "detected dubious ownership" for `you`, as [Git](#git) expects |
| Commit and push to a repository it may write | Works |
| `director-machine run` | Starts, says what it serves, and retries the server, which wasn't there |

As root, `director-machine shell off` and `shell on` each replaced the config, and it stayed
`root:director-machine 0640`. (Before that walkthrough, a replaced config came out `0600`, owned
by whoever ran the command, which would have locked the program out of it; `save` now keeps the
owner and mode, and a running program reads an unusable config again every 2 seconds, so fixing
its permissions by hand is picked up too.)

Not checked:

- **`install --own-user` on a real computer:** starting at boot, after the network, with a
  server to reach and Claude Code or Codex signed in as the user.
- **The Windows steps.** Steps 1 to 9 follow Microsoft's documented commands, but none has run:
  in particular whether granting `C:\` reaches a profile folder (step 4), whether step 8 needs the
  batch logon right granted by hand, and whether its `conhost --headless` runs the script in a
  task that runs with nobody signed in. `install`'s own task, which runs at logon, was checked on
  2026-11-19.
- **Pushing with the account's own GitHub token:** the container pushed to a local repository
  instead.
