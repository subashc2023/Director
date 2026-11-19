# Running director-machine as its own user

`director-machine` runs chats' file tools and their shell on your computer. By default it runs as
you, so its shell can read whatever you can: browser profiles, `~/.ssh`, folders you didn't share,
and its own `machine.json`, which holds the machine's token. The machine checks every file tool's
path against what you share, but a shell command is a program, and nothing stops a program from
reading what its user may read.

Running it as a separate, unprivileged user changes that. The operating system then keeps its
shell to what that user may touch: the folders you grant it, its own home, and what every user
may read. This page sets that up on Windows and on Linux. It's done by hand for now; `install`
may do it later.

## What each setup protects

| | Runs as you (the default) | Runs as its own user |
|---|---|---|
| Your profile: browser data, `~/.ssh`, cloud credentials | Readable by its shell | Out of reach, unless a share or a drive grant includes it |
| Folders you didn't share | Readable by its shell | Out of reach, unless that drive's own permissions let every user in |
| `machine.json` (the token, the shares, the shell switch) | Its shell can change it, and the change applies within 2 seconds | Read-only to it: only an administrator changes it |
| The program itself | Its shell can replace it, and so can Update on the Machines page | Only an administrator can: Update is refused, so update it at the computer |
| Its machine token | Readable by its shell | Still readable: the program has to read it. Someone holding it can pose as this machine to the server: see what your chats send it and answer falsely, but not touch the computer. |

**Whole drives.** You may share a whole drive. Its owner's account is then granted that drive,
and its shell reaches everything on it that the drive's permissions let that account reach. The
isolation still protects the other drives, the folders whose own permissions keep the account
out, and the program's own config and program folders, which the steps below cut off from what a
drive grants.

**What this doesn't stop:** code planted in a shared repo that you later run yourself, such as a
git hook, a build script or a `package.json` script. Review changes before you run them. A global
`core.hooksPath` (step 7 on Windows, 5 on Linux) keeps a repo's own hooks from running for you.

**Claude Code and Codex** (`director-machine harness add`) run as the same user. Sign each in as
that user (`claude auth login`, `codex login`, from a shell running as it), so the worker uses
its own sign-in and its own CLI settings. Both CLIs run some commands without asking Director:
Codex anything its own rules (`~/.codex/rules`) allow, and read-only commands. As its own user,
those reach only what that user may; as you, they reach your profile, and your own Codex rules
apply.

## Windows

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
   `DIRECTOR_MACHINE_CONFIG` set. A running program applies them within 2 seconds, and a
   replaced `machine.json` takes the folder's permissions again.

4. **Grant the account what you share,** a folder or a whole drive, with modify rights:

   ```powershell
   icacls 'C:\dev' /grant 'director-machine:(OI)(CI)M'
   icacls 'D:\' /grant 'director-machine:(OI)(CI)M'
   ```

   Windows applies the grant to everything inside that inherits its permissions, which takes
   minutes on a big tree. Do it for each folder or drive you share, and remove it with
   `icacls <folder> /remove director-machine` when you unshare it.

   Granting `C:\` reaches whatever on `C:` inherits from it. Check what that includes with step 9
   before relying on it: a profile folder's own permissions may or may not keep the account out.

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

   The `/*` entry trusts every repository under `C:/dev` (git 2.52's documentation: "all
   repositories under the named directory"); an older git needs each repository listed, or `*`.
   Without it, git refuses repositories you own ("dubious ownership").

   Its push credentials are its own. Give it a fine-grained GitHub token limited to the
   repositories it may push to, which Git Credential Manager keeps in the account's own vault on
   first push, or a deploy key per repository in its `.ssh`. Never copy yours.

7. **You, in a repository the account made** (a New folder plus `git init`). Git now reports
   dubious ownership to you: the account owns it. Read `.git/config` and `.git/hooks` first,
   then trust that one repository:

   ```powershell
   git config --global --add safe.directory 'C:/dev/<repo>'
   ```

   That is git's check doing its job; trusting `C:/dev/*` for yourself would switch it off. To
   keep any repository's hooks from running for you, point your hooks at a folder of your own:

   ```powershell
   git config --global core.hooksPath "$HOME/.git-hooks"
   ```

8. **Start it at boot,** as the account, whether or not anyone is signed in. The task runs a script
   with the loop `install` writes for its own task, and this config and log: it sets the config's
   path, keeps a log, starts the program again a minute after a failure, and doesn't after a
   removed machine's exit (0). `conhost --headless` holds what the script runs, so ending the
   task (`Stop-ScheduledTask`, or End in Task Scheduler) ends the program and all it started.
   Task Scheduler's own restart can't be used: `conhost` exits 0 whatever the program did.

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
   $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero)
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

## Linux

As root (`sudo -i`), with `~you/dev` as the shared folder in the examples:

1. **Create the user:**

   ```bash
   useradd --system --create-home --home-dir /var/lib/director-machine \
       --shell /usr/sbin/nologin director-machine
   ```

2. **Program and config:** the program where only root writes, and the config root's, readable
   by the user's group alone.

   ```bash
   install -m 0755 director-machine /usr/local/bin/director-machine
   install -d -m 0750 -o root -g director-machine /etc/director-machine
   export DIRECTOR_MACHINE_CONFIG=/etc/director-machine/machine.json
   director-machine join https://director.example.com <code> --share /home/you/dev
   chgrp director-machine "$DIRECTOR_MACHINE_CONFIG"
   chmod 0640 "$DIRECTOR_MACHINE_CONFIG"
   ```

   Run `share`, `unshare`, `shell` and `lock` as root the same way from now on. A replaced
   `machine.json` keeps its owner and mode, and a running program applies the change within 2
   seconds.

3. **Grants on what you share:** the user may read and write in it, new files there stay
   editable by both of you, and it may pass through your home without listing it.

   ```bash
   setfacl -R -m u:director-machine:rwX /home/you/dev
   setfacl -R -d -m u:director-machine:rwX,u:you:rwX /home/you/dev
   setfacl -m u:director-machine:x /home/you
   ```

   Sharing `/` is allowed; the user then reaches whatever every user may read, plus what you
   grant it.

4. **A system unit,** `/etc/systemd/system/director-machine.service`:

   ```ini
   [Unit]
   Description=Director machine, as its own user
   After=network-online.target
   Wants=network-online.target

   [Service]
   Type=exec
   User=director-machine
   Group=director-machine
   Environment=DIRECTOR_MACHINE_CONFIG=/etc/director-machine/machine.json
   ExecStart=/usr/local/bin/director-machine run
   # A machine removed on the Machines page exits 0, and isn't started again.
   Restart=on-failure
   RestartSec=10
   NoNewPrivileges=yes
   PrivateTmp=yes
   # Everything read-only but the shares and its own home.
   ProtectSystem=strict
   ReadWritePaths=/home/you/dev /var/lib/director-machine

   [Install]
   WantedBy=multi-user.target
   ```

   ```bash
   systemctl daemon-reload
   systemctl enable --now director-machine
   journalctl -u director-machine
   ```

   List each share in `ReadWritePaths=` too; a share left out is read-only to it.

5. **Git and credentials,** as on Windows (steps 6 and 7), from a shell as the user:
   `runuser -u director-machine -- env HOME=/var/lib/director-machine bash`. Trust the shares
   with `git config --global --add safe.directory '/home/you/dev/*'`.

6. **Check it,** in that shell: `ls /home/you` and `cat /home/you/.ssh/*` are denied, writing
   `/etc/director-machine/machine.json` is denied, and `git -C /home/you/dev/<repo> status`
   works.

## What was checked

On 2026-11-15, the Linux steps 1 to 3 and 5 to 6 ran in a `rust:1.98-trixie` container (Debian
trixie, git 2.47), with a `director-machine` built from this commit and a config written in place
of `join`, since no server ran there. The results are in "Linux, checked" below.

Not checked:

- **The Windows steps.** Windows Sandbox isn't enabled on the computer this was written on, and
  turning it on is a Windows feature change for its owner to make. Steps 1 to 9 follow
  Microsoft's documented commands, but none has run: in particular whether granting `C:\` reaches
  a profile folder (step 4), whether step 8 needs the batch logon right granted by hand, and
  whether its `conhost --headless` runs the script in a task that runs with nobody signed in.
  `install`'s own task, which runs at logon, was checked on 2026-11-19 (`plans/cleanup.md`).
- **The systemd unit** (Linux step 4): a container has no systemd.
- **Pushing with the account's own GitHub token:** the container pushed to a local repository
  instead.

### Linux, checked

The owner `you` had a 0700 home with an SSH key and a repository in `~/dev`, shared as above.

| As `director-machine` | Result |
|---|---|
| `director-machine status` (reads the config) | Works |
| `ls /home/you`, `cat /home/you/.ssh/id_ed25519` | Permission denied |
| Append to `/etc/director-machine/machine.json`, replace `/usr/local/bin/director-machine` | Permission denied |
| `ls /home/you/dev` | Works |
| `git status` in the shared repository, before `safe.directory` | "detected dubious ownership" |
| The same after `safe.directory '/home/you/dev/*'` | Works |
| Write a file in the shared repository | Works; the default ACL gives `you` read and write on it, and `you` could append to it |
| `git init` a new repository there, then `git status` as `you` | "detected dubious ownership" for `you`, as step 7 expects |
| Commit and push to a repository it may write | Works |
| `director-machine run` | Starts, says what it serves, and retries the server, which wasn't there |

As root, `director-machine shell off` and `shell on` each replaced the config, and it stayed
`root:director-machine 0640`. (Until this walkthrough, a replaced config came out `0600`, owned by
whoever ran the command, which would have locked the program out of it; `save` now keeps the
owner and mode, and a running program reads an unusable config again every 2 seconds, so fixing
its permissions by hand is picked up too.)
