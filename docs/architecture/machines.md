# Machines, inside

A machine is a computer running `director-machine`. This page covers how the server and the
program work together: the link, what a machine has and when it's free, what runs on the machine,
MCP servers, harness workers, the lock and shared models. Part of the
[architecture map](../ARCHITECTURE.md). Setting a machine up, what it shares, when it's free, its
lock and its updates, as a user sees them, are in [machines.md](../machines.md); running it as its
own user in [machine-isolation.md](../machine-isolation.md).

Code, in `directord`: `machines.rs` and `machines/` (`link`, `folders`, `lock`, `update`,
`sharing`, `own`, and `testing`, the tests' helpers), `relay.rs`, `harness.rs` and `harness/`,
`chat/engine/harness_turn.rs`. In `director-machine`: see [the code](../ARCHITECTURE.md#the-code).

## This computer

A chat's folders can be on the daemon's own disk ("This computer"), for the first account only.
Such a chat names no machine. A server with a public URL offers that disk to nobody
([accounts](accounts.md#organizations-and-teams)).

## The link

- **Who opens it.** `director-machine` keeps a link open to the daemon: a WebSocket it opens
  itself (`/api/machine/link`, on its token), so it needs no inbound port. A link that drops is
  opened again, waiting up to 30 s between tries.
- **Liveness.** The daemon pings it every 30 s and closes it after 75 s of silence.
- **Requests.** A request for a machine waits in the relay (`relay.rs`) until its link takes it to
  write, and its caller waits for the answer, or for a model call's response as the machine
  streams it from its model server.
- **What it serves:** the chats' file tools and shell in the folders shared on it; a model server
  it reaches, as supply; its owner's MCP servers; and its harnesses (below). Only its owner's
  chats use its folders.
- **Its hello** says which build it runs, and what the machine has (below). Update on the Machines
  page has it fetch the server's build on its token, check it, and restart in place (`Op::Update`,
  `director-machine/src/link/update.rs`). A program whose hello names no build (one from before
  updates, or one that can't read its own file) is `Program::Unknown`, and the page says "Can't
  tell its build".
- **Its config** (`machine.json`) is read again every 2 s, so a share change, the shell switch and
  MCP servers apply without a restart; a new server, token or model server needs one
  ([machines.md](../machines.md)).

## What it has, and when it's free

For tickets ([agents](agents.md#tickets)); `hardware.rs` and `free.rs` in `director-machine`.

- **What it has** (`Hardware`), read once at startup and sent in its hello: the OS, the CPU, its
  logical cores, its memory, and each GPU with its memory. The CPU and memory from macOS
  `sysctl`, Linux `/proc/cpuinfo` and `/proc/meminfo`, or Windows' registry and
  `GlobalMemoryStatusEx`; GPUs from `nvidia-smi` where there is one, and on Apple silicon the chip,
  with all the memory its GPU shares. What can't be read is left empty or 0. The server keeps it
  while the link is open (`Relay::hardware`).
- **Its rules** are set at the computer, as its lock is, and kept in `machine.json` (`FreeRules`):
  `director-machine free --on-power --idle 15m --gpu-below 10 --model-idle`. With none it is
  always free (`free --always`). `free` alone prints the rules and whether it is free now, and
  `status` prints them with what it has.
- **Reading them,** only those set; one that can't be read counts as not met:
  - on power: macOS `pmset -g batt`, Linux `/sys/class/power_supply` (no battery is on power),
    Windows `GetSystemPowerStatus`;
  - idle: macOS `ioreg`'s `HIDIdleTime`, Windows `GetLastInputInfo`, Linux logind's `IdleHint`,
    which only a desktop session sets;
  - GPU below: `nvidia-smi`'s use, the highest of the GPUs;
  - model idle: the model server it offers (`director-machine models`), llama.cpp's `/slots` or
    else an MLX-style `/health`.
- **`Free { free, why }`.** A running program checks every 30 s, with its rules as `machine.json`
  has them then, and tells the server when the answer or its reason changes: "on battery", "in
  use (idle 2 min)", "GPU at 85%". A rule known to be unmet is the reason ahead of one that
  couldn't be read.
- **On the server** (`Relay::free`, `Machines::is_free`), a machine is free by what it last said,
  while its link is open. One that never said, as an older program never does, is free while
  online; an offline one isn't ("offline"). The lock doesn't count. A link opening or closing, or
  a `Free`, tells the ticket queue to look again (`Machines::free_changed`).
- **Where it shows:** Settings → Machines, and `GET /api/machines` (`hardware`, `free`,
  `not_free`).

## Kernels and terminals

A chat's Python kernel and terminal run on its machine, which keeps them per chat:

- `kernels.rs` with `kernel.py`; `terminal.rs` over `pty.rs` (ConPTY or openpty), its screen read
  by `vt100`; both in the `owned.rs` table.
- At most 4 of each on a machine. A fifth chat's kernel ends the one idle longest (`Owned::evicting`);
  a fifth terminal is refused, since an idle one may run a server. Each ends after a day unused; with its chat (`Op::EndSessions`
  on archive and delete, a name kept from before `sessions.rs` became `kernels.rs`); on a lock;
  when its shell is turned off; and with the program.
- Stop interrupts a cell; for a send it ends only the wait.

## Scratch folders

Each chat has a folder of its own on its machine for the files it doesn't keep (scripts, test
output, copies), so its agents don't leave them in the shared temp folder (`scratch.rs`):

- **Its name** is the server's random id (`this_server`, made once) and the chat's id, so two
  servers' chats on one machine never share one. The server sends it with each file, shell,
  Python and context op (`scratch`); a machine from before scratch folders ignores it.
- **Where it is:** `director-scratch/<name>` in the machine's temp folder, made on first use. The
  root and the folder are the program's user's alone (0700); one of another user's, or a link, in
  their place is refused.
- **How it's reached:** the file tools, shell and Python take it as one more of the chat's folders,
  after its own, and commands and the kernel get it as their temp folder (`TMPDIR`; `TEMP` and
  `TMP` on Windows). The context load answers with its path, which the chat's part of the prompt
  names ([context](context.md#the-system-entry)); a user's new chat has no id yet, so its next
  checkpoint names it.
- **A cut stream.** A command's result keeps the first and last 4,500 bytes of each stream. A
  longer one goes whole, up to 64 MB, to `output/<call>-<stream>.txt` in the folder, and the cut
  names the file (`shell::Captured`), for `shell_run` and `shell_start` alike.
- **Sweep.** A folder unused for a week (its `.director-used` file's time) is deleted, at the first
  request after the program starts and then once a day, on a thread of its own.

## MCP servers

`mcp__<server>__<tool>`: the tools of an MCP server on the chat's machine.

- **Set up there** by the owner (`director-machine mcp add`). `director-machine` runs each over
  stdio (`mcp_servers.rs`), with a client for both the 2026-07-28 spec and older, handshake-based
  servers (`mcp.rs`).
- **What they offer** the machine reports (`FromMachine::Mcp`), held to its limits again on
  receipt by `mcp_servers::checked`. The daemon keeps it (`machines.mcp_json`), so a machine
  offline keeps its tools offered.
- **Offered** to a chat on that machine after the built-in tools ([tools](tools.md#definitions)).
- **A call** goes as `Op::McpCall` through the machine-tool path in `run_tool`
  (`chat/calls/tool_calls.rs`): marked running, cut by Stop, refused while locked. It asks by
  default ([tools](tools.md#tool-settings)).
- The daemon's own disk runs none.

## Harness workers

A hire on provider `codex` or `claude-code` runs each turn in that CLI on its machine, signed in
there by its owner (`chat/engine/harness_turn.rs`, `harness.rs`).

- **Starting it.** The machine starts the CLI (`director-machine`'s `harness_runs`, `Op::Harness`)
  and passes its JSON lines both ways. One CLI process per turn, resumed by its id
  (`chat_sessions.harness_session`).
- **Speaking it.** The server speaks each protocol, purely, tested on recorded runs: Codex's over
  `codex app-server` JSON-RPC (`harness/codex.rs`), Claude Code's over `claude -p`'s stream-json
  lines (`harness/claude.rs`).
- **Storing it.** The turn stores what it streams as entries (cost 0, its tokens on its last
  reply).
- **Deciding for it.** Each command it wants to run is decided as `shell_run` (policy, then the
  sentinel), and each file change as `files_write`. When the user must decide, the CLI is told no
  and the call waits as any chat's; Allow starts a turn that lets it make that call again, once.
- **Its own history.** The CLI keeps the conversation, so compact, the request view, edit, retry
  and branches are 400s in such a chat.
- **Who.** Workers only, on the account's own machine.
- **Its prompt.** The notes a hire is told, its type's text and the machines are appended to the
  CLI's own prompt at each launch ([wiki](wiki.md#the-directors-notes)).

## Claude Code and Codex transcripts

For memory's imports ([wiki](wiki.md#memory)), `transcripts.rs` in `director-machine`:

- `Op::Transcripts` lists the transcripts under `~/.claude/projects` and `~/.codex/sessions` of
  sessions that ran in a folder the machine shares, by the folder each names.
- `Op::ReadTranscript` reads one of those from a line on, cut down to what was said (the user's
  words without what the program added, the replies, a line a tool call), at most 1 MB an
  answer: one machine's 281 MB of Claude Code sessions read as 1.4 MB. A line still being
  written waits for the next read.
- Both read files, so both wait while the machine is locked. Nothing there writes.

## The lock

On a server where the account has a passkey, joining a machine turns its lock on.

- **Locked,** chats can't use the machine until one of the account's passkeys unlocks it from the
  web, for 12 hours at a time (1 to 72 with `lock on --hours`).
- **The machine checks the passkey itself,** against public keys it pinned when the lock was
  turned on at the computer, so a stolen login, a copied database or a server bug can't open it.
  A waiting passkey is never pinned ([security](security.md#signing-in-anywhere)).
- **A compromised server** can't forge an unlock either. But it serves the page that asks for the
  passkey, and an unlock is signed for the server's address as a sign-in is, so it could ask for a
  sign-in and use the tap as an unlock.
- **What ends a window:** its end, like Lock now, stops what runs. The end is seen within 30 s, at
  the server's next ping.

The rest, from the user's side, is in [machines.md](../machines.md#the-lock).

## Shared models

A machine's owner can share its models with a team of an org they may use
(`PUT` and `DELETE /api/machines/:id/model-teams/:team`). That team's chats may then run their
models on it, over its link and free; its folders, shell and lock stay the owner's.

- **One decider.** `machines::model_access` (`machines/sharing.rs`) alone decides who may run a
  model on a machine, and every model call asks it again (`sessions::settings`). So stopping a
  share, moving a chat to another team, the owner leaving the team, and deleting the team all
  apply from the chat's next call. The chat keeps naming the machine, and goes on if the share
  counts again.
- **Who stops a share:** the owner and the team's managers.
- **What members see:** the team's shared machines (`GET /api/teams/:id/machines`: name, owner,
  online, offers models; never folders, lock, OS or the model server), and one's models for that
  team (`GET /api/machines/:id/models?team=`). The web app's model menu heads them "On gufo · Ana"
  (`model-picker.ts`'s `modelMachines`); Settings → Machines shares them, and each team's row in
  Settings → Organizations stops a share.
- **Removing the machine,** or deleting its owner's account, clears the model machine of every
  chat on it, a teammate's too.

Plans: `plans/organizations-and-machines.md`, `plans/machines-as-supply.md`,
`plans/mcp-on-machines.md`, `plans/subscription-workers.md`, `plans/machine-trust.md`,
`plans/machine-self-update.md`, `plans/shared-machine-models.md`, `plans/robust-tools.md`,
`plans/workspaces-and-tools.md`, `plans/work-queue.md`.
