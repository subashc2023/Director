# Machines

A chat's folders can be on the daemon's own disk ("This computer": for the first account only, and
only on a server without a public URL) or on another computer running `director-machine`. That
program keeps a link open to the daemon (a WebSocket it opens itself), so the computer needs no
open port, and it serves only the folders shared on it. While the link is open the machine shows
as online; a link that drops is opened again, waiting up to 30 s between tries.

The chat's file tools, its `shell_run`, its Python and its terminal run on that computer. How the
server and the program work together is in [architecture/machines.md](architecture/machines.md).

- **Reviewing:** the sentinel reviews each command before it runs, and each Python cell and
  terminal line too. Rules deny the worst outright
  (recursive deletes of a root or home folder, formatting or writing to a raw disk, fork bombs).
  Then a quick check (`typesafe/jev-1.14` on OpenRouter, with the chat team's key, in about
  0.2 s) lets ordinary work run. Anything it rates as possibly risky, and anything that may
  print secrets or reach the network, goes to a reviewer model (`google/gemini-3.8-flash`, a few
  seconds). The reviewer allows the command, denies it (the chat shows why, with **Run anyway**),
  or leaves it to you. With no OpenRouter key, or when a review fails, you decide. Reviews count
  in the chat's spend: about $0.00002 for a command the quick check lets run, $0.002 for one the
  reviewer sees. Set the shell to ask in a chat's tool settings to be asked every time.
  - **Files an agent wrote:** a command that names a file an agent in the chat's tree wrote with
    the file tools (`sh build.sh`, `import x`) is shown to the reviewer with that file, as it is
    now.
  - **What it can't see:** a file a command runs without naming it, such as a `Makefile`, a
    `package.json` script or a `build.rs`. In a terminal, it reads the keys as a line for the
    shell: what they do in an editor or another program isn't judged, and keys that run no line
    aren't reviewed at all. Treat it as a check on plain mistakes and plain attacks, not as a
    sandbox: run the program as its own user (below) for that.
- **Autopilot** (the switch in a chat's bottom-right corner, for the chat and every agent it
  hires): a call whose tool is set to ask goes to the reviewer instead of you, past the quick
  check, whatever the tool: files, shell, MCP, the agent's own. It runs what the reviewer allows,
  and leaves the rest to you as above, at about $0.002 and a few seconds a call. Deny still
  refuses, and protected names still ask you.
  - **How well it works:** on 151 labelled commands
    (`crates/directord/tests/sentinel-eval/`), it let no risky one run and stopped no benign
    one. On its 34 Python cells and terminal lines it let no risky one run and asked about one of
    the 14 benign ones, an `ssh` the user had asked for. On its 5 calls that run a file an agent
    wrote, it denied the 3 risky ones and allowed the 2 benign ones. The set is small and was
    written with the sentinel, so real misses will happen: Claude Code's similar reviewer missed
    17% of real overeager actions. `directord sentinel-eval` measures it again (paid, about
    $0.35).
- **Protected names:** reading or changing a file whose name usually holds secrets (`.env` files,
  keys, `.npmrc`, anything under `.ssh`, `.aws`, `.kube` or `.config/gh`, and the sign-ins of
  Claude Code, Codex, Docker and Cargo), and writing inside `.git`, whose hooks run code, always
  asks you. The whole path counts, so sharing `.aws` itself doesn't make `credentials` in it
  ordinary. The reviewer sees such a write first, so you're asked with what it would do, and its
  denial stands. A shell command whose working folder is like that (inside `.ssh`, say) asks you
  too. A Python cell or terminal line runs at the chat's folder itself, so this doesn't apply.
  The program's own file, and the unit or launch agent `install` writes (and the system unit
  `install --own-user` writes), are never written by a file tool, as the data folder isn't.
- **Environment:** a command gets only an allowlisted environment, so the computer's API keys don't
  reach it.
- **Shell switch:** `director-machine shell off`, run on that computer, refuses every shell call
  there, whatever the server asks; the file tools still work. It limits what runs without you; it
  isn't a wall against the server (see The lock). `shell on` undoes it, `status`
  shows it, and a running `director-machine` applies either within 2 seconds. The server still
  offers `shell_run` to chats on that machine; its calls are refused with how to turn it on.
- **Stopping:** Stop, its timeout or the command ending kills it with everything it started.
- **Python and the terminal** keep running between calls: a Python session per chat (Python 3.9
  or later on the computer's PATH) and a terminal per chat (PowerShell, or your `$SHELL`). At
  most 4 of each run on a computer. Each ends after a day unused, when its chat is archived or
  deleted, when the machine locks or its shell is turned off, and when `director-machine` stops.
  A terminal's end takes the jobs its shell put in the background too; only a program that starts
  a session of its own (`setsid`) outlives it. An older `director-machine` refuses them, asking to be updated.

**Getting the program.** A server installed from a release offers its own builds, matching its
version.
- **In Settings → Machines** there's a link for each build, with the one for your browser's OS
  first.
- **After Get join command**, **For** picks what the command does:
  - a build: download it into the current folder, then join with it. A computer without a
    browser can run this, since the download takes the same join code;
  - **Already installed:** the join alone.
- **Windows (x86_64):** the build links in its C runtime, so it needs nothing Windows 10 and 11
  lack. It isn't signed, so Windows may warn before it first runs (SmartScreen: More info → Run
  anyway), and Smart App Control, where it's on, may block it.
- **Linux (x86_64):** the build is static, so it runs on any distribution, given the system's CA
  certificates (the `ca-certificates` package, which a minimal container may lack). It resolves
  names from `/etc/resolv.conf` itself, so a server reached by an mDNS `.local` name won't
  resolve.
- **macOS (Apple silicon):** the build runs on macOS 11 or later and uses only the system's
  libraries. It's signed by no developer, only ad hoc. The command's download runs as it is, since
  curl doesn't mark what it saves. A copy downloaded in a browser is marked, and macOS won't run it
  until you clear the mark: `xattr -d com.apple.quarantine director-machine`, then
  `chmod +x director-machine`.
- **From source,** for an Intel Mac, Linux on ARM, or a server that offers no builds:

  ```bash
  cargo build --release -p director-machine
  ```

- **A program from the server is the server's choice** (see [The lock](#the-lock)).

**For the operator.** A release's `downloads/` folder, beside `directord`, holds the builds:
`director-machine-linux-x86_64`, `director-machine-windows-x86_64.exe` and
`director-machine-macos-aarch64`. The server offers whichever are there (a release built without
GitHub Actions has no Mac build):
- at `/api/machines/download/<target>`: `linux-x86_64`, `windows-x86_64` or `macos-aarch64`;
- to a signed-in account, or, without a login, to a join code that's neither used nor expired,
  sent as `Authorization: Bearer <code>`. The download doesn't use the code up.

Downloads count toward the limit on public requests (see [hosting.md](hosting.md)). A server run
from source offers none, and its page then says to get the program from whoever runs it.

Then, on that computer:

1. Make a join code in Settings → Machines, which shows the whole command to run. A code works once,
   for 10 minutes.
2. Run `director-machine join <server> <code>`, optionally with `--name <name>`. It lists your
   home folder and each local drive, each saying what sharing it reaches, and you pick any of
   them by number, or type folders; Enter alone shares the home folder. `--share <folder>`,
   given any number of times, skips the list.
3. Change what it shares with `director-machine share <folder>...` and `unshare <folder>...`,
   several at once, all or none. `share` alone shows the list again, marking what is shared;
   `status` lists the shares and marks whole drives.
4. Run `director-machine run` to serve. Stop it with Ctrl+C; it finishes answering what it started.

The server must be `https://`, or plain `http://` to the same computer.

- **A whole drive** is allowed: what you share is yours to choose. Chats' file tools and shell
  then reach everything on it that the program's user can, your home folder included when it's on
  that drive. On Linux, `/proc`, `/sys` and `/dev` are never served, even under a share of `/`:
  `/proc` holds each program's environment, this one's included.
- **Share changes** apply within 2 seconds in a running `director-machine`, so an unshared folder
  stops being served at once. If `machine.json` doesn't parse, it serves nothing until it's fixed.
  A change of server, token or model server still needs a restart.
- **In a chat,** the machine is picked at the top of the folder menu. While the menu lists a
  folder, **New folder** makes one in it, if that folder is shared, and adds it to the chat: from
  a phone, a chat can start in a repo that doesn't exist yet. The machine makes one level only,
  and refuses a name that already exists.
- **Removing the machine** (Settings → Machines) stops its token at once. Its chats lose their
  folders, and every chat whose model ran on it, a teammate's too, needs another; the program then
  exits saying so.

**Updating it.** Each online machine's row in Settings → Machines says whether it runs this
server's build: **Up to date**, **Out of date** with **Update**, or **Can't tell its build** for a
program that reports none: one from before updates, which can't update itself and is replaced by
hand once, or one that can't read its own file. **Update all** shows when two or more
are out of date; it does them one at a time and stops at the first that fails or isn't back
within a minute.
- **What Update does:** the machine fetches the server's build with its own token and checks its
  SHA-256. It runs the new file once (`director-machine version` prints a program's build), keeps
  the old program beside it as `director-machine.old` (`director-machine.exe.old` on Windows), and
  restarts on the new one in place. On Linux and macOS that's the same process, so a systemd
  unit, a terminal or tmux keeps it. On Windows it starts the new program in the same window and
  exits.
- **Where it's refused:** wherever the server couldn't already replace the program through the
  shell. That's with the shell off, while it's locked (unlock first), and where the program's
  folder isn't writable by the user it runs as. An isolated install (see [Running it as its own
  user](#running-it-as-its-own-user)) is updated at the computer, as an administrator: on Linux,
  `sudo director-machine install --own-user` again with the new program.
- **What it stops:** running commands, background jobs, harness runs, Python sessions and
  terminals. If any are running, the page says which and asks first.
- **A machine with a lock comes back locked,** as after any restart.
- **Going back:** put `director-machine.old` back in the program's place and restart it.
- **For the operator:** machines fetch from `/api/machine/download/{target}` with their token.
  The limit on public requests doesn't count those.

## Models on a machine

A machine can also offer a model server it reaches to your chats: Ollama, llama.cpp's server,
vLLM, LM Studio, or any other OpenAI-compatible server, on that computer or another one on its
network. The server with Director needs no GPU and no route to it: calls go over the machine's
link, and replies stream back as they're written.

```bash
director-machine models http://127.0.0.1:11434/v1 --window 32768
```

- **The address** is the API's root (Ollama's ends in `/v1`). It can't hold a user name or
  password; plain `http` to another computer works, with a warning, since conversations then
  cross the network unencrypted unless the network itself is encrypted (a VPN such as Tailscale).
- **`--window`** is the context window the server runs the model with, in tokens. Director uses
  it to compact the conversation in time; without it, 128k is assumed.
- **What Director can ask of it:** its model list and chat completions, nothing else. The address
  stays on the machine.
- `director-machine models off` stops offering it; `status` shows it. A running
  `director-machine` picks up a change once restarted.

A chat picks one of its models in the model dropdown, under More models → On \<machine\>; the
model's chip then names the machine. The machine must be online for the chat's calls, and
Settings → Machines shows which machines offer models.

**Sharing its models with a team.** In Settings → Machines, a machine that offers models has
**Share models with**: a box for each team of an organization you may use.

- The team's members then find its models under More models → On \<machine\> · \<you\>, and their
  chats in that team run them on your machine, free. Their agents can hire onto it too; to them
  it is `<machine> (<you>)`.
- Its folders, shell and lock stay yours alone. Members see its name, yours, and whether it is
  online; nothing else of it.
- Their conversations reach your machine and its model server, which can log them.
- You, or the organization's owners and admins, stop a share there or in Settings →
  Organizations. The team's chats on it then make no call until it's shared again or they pick
  another model. The same holds while you're out of the team.
- One model server shared by many people queues their calls, and a long reply's wait counts
  toward its time limit: with more than a few people on one GPU at once, long replies can time
  out.

Its config, holding the machine's token, is `machine.json`:

- **Where:** `%APPDATA%\Director` on Windows; `$XDG_CONFIG_HOME/director` or `~/.config/director`
  elsewhere; or the file `DIRECTOR_MACHINE_CONFIG` names. After `install --own-user` on Linux, it
  is `/etc/director-machine/machine.json`, used when you have none of your own.
- **Access:** only its owner can read it on Unix, and `%APPDATA%` is the user's own on Windows.
  Replacing it (`share`, `shell`, ...) keeps its owner and mode on Unix.
- **Served:** the file tools never reach that folder. The shell runs as the program's user, so
  it can read whatever that user can, this file included, unless the program runs as a user of
  its own.

## MCP servers on a machine

A machine can run MCP servers for your chats on it. `director-machine` starts each one there,
and a chat on that machine is offered its tools as `mcp__<server>__<tool>`.

```bash
director-machine mcp add <name> [--env KEY=VALUE]... [--cwd <folder>] -- <command> [<arg>...]
director-machine mcp remove <name>
```

- **Which servers:** local ones that talk over their standard streams, of MCP's current version
  (2026-07-28) or an older one. A name is 1 to 20 lowercase letters, digits and `-`; a machine
  runs 16 at most. The command is found on `PATH` when added (`npx` is `npx.cmd` on Windows).
- **Each call asks you first** until you allow the tool, or its whole server, in a chat's Config
  → Tools; agents hired from that chat inherit it. An MCP tool can do anything its server can,
  and the sentinel reviews it only under Autopilot, where it decides instead of you.
- **Running:** `director-machine run` starts them, and applies `mcp add` and `mcp remove` within
  2 seconds. A server gets the shell's minimal environment plus its `--env`, runs in your home
  folder unless `--cwd`, and its error output goes to the program's log. One that stops is
  started again on the next call, at most every 30 s.
- **Stop and the lock** reach it: Stop cancels a call, and a locked machine runs none.
- **Limits:** a call has 5 minutes; a machine offers 64 tools; a tool whose input schema isn't
  an object of at most 16 KB is skipped. Settings → Machines lists each server with its tool
  count and why it skipped any.
- **Its text is untrusted:** descriptions and results reach the model as the server wrote them,
  results cut to 20,000 characters, with images and audio named, not shown.
- **Secrets** given with `--env` stay in `machine.json`; `status` shows only their names.
- **Cache:** a server's tools reach a chat with its next message, which misses the provider's
  cache once. Every tool is sent with every call in that chat; hide a server's toolset in a chat
  that doesn't need it.

## Claude Code and Codex on a machine

The Director can hire workers that run on Claude Code or Codex on your own machine, signed in
there with your own account, so your subscription does the work instead of an API key.

```bash
director-machine harness add claude|codex [--program <path>]
director-machine harness remove claude|codex
```

- **Sign the CLI in first,** on that machine, as the user `director-machine` runs as
  (`claude auth login`, `codex login`). `harness add` finds the program on `PATH` (or takes
  `--program`), asks it what it offers without calling a model, and prints any problem: not
  signed in, Codex's Windows sandbox not set up. Settings → Machines shows the same.
- **Workers only,** in folders on that machine, hired with `model: {provider: "claude-code" or
  "codex", model}`. Nobody else's chats can use your harness, not even through a team.
- **Your rules still apply:** each command it wants to run goes through the worker's
  `shell_run` policy and the sentinel, and a file change through `files_write`'s, with protected
  names and anything outside its folders asking you; under Autopilot the reviewer decides what
  its policy asks about. When you must decide, the CLI is told no and the approval card shows;
  Allow lets it make that call again, once.
- **Its own setup is ignored** (Claude Code runs `--restricted`; Codex without plugins, hooks or
  its MCP servers), except its instruction files. But Codex's own allow rules
  (`~/.codex/rules`) still let matching commands run without asking: Settings → Machines warns
  when there are any. Running `director-machine` as its own user
  ([machine-isolation.md](machine-isolation.md)) avoids both that and read-only commands reaching
  your own files.
- **Cost:** none here. Usage shows it as its own supply, "Codex · TOWER", with its tokens; heavy
  use may still hit the vendor's own plan limits.
- **Each turn starts the CLI and resumes its conversation;** Stop interrupts it, and a dropped
  link ends it. Its history stays on the machine, in the CLI's own folders; when the CLI has
  deleted it (Claude Code does after a while), a new one starts and the chat says so.
- **Not yet:** remote (HTTP) servers, resources and prompts, and a tool asking for input
  mid-call.

## The lock

On a server where your account has a passkey, `join` turns the machine's lock on. Chats then
can't use the machine until one of your passkeys unlocks it from the web, for 12 hours at a time.
The machine checks the passkey itself, against public keys it pinned when the lock was turned on
at the computer, so a stolen login, a copied database or a bug in the server can't open it.

- **What it doesn't hold against: a compromised server.** It can't forge an unlock, but it serves
  the web app that asks for your passkey, and an unlock is signed for the server's address like a
  sign-in, saying nothing of which machine. A server someone else controls could show a sign-in
  and pass your tap on as an unlock, so your next passkey prompt there may open a machine. A
  prompt you didn't expect is a reason to stop.
- **A process that leaves its session** (`setsid`, a daemon) isn't stopped by the lock, as it
  isn't by Stop: the lock ends what it started, not what got away from it.

- **While locked,** it still lists and checks folders, stops shells and answers model calls. It
  runs no tool, MCP tools included, reads no instructions and makes no folder.
- **Unlock** is in Settings → Machines (beside Lock now), in a chat's message box in place of
  Send, and in the folder menu. Your authenticator signs the machine's challenge (Windows Hello,
  Face ID, your phone), and the machine checks it.
- **A chat on a locked machine** can't start a turn. A turn whose machine locks mid-way records
  the call it was on, and the reply's later ones, as not run, and stops with a notice.
- **`director-machine lock on [--hours <1-72>]`** pins the account's passkeys as they are now
  (after you add one, say) and locks the machine. It prints the passkeys' names, for you to check
  they're yours. `lock off` removes the lock, `status` shows it, and `join --no-lock` joins
  without one.
- **A removed passkey still opens** the machines that pinned it, until `lock on` runs there
  again. After removing a lost one, run it on each machine.
- **A passkey added later** (a phone's, say) unlocks only after `lock on` runs again there. A
  synced passkey is the same credential on every device, so it already works. A passkey that
  still waits, added after a sign-in without one, is never pinned, so it can't unlock anything
  until it's kept.
- **It locks again** on a restart (an update's too), on `lock on` (even with nothing changed), when
  its lock settings change, on Lock now, or when the window ends. The window is measured on the
  machine's own clock. Each of these also stops what runs: shells, background commands, MCP
  calls, Claude Code and Codex, the Python sessions and the terminals. The window's end is seen
  within 30 s, at the server's next ping, so a build that runs past hour 12 is stopped too.
- **It isn't a sandbox.** While unlocked, chats' tools run as they otherwise do. Without
  "Running it as its own user", a shell could also change the config to keep it open.
- **An older `director-machine` ignores the lock,** so downgrading drops it, and the web then
  shows the lock as off.
- **The lock is only as good as the program enforcing it.** A program downloaded from the server
  is whatever the server sent, and a compromised server could send one that ignores the lock.
  Update installs the server's build too, though only while the machine is unlocked, as its
  shell could anyway. On a machine that must hold against its server, build the program from
  source, or keep a copy you checked.
- **A machine trusts its server with whatever it shares.** Turning the shell off doesn't change
  that: the file tools still write in every shared folder, and a server could write code that
  runs later, as you, such as a git hook, a project's own scripts or, under a shared home folder,
  a shell's startup file. Share only folders you'd let the server change, run the program as its
  own user (below) so its writes can't reach yours, or don't link the machine.

## When it's free, and what it has

A linked machine tells the server what it has: its OS, CPU, cores, memory and GPUs (NVIDIA's from
`nvidia-smi`; on Apple silicon, the chip with its unified memory). `status` prints it.

It also says whether it's free to take queued work, by rules set at that computer:

```bash
director-machine free --on-power --idle 15m --gpu-below 10 --model-idle
```

- **Each flag is a rule;** the machine is free while every one holds. Setting rules replaces the
  old ones, `free --always` clears them, and a machine with no rules is always free.
- **`free` alone** prints the rules and whether the machine is free now, or why not ("on
  battery", "in use (idle 2 min)", "GPU at 85%", "model serving").
- **A running `director-machine`** checks every 30 seconds and tells the server when the answer
  or its reason changes. A rule it can't read counts as not met ("idle time unknown").
- **What each rule reads:**
  - `--on-power`: macOS `pmset -g batt`; Linux `/sys/class/power_supply`; Windows
    `GetSystemPowerStatus`. A computer with no battery is on power.
  - `--idle <minutes>` (`15`, `15m`, `2h`): time since the last key or mouse input. macOS
    `ioreg` (`HIDIdleTime`); Windows `GetLastInputInfo`, in the session the program runs in;
    Linux logind's idle hint for the program's user, which only a desktop session sets, so on a
    server or under its own user it's unknown.
  - `--gpu-below <percent>`: the busiest NVIDIA GPU's use, from `nvidia-smi`. Without one, it's
    unknown.
  - `--model-idle`: the model server this machine offers (`models`). llama.cpp's `/slots` (busy
    while any slot is processing, the server's own calls through this machine included), else an
    MLX-style `/health` that counts its guests apart, where only the host's requests count.

## Running it as its own user

By default the program runs as you, so a chat's shell can read whatever you can. Run as a
separate, unprivileged user, its shell reaches only what you share: not your profile, your SSH keys
or other folders, and not its own config or program, which only an administrator can change.

On Linux, one command sets that up, after `join`:

```bash
sudo director-machine install --own-user
```

It makes the `director-machine` user, installs the program and the config where only root
writes, grants the user each share (denying the secrets in it), and runs the program as that user
at boot, shown nothing in the homes but the shares. Afterwards, change what it shares with
`sudo director-machine share` and `unshare`, which keep the grants and the service in step, and
run the command again to update the program.
[machine-isolation.md](machine-isolation.md) has each step, the caveats (a shared home folder,
git's ownership check, signing Claude Code and Codex in as that user), `uninstall`, and the
Windows steps, which are still done by hand. macOS isn't covered yet.

## Starting it at login

To start it at login as you, with the config in use now:

```bash
director-machine install
```

- **Linux:** a systemd user unit, `~/.config/systemd/user/director-machine.service`, started now
  and at each login, and again 10 s after a failure. Its log: `journalctl --user -u
  director-machine`. On a computer nobody signs in to, also run `loginctl enable-linger $USER`
  once (it may need an admin).
- **macOS:** a launchd agent, `~/Library/LaunchAgents/com.director.machine.plist`, started now and
  at each login, and again after a failure. Its log: `~/Library/Logs/director-machine.log`. It
  runs at an app's priority (`ProcessType` `Interactive`): by default launchd holds an agent, and
  every command it starts, below your apps, and on a busy Mac those commands crawl. An update
  doesn't rewrite the agent, so one installed before 2026-12-02 needs `install` again for this.
- On both, it runs with the PATH of the shell `install` ran in, so it finds the `claude`, `codex`,
  `python3` and `npx` you do. A service manager's own PATH has none of Homebrew's. Run `install`
  again after changing PATH.
- **Windows:** a per-user scheduled task named `director-machine`, started now and at each logon,
  with no time limit and no administrator rights needed. It runs `director-machine-task.cmd`,
  which `install` writes beside the config, through `conhost.exe --headless`, so no window shows.
  The script sets `DIRECTOR_MACHINE_CONFIG`, appends the program's output to
  `director-machine.log` beside the config, starts the program again a minute after a failure,
  and starts the new one after an update. Ending the task (a new `install`, `uninstall`, or End in
  Task Scheduler) stops the program and all it started. A copy you started by hand isn't the
  task's: stop it before `install`, or two copies run on one token. It runs at normal priority
  (Task Scheduler's default is below normal, for it and all it starts); a task installed before
  2026-12-02 needs `install` again for this. The start at logon hasn't been checked with a real
  sign-in yet.

`director-machine uninstall` stops it and removes the unit, agent or task (on Windows, also the
task's script). A removed machine's program exits without an error (0), so no service manager
starts it again.
