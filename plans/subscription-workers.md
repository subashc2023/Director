# Claude Code and Codex as workers

Status: approved 2026-11-17 with all six picks, including the real turns (open question 6).
Built the same day, Codex then Claude Code, both checked end to end with the real CLIs; see
Progress. Both halves are deployed (`director-0.1.0-44fbcc0b01`); machines need the new
`director-machine` to offer Claude Code. It is item 3 of "What else" in `plans/superagent.md`. Items 1
(MCP on machines) and 2 (wake timers) are built and deployed.

## Goal

The Director can hire a worker that runs on **Claude Code** or **Codex** on one of your own
machines, signed in with your own account there, so your subscriptions do the work instead of
your API keys:

- **It runs where you'd run it yourself:** in a folder on your machine, as the user
  `director-machine` runs as, with that CLI's own tools, prompt and context handling.
- **Director drives it and shows it:** the brief goes in as its first message, and what it says
  and does streams into the worker's chat as it happens. You can open that chat, write to it and
  stop it. Its final message goes back to the Director as any worker's report does.
- **Your rules still hold:** each command it wants to run goes through the same policy and
  sentinel as `shell_run`, and anything that needs you shows the usual approval card.
- **The ledger counts it as supply of its own,** "Claude Code · TOWER", with its tokens and no
  dollar cost.

## What's there now

- **A turn is `run_turn` → `drive_turn`** (`chat.rs:2883`, `chat.rs:2951`). `run_turn` then ends
  the turn (`chat_store::end_turn`), queues a hire's report for its hirer (`Chat::report`,
  `chat.rs:2520`) and wakes whoever is next. Only `drive_turn` knows about model calls, so a turn
  that drives something else can replace it alone.
- **Slots:** `drive_turn` takes an agent slot, then the team's, then the server's
  (`Slots::take`, `chat.rs:2973`), and holds them until it returns (4 per team, 3 of them for
  agents, `DIRECTOR_MAX_TURNS` in all).
- **Asking ends the turn.** A call whose policy is Ask, or that the sentinel sends to you, is
  stored as the session's waiting call (`sessions::set_awaiting`) and the turn ends, giving its
  slots back. Nothing waits in memory. `POST /api/sessions/:id/decision` (`Chat::decide`) starts
  a new turn on Allow (`Start::Approved`), answers "Denied by the user." on Deny, and a new
  message answers the call "not run" instead (`chat_store::repair`).
- **The sentinel already allows a repeat once.** "Run anyway" on its denial records an allowance,
  and the same tool with the same arguments, made again in that chat, runs once
  (`sentinel::take_allowance`).
- **Machines already stream.** A call to a machine's model server is `Op::Model`, answered with
  `FromMachine::Head`, binary body frames and `End` (`relay.rs:248`, `Relay::stream`), and
  `ToMachine::Abort` ends it. `Relay::stream` only takes a `ModelCall` today.
- **What a machine allows** (`director-machine/src/protocol.rs`):
  - `director-machine shell off` refuses every command (`protocol.rs:489`);
  - a locked machine runs nothing until unlocked (`needs_unlock`);
  - every path must be inside what it shares (`fs_scope`), and a protected name (`.env*`, keys,
    `.ssh`, …, `fs_scope.rs:43`) asks you first;
  - commands get only an allowlist of environment variables (`shell.rs:49`), and their whole
    process tree is killed when they end (a job object on Windows, a process group on Unix).
- **A dropped link stops nothing on the machine.** Shells and model calls run on and their
  answers go nowhere; only stopping the program cancels them (`main.rs:1596`, `main.rs:1327`).
- **A hire's model** is `agents_delegate`'s `model: {provider, model, on}` or a `tier`
  (`chat/hiring.rs:126`). `on` names one of the account's machines or one shared with its team
  (`agents::model_machine_named`), and every call checks again that the chat may use it
  (`sessions::settings`).
- **Providers are a static registry** (`providers.rs`). The `machine` provider is a machine's
  model server (`Base::Machine`, `Pricing::Free`). About 20 places match on `Base` or `Wire`
  (`inference.rs`, `chat.rs`, `hiring.rs`, `chat_store::native`, `tiers.rs`, `main.rs`).
- **The ledger's supply rows** are keyed by team, provider and machine (`ledger.rs:167`); a free
  provider's calls count as priced at $0.
- **Tool rows render any tool name** with its arguments and result (`conversation.tsx:1404`), so
  `Bash {command}` from Claude Code needs no new web code.

## The vendors' terms

**Anthropic** ([Claude Code legal and compliance](https://code.claude.com/docs/en/legal-and-compliance)):

- Third-party developers may not "offer Claude.ai login into their own applications, or … route
  requests through Free, Pro, Max, or Ultra plan credentials on behalf of their users", nor
  "collect, store, or intermediate Claude.ai credentials or session tokens".
- But this "does not … prevent an end user from signing in to the unmodified Claude Code binary
  with their own Claude subscription, including where a platform hosts Claude Code". A product
  that runs Claude Code must not modify it or remove its sign-in methods, and must not "pay for,
  resell, or intermediate Claude usage" on its users' behalf.
- "Advertised usage limits for Pro, Max, and Ultra plans assume ordinary, individual usage of
  Claude Code and the Agent SDK."
- Secondary reports say headless and Agent SDK use moved to a separate usage pool from June 15,
  2026. I couldn't confirm whether that took effect.

**OpenAI** ([Codex app-server with a ChatGPT plan](https://developers.openai.com/siwc/token-sharing-open-source/codex-app-server)):
the documented path for an app is its own "Sign in with ChatGPT" flow, passing the token to
`codex app-server`. Driving a user's own signed-in Codex on their own machine isn't addressed
there, and I didn't find terms that forbid it.

**So this plan:** runs only the published CLIs, unmodified, on your own machine; never sees,
stores or forwards their sign-in (you sign in on the machine, in the CLI's own flow); never
offers one account's harness to anyone else, not even through a team share; and charges
nothing for what they use. Heavy use may still run into the plans' "ordinary, individual usage"
limits.

## What the CLIs offer (probed on this PC today, no model calls)

Scripts and output are in the scratchpad (`harness-probe/`).

- **Claude Code 2.1.316**, `claude -p --input-format stream-json --output-format stream-json
  --verbose`: JSON lines both ways.
  - **Control requests** go in as `{"type":"control_request","request_id","request":{"subtype"}}`
    and come back as `control_response`. `initialize` answered with the models (id, label,
    effort levels), the version and the account's fields, at no cost. An unknown subtype is
    refused with an error, not a crash.
  - **Permission prompts** come to the driver as `can_use_tool` requests
    (`--permission-prompt-tool stdio`), answered `{behavior: "allow"}` or `{behavior: "deny",
    message, interrupt}`; `interrupt` stops the turn.
  - **`--restricted`:** drops the command-running tools and WebFetch unless `--tools` names
    them, confines the file tools to the working folders (`--add-dir` included), ignores user,
    project and local settings files, and refuses `bypassPermissions`.
  - **Sessions:** `--session-id <uuid>` and `--resume <uuid>`. `--system-prompt-snapshot`, on by
    default, records the appended prompt once per conversation.
  - **The stream** (Agent SDK reference): `assistant` messages carry Anthropic message content
    (text, thinking, `tool_use`), `user` messages carry `tool_result`s, `stream_event`s carry
    deltas (`--include-partial-messages`), and `result` carries the turn's `usage`, `num_turns`,
    `total_cost_usd` and errors.
- **Codex 0.153.4**, `codex app-server`: JSON-RPC lines.
  - **Setup and reads:** `initialize` then `initialized`; `model/list` (models with their effort
    levels); `account/read`; `account/rateLimits/read`. None of these calls a model.
  - **Turns:** `thread/start` takes `cwd`, `sandbox`, `approvalPolicy`, `model` and
    `developerInstructions`; `thread/resume` and `turn/start` (`input`, `effort`) follow, and
    `turn/interrupt` stops a turn.
  - **Approvals** come as server requests: `item/commandExecution/requestApproval` and
    `item/fileChange/requestApproval`.
  - **Events:** `item/started` and `item/completed` (items `agentMessage`, `reasoning`,
    `commandExecution`, `fileChange`, `mcpToolCall`, `contextCompaction`, …), deltas,
    `thread/tokenUsage/updated` and `turn/completed`.
  - **Sandbox:** `workspaceWrite` with `writableRoots` and no network.
  - My earlier probe (2026-09-05, same version) drove whole turns, interrupts and resumes from a
    new process.

## Assumptions

- **You install and sign in to each CLI on the machine yourself,** as the user
  `director-machine` runs as. Under the separate-user setup (`docs/machine-isolation.md`), that
  is that user's own sign-in.
- **A harness worker uses that CLI's tools, not Director's.** It has no wiki, notes, timers or
  hiring. Its brief and its report are how it talks to the Director.
- **It runs in its chat's folders, on the machine that holds them.** The first folder is its
  working folder.
- **Each CLI keeps its own conversation on the machine.** Director stores what it streamed, for
  you to read, and never sends that back.

## Options and picks

### 1. Where a harness fits

- **A runtime field on hires,** beside provider and model. That needs a new field, and every
  model check learns to skip it.
- **A tool that runs one prompt to completion.** `shell_start "claude -p …"` does that today:
  no live transcript, no approvals, no steering. This option adds little.
- **The CLI as a bare model behind Director's own loop.** That uses the subscription as an API,
  which is what Anthropic's terms rule out, and throws the harness away.
- **Two providers, `claude-code` and `codex`, whose "model server" is a CLI on a machine (my
  pick).**
  - A hire names one as it names any model: `model: {provider: "claude-code", model: "opus",
    on: "TOWER"}`.
  - Hiring, the overview's model list, the track record by model, the ledger by provider and
    machine, and the model label all work as they are.
  - `run_turn` sends such a chat's turns to a harness driver instead of `drive_turn`.

### 2. Where the protocol code lives

- **On the machine:** `director-machine` speaks each CLI's protocol and sends Director
  ready-made events. Every protocol fix then needs every machine updated, and fedora still runs
  an older `director-machine` today.
- **On the server (my pick):** the machine starts the CLI and passes its lines both ways
  unchanged, as it passes model calls' bodies today. One module per CLI in `directord`
  (`ARCHITECTURE.md`'s "runtime adapters"), fixed with a server deploy.
  - **What the machine still decides:**
    - which program runs (the path you added);
    - its command line (from a closed set of fields, never text from the server);
    - its working folder (one it shares);
    - whether it may run at all (the shell switch, the lock, 4 at a time).
  - **The trust this gives the server** is what `shell_run` already gives it: it can make the
    CLI run commands in a shared folder, and nothing more.

### 3. How long a CLI process lives

- **One per chat, kept between turns.** It holds memory while idle and dies with a restart
  anyway.
- **One per turn, resumed by its id (my pick):** `claude --resume <uuid>`, Codex
  `thread/resume`. Nothing idles, as `ARCHITECTURE.md` asks ("runs are processes"). The CLI's
  own history on the machine survives a restart of either side.

### 4. Which of its actions Director decides

| The CLI wants to | Director treats it as | Allow | Ask | Deny |
|---|---|---|---|---|
| Run a command (Claude's Bash or PowerShell; Codex `commandExecution` outside what it runs unasked) | `shell_run` with `{command, cwd}` | the sentinel reviews it | asks you | refused |
| Edit or write a file in the folders (Claude's Edit, Write, NotebookEdit; Codex `fileChange`) | `files_edit` / `files_write` | runs (Claude: `acceptEdits`; Codex: the sandbox's writable roots) | asks you | refused |
| Touch a protected name (`.env`, keys, `.ssh`, …) | as the file tools do | asks you | asks you | refused |
| Anything else it asks about (a tool Director doesn't know, Codex's permission or input requests) | — | asks you | asks you | asks you |

- **Bounds before any of that.** Claude Code runs `--restricted`, so its file tools stay in the
  folders, and the machine passes ask rules for the protected names (`--settings`, from
  `fs_scope`'s own list). Codex runs `workspaceWrite` with the folders as writable roots, no
  network, and `approvalPolicy: untrusted`.
- **What neither asks about:** both run some read-only commands without asking (Codex's
  "known safe" list, such as `cat` and `ls`; Claude Code's equivalent). Those never reach the
  sentinel, so they can read anything the machine's user can. Step 1 lists exactly which.
  Running `director-machine` as its own user (`docs/machine-isolation.md`) is what keeps your
  profile out of reach.
- **Shell denied or hidden for the hire** → it can't be a harness worker: both CLIs work by
  running commands.

### 5. When the CLI must wait for you

- **Hold the CLI open until you answer.** The call runs the moment you allow it. But the turn
  keeps its process, and a slot unless it gives it back. A restart or a dropped link loses the
  question, and `Chat::decide` needs a second path for a live turn.
- **End the turn, as Director's own asks do, and redo the call when you allow it (my pick):**
  - The CLI is told no, with `interrupt` (Claude) or `cancel` (Codex), so its turn ends. The
    call is stored as the session's waiting call, and the card shows it as usual.
  - **Allow** starts a harness turn (`Start::Approved`) that resumes the CLI with "You may now
    make that call: `npm test`." The same call (the same command in the same folder, or the
    same file) is allowed once in that turn without review.
  - **Deny,** or a new message, answers it as today. The CLI's next input starts with what
    became of the call.
  - Nothing waits in memory, slots are free while you decide, and a restart loses nothing. The
    cost is one more model step, on the subscription, to make the call again.

### 6. Your own Claude Code and Codex setup

- **Used as in your terminal.** But `-p` skips the folder trust prompt, so a cloned repo's
  `.claude/settings.json` could pre-allow commands (skipping the sentinel) or run hooks at start
  with no review at all.
- **Ignored, except instruction files (my pick).**
  - Claude Code gets `--restricted --strict-mcp-config`: no settings files, hooks, plugins'
    settings or MCP servers.
  - Codex gets `-c` overrides that turn off hooks, plugins and MCP servers.
  - Each still reads its own instruction files (`CLAUDE.md`, `AGENTS.md`) from the folder, as it
    does in your terminal.
  - Step 1 confirms which of these each flag covers.

### 7. Turning a harness on for a machine

- **Offered whenever the CLI is on the PATH.** But a subscription then becomes supply without
  anyone choosing it.
- **The owner adds it (my pick):** `director-machine harness add claude` (or `codex`). It stores
  the program's full path, found on the PATH then or given with `--program`, as
  `director-machine mcp add` stores an MCP server. `harness remove` takes it away, and
  `status` lists it.

### 8. What it costs

- **Tokens, at no dollar cost (my pick).**
  - The CLI's own count of a turn's tokens (Claude's `result.usage`, Codex's
    `thread/tokenUsage`) goes on the turn's last reply, with `cost_nanos` 0.
  - The provider's pricing shows as **subscription**, so budgets and allowances aren't spent and
    never stop it.
  - The sentinel's reviews of its commands still cost what they cost (OpenRouter, the team's
    key), and count against the hirer's budget as they do now.
- **Also storing what the CLI says it would cost at API prices** (Claude reports
  `total_cost_usd`). That's useful once you compare supplies; it's a follow-up.

### 9. Limits

My picks:
- **At most 4 harnesses running per machine,** beside `shell_run`'s 4 and background commands'
  4.
- **A harness turn obeys the chat's turn limits:** the wall time (2 hours by default, with the
  CLI interrupted at the limit), and each reply it streams counts as a call toward the 200.
- **A line from the CLI of more than 8 MiB** ends it with an error.
- **Each stored tool result and reply** keeps at most 20,000 characters, the first and last
  halves, with the cut marked. The CLI keeps them whole.
- **Stop:** the CLI is interrupted, then killed (its whole process tree) after 10 s.
- **A link that drops kills the harnesses it started:** nobody could answer their questions.
  The turn ends with its running call's outcome unknown, as after a restart.

## Interfaces

### Machine (`director-machine`)

New module `harness.rs`:

```rust
/// A CLI the machine can run for a chat.
#[serde(rename_all = "snake_case")]
pub enum HarnessKind { Claude, Codex }

/// What the machine tells the server about one it offers (`FromMachine::Harnesses`).
pub struct HarnessReport {
    pub kind: HarnessKind,
    /// As the CLI reported it ("2.1.316"); empty when it couldn't be asked.
    pub version: String,
    /// Its models, as its own handshake listed them; empty when it couldn't be asked.
    pub models: Vec<HarnessModel>,
    /// Why it can't run now, for its owner: not signed in, the probe timed out after 30 s,
    /// Codex's Windows sandbox isn't set up. Never the account's name or email.
    pub problems: Vec<String>,
}

pub struct HarnessModel {
    /// What `--model` / `model` takes: "opus", "gpt-5.6-terra".
    pub id: String,
    pub label: String,
    /// Its effort levels, e.g. ["low", "medium", "high", "xhigh", "max"].
    pub efforts: Vec<String>,
}

/// How to start a harness. The machine builds the command line from this alone.
pub enum Launch {
    Claude {
        model: String,
        effort: Option<String>,
        session: ClaudeSession,
        /// Appended to Claude Code's own system prompt: the role, who hired it, the report.
        prompt: String,
        /// Edits in the folders run unasked (`acceptEdits`), or each asks (`default`).
        edits: Edits,
    },
    /// `codex app-server`: the thread's settings go over its input.
    Codex,
}

pub enum ClaudeSession { New(Uuid), Resume(Uuid) }
pub enum Edits { Run, Ask }

/// The command line for `launch` in `folders` (pure, so it's tested whole).
pub fn command_line(program: &Path, folders: &[PathBuf], launch: &Launch) -> Vec<OsString>;
```

- **Claude's command line:** `-p --input-format stream-json --output-format stream-json
  --verbose --include-partial-messages --permission-prompt-tool stdio --permission-prompts host
  --restricted --strict-mcp-config --tools <the default set with Bash/PowerShell>
  --permission-mode acceptEdits|default --settings <ask rules for fs_scope's protected names>
  --add-dir <the other folders> --model … [--effort …] --session-id|--resume <uuid>
  --append-system-prompt <prompt>`.
- **Codex's:** `app-server -c <overrides>`, from step 1's findings.
- **The process** runs in the first folder, with the shell's environment allowlist, in its own
  job object or process group, killed whole on Abort, at the end of its link, and when the
  program stops.

Config and commands:
- `machine.json` gets `harnesses: {claude?: {program}, codex?: {program}}`, written only when
  set. An older program ignores it.
- `director-machine harness add claude|codex [--program <path>]`, `harness remove claude|codex`.
  `status` lists each with its version and problems.

### Protocol (`director-machine/src/protocol.rs`)

```rust
Op::Harness { folders: Vec<String>, launch: Launch }
```
- Refused when the harness isn't added here, the shell is off, a folder isn't shared, or 4 are
  running; `NeedsUnlock` while locked.
- Otherwise answered `FromMachine::Started { id }`, then body frames carrying the CLI's output
  (whole lines), then `End { id, error }` when it exits. `error` is `None` for exit 0, else the
  exit status and the last 2,000 bytes of its error output.

```rust
Op::HarnessWrite { harness: u64, line: String }   // answered Answer::Written(bool)
```
- Writes one line to harness `harness`'s input. `false` when it has ended.

The rest:
- `ToMachine::Abort { id }` also ends a harness, killing its process tree.
- `FromMachine::Harnesses { harnesses: Vec<HarnessReport> }` comes after `Hello` once each
  added harness has been asked (in the background, 30 s at most each), and again when the
  config changes.
- An older program refuses `Op::Harness` with its existing "update director-machine" answer, and
  an older server skips `Harnesses` and `Started`.

### Server (`directord`)

- **`relay.rs`:** `Relay::stream` takes an op (`Op::Model` or `Op::Harness`) and waits for its
  beginning (`Head` or `Started`). A structural change on its own; existing tests unchanged.
- **`machines.rs`:** stores each machine's report (`machines.harnesses_json`) as it stores MCP
  servers, so an offline machine's harnesses still list. `Machines::harnesses(machine)` reads
  them.
- **`providers.rs`:** `claude-code` ("Claude Code") and `codex` ("Codex"), with
  `Base::Harness(HarnessKind)`, `Wire::Harness`, no keys, and `Pricing::Subscription` (cost 0,
  shown as subscription). Each `Base`/`Wire` match site gets its arm: models come from the
  machine's report; `ready` checks that the machine is the chat account's own, offers this
  harness and has no problems; request building returns an error, since `run_turn` never sends
  a harness chat there.
- **`harness.rs`, the driver:**

  ```rust
  /// Runs a turn of a chat whose provider is a harness, in `drive_turn`'s place: takes the
  /// slots, starts the CLI on the chat's machine (`Op::Harness`), sends it what it hasn't seen,
  /// stores what it streams as entries, decides what it asks (option 4), and ends when its turn
  /// does, taking what's queued meanwhile as its next input. Stop interrupts it, then aborts it.
  pub async fn drive_turn(chat: &Arc<Chat>, stop: &watch::Receiver<Option<StopReason>>,
      live: &watch::Sender<Live>, start: Start, stats: &mut TurnStats) -> rusqlite::Result<()>;
  ```

  - **What the CLI hasn't seen,** derived from the transcript, never stored twice: every message
    and every result Director wrote (a denial, a "not run") since the harness's last entry, in
    order.
  - **The input for `Start::Approved`** is the allowed call, as option 5 describes.
- **`harness/claude.rs` and `harness/codex.rs`:** pure translation, one per CLI. Each turns a
  line into `Event`s (a reply, its text or thinking delta, a tool result, a question, the turn's
  usage, a compaction, a usage limit, the end with or without an error). Each also writes the
  input lines: the first message, an answer to a question, an interrupt.
  - **Unknown message kinds** are skipped.
  - **A known kind in an unexpected shape** ends the turn with a notice naming the CLI's version,
    so a CLI update that changes its stream fails loudly instead of losing work.
- **`chat.rs`:**
  - `run_turn` calls `harness::drive_turn` when the chat's provider is a harness.
  - A harness chat refuses `POST /compact` (it compacts itself) and `GET /request` (there's no
    request to show) with a 400, and so are editing or retrying an earlier message and moving to
    another branch.
  - Changing a chat's provider between a harness and anything else is a 400; changing its model
    or effort within the harness is fine.
- **`chat/hiring.rs`:** a hire on a harness must be a worker, `on` one of the account's own
  machines (never a share), with its folders on that machine and `shell_run` neither hidden nor
  denied. Each refusal says which and what to do instead.
- **`agents.rs`:** `agents_overview` lists each own machine's harnesses with their models, as
  "subscription, no budget; workers only; runs in the hire's folders on that machine".
- **`ledger.rs`:** `SupplySource::Harness { machine_id, machine, label }`, so the row reads
  "Claude Code · TOWER".

### Database (migration 47)

- `machines.harnesses_json TEXT`: the newest `Harnesses` report.
- `chat_sessions.harness_session TEXT`: Claude's session uuid or Codex's thread id. NULL until
  the first turn starts one; a new one is started, with a notice, when the CLI says it can't
  find it (the machine was wiped, or the CLI's own history was purged).
- Entries need no new columns: replies and tool results are stored as any provider's, with
  `provider`, `model`, `model_machine_id`, `team_id`, the tokens, and `cost_nanos` 0.

### What goes in and comes out

| CLI says | Director stores |
|---|---|
| Claude `assistant` blocks with the same `message.id`; Codex `agentMessage` (with the `reasoning` before it) | one reply: text, thinking, tool calls (`tool_use`'s id, name, input) |
| Codex `commandExecution`, `fileChange`, `mcpToolCall` | a reply with that one call (`shell {command, cwd}`, `apply_patch {changes}`, the MCP tool), then its result |
| Claude `tool_result`; a Codex item's completion | a tool result (`is_error`, the text, cut as in option 9) |
| deltas (`stream_event`, `item/*/delta`) | the live view of the reply in flight |
| `can_use_tool`; Codex approval requests | a decision as in option 4 |
| Claude `compact_boundary`; Codex `contextCompaction` | a notice: "Claude Code compacted its context." |
| a usage limit (Claude `rate_limit_event`, a 429 result; Codex `rateLimitReachedType`) | a notice with when it resets, and the turn ends |
| `result` / `turn/completed` | the turn's tokens on its last reply; an error ends the turn with a notice |

Claude's subagents (`parent_tool_use_id` set) aren't stored apart: their calls still ask through
`can_use_tool`, and their work shows as the Task call and its result.

### API and web

- **`GET /api/machines`:** each of your machines also lists its harnesses (version, models,
  problems). The model menu reads a harness's models from there, so no new route is needed.
- **Settings → Machines:** a line per machine, "Claude Code 2.1.316 · Codex 0.153.4", with any
  problem under it.
- **A harness chat:**
  - its model menu lists only that harness's models on that machine;
  - Edit and Retry on earlier messages, Compact, and the request view are hidden;
  - its label reads "Claude Code · Opus on TOWER".
- **Usage:** the supply row "Claude Code · TOWER" shows tokens, with "subscription" for cost.

### Docs

- `ARCHITECTURE.md`: a harness section under the Director chat; "Runtime adapters" moves from
  planned to built.
- `docs/manual/roles-and-hiring.md` (the Director's own manual): when and how to hire on a
  harness. The manual's test keeps it true.
- `docs/machine-isolation.md`: sign the CLIs in as the machine's user.
- `README`: `director-machine harness add`.

## Tests and the end-to-end check

**Machine (cargo):**
- `command_line` for each `Launch`: `--restricted`, the permission flags, the session flags,
  `--add-dir`, the ask rules made from `fs_scope`'s list, and no text from the server outside
  `prompt`, `model` and `effort`.
- `harness add` stores a full path and refuses a missing program; `remove` and `status`; a
  config without harnesses reads and writes as before.
- **The probe:** recorded `initialize` and `model/list` answers parse into reports. A program
  that hangs is reported as a problem after the timeout.
- **`Op::Harness` is refused** with the shell off, the machine locked, a folder not shared, a
  harness not added, and a fifth running.
- **The pipe,** with a fake CLI (a script the test writes) that echoes its input and exits:
  `Started`, the lines in order, then `End`. A sleeping fake is gone, with its children, after
  Abort and after its link ends.

**Server (cargo):**
- **The translators** read step 1's recorded transcripts (account details scrubbed) into the
  events above: blocks grouped by message, tool results paired with their calls, the usage, a
  compaction and an error. They write input lines byte for byte like the CLI accepted them.
- **The driver,** with a fake machine on a real WebSocket, as the jobs tests do
  (`machines.rs:2560`):
  - **A hire on `claude-code`:** the brief starts the CLI with `New(uuid)` and goes in as its
    input; the streamed lines become entries in order, with tokens on the last reply and cost
    0; the report reaches the hirer.
  - **Ask:** a Bash call under Ask is denied with `interrupt`, the session waits on it, and no
    report goes. **Allow** resumes with the same uuid and the "you may now" input, and that
    command is allowed without review, once; a different command isn't.
  - **The sentinel:** under Allow, a command its local rules deny is answered deny without
    interrupt, and the third in a row ends the turn.
  - **Stop** writes the interrupt, then aborts after the grace. A dropped link ends the turn with
    the running call's outcome unknown.
  - **A message queued during the turn** goes in after `result`, in the same process.
- **Hiring refuses** a manager, a share, folders elsewhere, `shell_run` denied, and a harness
  the machine doesn't offer. Harness chats refuse compact, the request view, editing, and a
  provider switch.
- **The ledger** has a "Claude Code · TOWER" row with tokens and cost 0.
- **The check that fails on revert:** the driver test. Without the branch in `run_turn`, the
  turn goes to `drive_turn`, which refuses a harness provider.

**End to end, free:** a QA daemon on 7787, the fake Ollama as the Director's model, and a
`director-machine` "qa-harness" whose `claude` and `codex` are fake CLIs replaying step 1's
recordings and checking what they're sent. In the browser:
- the Director hires a Claude Code worker;
- its chat streams;
- an approval card appears and Allow works;
- the report arrives;
- Settings → Machines and Usage show it.

Then the same with Codex.

**End to end, real (needs your OK, open question 6):** on TOWER, one Claude Code worker on Haiku
at low effort and one Codex worker on Luna at low effort, each asked to write `hello.txt` in a
scratch folder and run a command that reads it, with you allowing that command on its card.

## Steps

1. **Record** (your OK: it spends a little of each sign-in's usage). Run one short turn of each
   CLI on this PC through the scratch driver, and save the transcripts as test fixtures with
   account details removed. Settle what this plan leaves to it:
   - the exact `--tools` set under `--restricted`, and which settings it ignores;
   - which commands each CLI runs without asking;
   - whether Claude's per-message usage adds up to `result.usage`;
   - Codex's `-c` overrides, and its Windows sandbox readiness;
   - that both start signed in with only the environment allowlist;
   - that `codex.cmd` starts from Rust's `Command`.

   The findings go in this plan's Progress.
2. **Machine: adding a harness.** Config, `harness add/remove`, `status`, the probe, and
   `FromMachine::Harnesses`. Server: migration 47's `harnesses_json` and `GET /api/machines`.
   Web: Settings → Machines.
3. **Relay:** `Relay::stream` takes an op. A refactor; tests unchanged.
4. **Machine: running a harness.** `Op::Harness`, `HarnessWrite`, Abort, the end of a link, and
   the limits.
5. **Server: Claude Code's translator,** pure, tested on the fixtures.
6. **Server: the driver,** with `claude-code` in the registry, `harness_session`, and the 400s.
   Only a test can make a harness chat yet.
7. **Server: hiring and the overview,** which open it to the Director. The ledger row.
8. **Server: Codex's translator, and `codex` in the registry.**
9. **Web:** the harness chat's model menu, label and hidden actions; the Usage row.
10. **Docs.**
11. **The checks:** `pnpm check`, the free end-to-end in the browser, then the real one with your
    OK.

Each step leaves `pnpm check` green.

## Risks, rollback, what you'll see

**Risks:**
- **The vendors' terms or limits.** They can change, and heavy agent use may count as more than
  "ordinary, individual usage". The headless usage pool (unconfirmed) may limit it sooner than
  the terminal would.
- **Read-only commands a CLI runs unasked** never reach the sentinel (option 4). Its user's own
  files are then readable, unless `director-machine` runs as its own user.
- **The CLIs change their streams.** Claude Code updates itself. The translators skip what they
  don't know and stop loudly on what they misread, with the version in the notice, and the fix
  is a server deploy, not a machine update.
- **A dropped link ends a running harness turn** (shells survive one; a harness can't). Its next
  message resumes the CLI's conversation, but whatever command it was running is cut off.
- **A long harness turn holds its slots** for up to the turn limit, as a long Director turn
  does.
- **Codex's Windows sandbox** has failed tools before (`spawn EPERM` under vitest, 2026-09-05).
  The probe reports a sandbox that isn't ready, but a ready one can still refuse a tool a
  command needs.
- **Deleting a chat leaves the CLI's own history on the machine** (`~/.claude/projects`,
  `~/.codex/sessions`). `claude purge` and Codex's own archive remove it.

**Rollback:**
- Every step is a separate commit that reverts cleanly.
- Migration 47 only adds columns. A rollback deploy needs the pre-upgrade snapshot `upgrade.sh`
  takes, as with every migration.
- `machine.json`'s `harnesses` is ignored by an older program.

**What you'll see:**
- Nothing changes until you run `director-machine harness add claude` (or `codex`) on a machine.
  It then appears in Settings → Machines, and in the Director's overview of what it can hire
  with.
- When the Director hires on it, the worker's chat shows Claude Code's own messages and tool
  calls (`Bash`, `Edit`, …) as they happen, with approval cards when a command needs you.
- Usage gets a "Claude Code · TOWER" row, with tokens and "subscription" for cost.
- Each machine updates `director-machine` to offer harnesses. An older one keeps working without
  them.

## Not in this plan

- **The Director or a manager on a harness.** It would need Director's tools inside the CLI. Both
  can take them over the same pipe: Claude Code's in-process MCP servers (`mcp_message` control
  requests) and Codex's dynamic tools (`item/tool/call`). That's the natural next plan.
- **A chat you start yourself on a harness.** You can already write to a harness worker's chat.
- **Tiers that name a harness model.** Tiers serve managers too, which can't run on one yet.
- **Steering mid-turn** (Claude's `priority` messages, Codex's `turn/steer`); for now a message
  waits for the CLI's turn to end.
- **Branching and editing** (Claude's `--fork-session`, Codex's `thread/fork` and
  `thread/rollback`).
- **Picking a running harness back up after a dropped link.**
- **Showing the usage windows** (Codex's `account/rateLimits`, Claude's rate limit events),
  beyond the notice when one is hit.
- **The API-price equivalent** in the ledger (option 8).
- **Web search and fetch** inside the CLIs.

## Open questions (my pick first)

1. **Who may run on a harness:** workers only, or also managers and the Director? The second
   needs Director's tools inside the CLI: its own plan.
2. **The commands a harness asks about:** the sentinel reviews them, as it does `shell_run`'s;
   or each CLI's own judgment decides (Claude Code's `auto` mode classifier, Codex's sandbox),
   which costs nothing on OpenRouter but follows rules other than the rest of Director's.
3. **When it needs you:** end its turn and redo the call when you allow it; or hold it open until
   you answer.
4. **Your own CLI setup** (settings, hooks, plugins, MCP servers): ignored, with instruction
   files still read; or used as in your terminal.
5. **Turning it on:** the machine's owner runs `harness add`; or every installed CLI is offered.
6. **Step 1 and the final check use real turns:** about four short turns in all, two per CLI,
   from this PC's Claude Code and Codex sign-ins. Codex here is signed in on a plan whose usage
   draws on credits. OK to spend them?

## Progress

### Step 1: findings (2026-11-17)

Scripts and raw transcripts are in the scratchpad's `harness-probe/` (`record-claude.mjs`,
`record-codex.mjs`, `codex-turn1.jsonl`, `codex-turn2.jsonl`).

**Claude Code 2.1.316:**
- **This PC's CLI isn't signed in on its own** (`claude auth status` → `"loggedIn": false`; the
  desktop app signs its own sessions in through its environment, which the allowlist drops).
  A turn then ends at once with `result` `is_error: true`, "Failed to authenticate: OAuth session
  expired and could not be refreshed", and no tokens. `claude auth status` is free and prints
  JSON, so the probe uses it for the "not signed in" problem. The real Claude recording waits
  for you to run `claude auth login` on this PC.
- **`--tools`:** `default` combined with a name loads only the names; the list must be explicit.
  Under `--restricted` with only the environment allowlist, `--tools
  Task,Bash,Edit,Glob,Grep,NotebookEdit,PowerShell,Read,Write` loads exactly those (the
  default set adds AskUserQuestion, plan mode, worktrees, cron, WebSearch and others that don't
  fit a worker). There's no TodoWrite tool in this version.
- **Settings:** with `--restricted --strict-mcp-config` and only the allowlist, `system/init`
  lists no MCP servers (`"mcp_servers": []`); 18 skills, 5 agents and three `cc-plugin-*`
  plugins that ship with Claude Code (AGENTS.md reading, telemetry, plugin authoring) still
  load.

**Codex 0.153.4** (two real turns on Luna, low effort: 13,760 and 28,330 tokens; the credit
balance didn't move):
- **Signed in with only the environment allowlist,** and `windowsSandbox/readiness` answers
  `ready` (free).
- **`approvalPolicy: untrusted` asks about everything,** file changes inside the writable roots
  included, and `Get-Content` too (Codex marks it a read in `commandActions`, but still asks).
  So nothing runs unasked on Windows except what the user's own rules allow (below). The
  driver therefore accepts a file change itself when `files_edit`/`files_write` would allow
  it; the paths come from the `fileChange` item's `item/started`, since the request carries
  only `itemId`.
- **The user's own execpolicy rules do apply** (`~/.codex/rules/*.rules`): a command matching
  one of TOWER's 49 "allow" rules (`node --input-type=module -e …`) ran without asking, even
  inside `pwsh -Command`. No config key turns them off; `CODEX_HOME` can't move, since the
  sign-in lives there. So the probe reports a machine's allow rules as a problem ("Codex's own
  rules let N commands run without asking Director"), and the docs say to run
  `director-machine` as its own user, whose Codex has no rules.
- **Overrides at launch:** `-c features.plugins=false -c features.apps=false -c
  features.hooks=false -c notify=[]` take effect (`config/read`). `mcp_servers={}` doesn't remove
  a configured server (layers merge); a server is turned off by name,
  `mcp_servers.<name>.enabled=false`.
- **"cancel"** on a command approval declines it and ends the turn as `interrupted`.
- **Resuming in a new process** (`thread/resume`) works. `thread/tokenUsage/updated`'s `total`
  counts from the process's start, so one process per turn makes its last `total` the turn's
  usage.
- **The command line:** the npm shim is `codex.cmd`; the native program is
  `node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe`.
  `harness add codex` stores the shim found on PATH, and Rust's `Command` runs it (step 2).

### Step 2: adding a harness (built)

- `director-machine harness add claude|codex [--program <path>]`, `harness remove`, and
  `status` lines; `machine.json`'s `harnesses`. `add` probes at once and prints problems and
  warnings, so a CLI that isn't signed in is caught there.
- **Interface change:** `HarnessReport` has `warnings` beside `problems`. A problem means it
  can't run (the server won't hire on it); a warning doesn't stop it (Codex's own allow rules).
- **Codex's MCP servers:** the probe reads them (`config/read`) and the harness runs with each
  turned off by name. Only names that are bare TOML keys can be; others stay on, which the
  owner sees nowhere yet (a follow-up if it ever matters).
- Server: migration 47 (`machines.harnesses_json`, `chat_sessions.harness_session`), the report
  stored checked, and `GET /api/machines`' `harnesses`. Web: Settings → Machines shows each
  harness's version, its problems in red, and its warnings folded.
- Tried for real on a scratch config (`DIRECTOR_MACHINE_CONFIG`): Codex 0.153.4 with the
  49-rules warning, Claude Code 2.1.316 with "isn't signed in here". Probes cost nothing.

### Steps 3 and 4: the relay, and running a harness (built)

- `Relay::stream` takes `impl Into<Op>` (step 3, a refactor), and begins on `Started` as on
  `Head` (status 200).
- The machine's `harness_runs`: `Op::Harness` checks the shell switch, the lock, the folders
  (all shared, all folders, the first is where it runs), the harness offered and probed, the
  launch's plain values, and `MAX_RUNNING` (4); then `Started`, whole lines as body frames, and
  `End` with the exit status and the last 2,000 bytes of its error output.
- **Interface change:** `Op::HarnessWrite`'s `line` is `Option<String>`: `None` closes the CLI's
  input, which is how both CLIs are told they're done (a Codex app-server runs until then).
- Killed whole (job object / process group) on `Abort`, the link's end, the lock, the shell
  turned off, and a line over 8 MiB. The test that a dropped run leaves nothing running uses a
  grandchild that writes a marker; it fails when the tree leaks.

### Step 6: the driver, Codex first (built)

- `chat/harness_turn.rs` drives a harness chat's turn; `run_turn` sends a chat whose provider
  is a harness there. `harness/codex.rs` is the Codex translator (tests replay step 1's two
  recordings). The registry has `claude-code` and `codex`; a Claude Code chat's turn says
  "isn't supported by this server yet" until its translator lands.
- **Found while building:** migration 32's `CHECK (model_machine_id IS NULL OR provider =
  'machine')` can't be relaxed without rebuilding `chat_entries`, so a harness reply stores no
  machine; the ledger takes it from the chat (`chat_sessions.machine_id`), which a harness
  worker can't change (`Chat::update` refuses).
- `Chat::check_ready` for a harness: the chat's machine offers it with no problems
  (`machines::harness_ready`). Compact, the request view, edit/retry and branch moves are 400s
  on a harness chat (`on_harness`), as are switching to or from a harness and moving its machine.
- **Interface change:** no `test-harness` feature: the driver's tests use an in-process fake CLI
  (`Machines::serve_fake_harness`, `fake_codex` in `chat.rs`'s tests).
- The driver test covers the ask → Allow → made-again-once path, tokens on the last reply,
  cost 0, and the 400s; reverting `run_turn`'s branch fails it ("Codex … takes no model calls
  here"). **Still to test:** the sentinel under Allow (a denial, three in a row), Stop's
  interrupt then abort, a message queued mid-turn going in the same process, a dropped link.

### Steps 7, 9 and 10 (built)

- **Step 7** (0e250bd): `agents_delegate` on a harness (workers only; `on` may only name the
  hire's own machine; folders there; `shell_run` neither hidden nor denied; the machine offers it
  with no problems), the overview's `harnesses` per machine, the ledger's `Harness` source
  ("Codex · TOWER", cost shown as "subscription").
- **Step 9** (5b3cd74): the harness chat's model menu (from the machine's report,
  `harnesses.ts`), Edit/Retry/branch switching disabled with "<CLI> keeps its own history.",
  the Context section's note in place of Compact and the request view. **Deviation:** disabled
  with a reason rather than hidden, as busy states already do.
- **Step 10:** README ("Claude Code and Codex on a machine"), ARCHITECTURE (the harness bullet;
  runtime adapters), machine-isolation (sign the CLIs in as the machine's user), the manual's
  hiring section with a checked `agents_delegate` example.

### Step 11: the checks (Codex done)

- `pnpm check`: 904 tests pass, clippy clean, web typecheck and build (0ae4781).
- Driver tests added (79ee176): the sentinel denying a command (declined, the turn goes on,
  nothing waits), a message sent mid-turn reaching the same Codex process after its turn, Stop
  interrupting it. A dropped link isn't tested (it ends the stream; the notice says the outcome
  is unknown).
- **Real end to end with Codex** (scratchpad `e2e-harness.mjs` + `fake-harness-model.mjs`: a QA
  daemon on 7787, a fake Director model, a real Codex 0.153.4 on this PC, Allow clicked in the
  browser): the fake Director hires a Codex worker; Codex writes hello.txt (files_write allows);
  its command waits on the card (no key, so no sentinel review); one Allow and it runs once,
  prints the file, reports; Settings → Machines shows "Codex 0.153.4" with 1 warning; Usage shows
  "Codex · qa-harness" at "subscription". ALL PASS.
- **Found and fixed by it** (0ae4781): Codex wraps each command in its shell and wrapped the
  command it was told to make again a second time, so the allowance never matched and every
  Allow brought another card. Director now decides by the command without Codex's wrapper.
- Real Codex turns spent: 7 in all (2 in step 1, 3 in the run that found the bug, 2 in the
  rerun), more than the "about four" planned, all on Luna. No Claude Code turn ran: its sign-in
  failed before any model call.

**Deploy, 2026-11-17 22:52 UTC, with your go-ahead:** pushed `89b2c63..f135d46`, then deployed
`f135d46` to director.subash.us as `director-0.1.0-f135d466ca` (20.7 MB) by `release-linux.ps1`
and `upgrade.sh`, as for `13d2422` (`deploy/` and `scripts/` unchanged, no new environment
variable).
- **Before:** quiet: no turns or streams, one machine linked (fedora), load 0.14.
- **After:** schema 46 → 47, `quick_check` ok on the live database and on the snapshot
  `pre-upgrade-20261117T225221Z.db` (at 46), no broken foreign key; both new columns there and
  empty. 0 restarts, no warnings or errors; fedora relinked a second after the start. All 120 tries
  of the public `/api/health` (22:52:14 to 22:56:09) answered 200. The page's 10 scripts and styles
  are all in this build, and the chunk with the harness text answers 200. The other sites answered
  200, 307, 404, 200 and 307 at their roots, as before.
- **Rollback:** stop `directord`, put the snapshot back, point `current` at
  `director-0.1.0-13d2422409` and start it (that build refuses schema 47).

### Claude Code (built 2026-11-17, after `claude auth login`)

**Recordings** (scratchpad `harness-probe/record-claude.mjs` with the machine's command line;
fixtures `claude-asks.jsonl` and `claude-allowed.jsonl`, made by `make-fixtures-claude.mjs`,
scrubbed of this PC's agents, skills, account and paths). Claude Code 2.1.316, Haiku, low effort:
- **`acceptEdits` ran `mkdir sub` (Bash) without asking,** so file commands would skip the
  sentinel. In `default` mode it asked before every write and every command (`rm -r sub`, and
  `Get-Content C:\Windows\win.ini`, outside its folder); only read-only commands inside its folder
  (`Get-Content hello.txt`) ran unasked.
- **`--restricted`** refused a file tool's read outside the folder without asking
  (`system/permission_denied`, then an error result). A read of `.env` asked (the machine's ask
  rules).
- **Each `assistant` line is one block** of a message, sharing its id; `tool_use` comes before its
  `can_use_tool`. Thinking text is empty on Haiku 5.5 (`thinking_display: "updates"`).
- **Deny with `interrupt`:** Claude Code answers the call with its own stock text ("The user
  doesn't want to proceed…"), then a user text block, then `result` `error_during_execution`
  (`terminal_reason: "aborted_tools"`), and exits 1 once its input closes.
- **`result.usage`** is the turn's own (it equals `model_usage_since_last_result`);
  `modelUsage` and `total_cost_usd` are the whole conversation's.
- **Resuming** keeps the session id. Resuming one the machine doesn't have (free to try) writes
  a `result` with "No conversation found with session ID: …", no init line, and exits 1.

**Built:**
- `be3f3ae` (machine): **interface change:** `Launch::Claude` loses `edits`; Claude Code always
  runs `--permission-mode default`, so Director decides each edit (by `files_write`'s policy).
- `7d3c7ff`: `harness/claude.rs` and the driver's Claude branch. **Interface additions:**
  `Asked::Read` (a protected name's read, decided as `files_read`), `Event::SessionGone`, and
  `asked_of(call, cwd)` reading Claude Code's stored calls. A conversation that is gone is said
  so and started anew, once, as Codex does. After the driver closes a CLI's input, how it exits
  is logged, not a notice (Claude Code exits 1 after an interrupted turn). A new conversation's
  uuid comes from `getrandom`.
- `77b594d`, found while building it: **a file change outside the chat's folders now asks**
  (before, `files_write`'s Allow let Codex change files anywhere, since Codex applies an allowed
  change outside its sandbox), and a path is read by the machine's rules: on the Linux server, a
  Windows machine's `C:\work\.env` was one name, not `.env`, so it wasn't protected. Shown in the
  release's Rust image (`components: [Normal("C:\\work\\.env")]`); the new tests pass there too.
  Checked by name, not on the disk.
- `281eb56`, found by the end-to-end run: the input after Allow said "`cp …` in C:\…\ws", and
  Claude Code made `cd "C:/…/ws" && cp …`, which didn't match, so Allow brought a second card.
  The input now reads "Make it again now, exactly as it was: `<command>`." and names the folder
  only when the call ran outside the chat's first folder.

**Checks:** `pnpm check` green after `7d3c7ff` (directord 781, director-machine 117 + 17, web
typecheck, checks and build); clippy and the harness tests after `281eb56`. Each new behavior's
test was watched failing with its change reverted: the outside-folder ask, `default` mode, the
exit after an interrupted turn, the new conversation, and the input's wording (both CLIs).

**Real end to end** (`e2e-harness.mjs --claude`, Allow clicked in the browser): the fake Director
hires a Claude Code worker on Haiku; it writes hello.txt (asked, `files_write` allows); its `cp
hello.txt copy.txt && cat copy.txt` waits on the card ("Not reviewed: left to you", no key); one
Allow, and the same command runs once and prints the line; the report reaches the Director;
Settings → Machines shows "Claude Code 2.1.316" with no problems; Usage shows "Claude Code ·
qa-harness", 4 calls, 44,991 input tokens (44,167 cached), cost "subscription". ALL PASS on the
third run: the first brief's command was read-only, so it ran unasked and nothing waited (the
brief now copies the file); the second found the `cd` above.

**Real Claude Code turns spent:** 9, all on Haiku: 4 recording (one cut short by my recorder's
own crash), 5 in the three end-to-end runs.

**Deploy, 2026-11-17 23:55 UTC, with your go-ahead:** pushed `f135d46..44fbcc0`, then deployed
`44fbcc0` to director.subash.us as `director-0.1.0-44fbcc0b01` (20.7 MB) by `release-linux.ps1`
and `upgrade.sh`. No migration; `deploy/`, `scripts/` and the web app unchanged.
- **Before:** quiet: no turns, one stream, one machine linked (fedora), load 0.26.
- **After:** schema 47 on the live database and on the snapshot
  `pre-upgrade-20261117T235534Z.db`, `quick_check` ok on both, no broken foreign key. 0 restarts,
  no warnings or errors; fedora relinked a second after the start. All 120 tries of the public
  `/api/health` (23:55:27 to 23:59:23) answered 200, as did the page's 10 scripts and styles. The
  other sites answered 200, 307, 404, 200 and 307 at their roots, as before.
- **Rollback:** stop `directord`, point `current` at `director-0.1.0-f135d466ca` and start it.
  Both builds are at schema 47, so the database stays as it is.

**Left:** updating `director-machine` on each machine that should offer a harness (fedora and
TOWER are older): it must be `be3f3ae` or later for Claude Code, since older ones still take
`edits`. The box's downloads now carry it.

**Noticed, not changed:**
- A harness chat stores and shows Director's own system prompt ("System prompt · 1 folder"),
  though its CLI never sees it: it gets its own prompt plus `instructions()`.
- `unseen()` takes a stored result that starts with "not run" for Director's own; a CLI command
  whose output starts so, left unanswered by a later reply (only after an interrupt), would be
  given back to the CLI as not made.

### Step 6 notes from before it was built

Done, compiling: `harness.rs` (types, `cut`), `harness/codex.rs` with its tests and fixtures
(not yet declared in `main.rs`), the registry's `claude-code` and `codex` (`Base::Harness`,
`Wire::Harness`, `Pricing::Subscription`, `NotReady::Harness`, `ProviderPricing::Subscription`,
`providers::harness_of`), every match site's arm (a harness takes no model call; priced as
free), and `Chat::update`'s 400s (no switching to or from a harness, no moving a harness
worker's machine). Harness providers drop out of `GET /api/providers` by themselves (`base_for`
fails), and `GET /api/providers/codex/models` should 404 as `machine` does.

Left for step 6: `Chat::check_ready` for a harness (the chat's machine offers it with no
problems; `machines::harnesses` reader again), `Machines::stream` taking an op and `Streamed`'s
id, the `test-harness` feature and `Machines::serve_fake_harness`, `chat/harness_turn.rs` and
`run_turn`'s branch, `harness_session` reads/writes in `sessions`, the 400s for compact, the
request view, edit/retry and branch moves on a harness chat, then the driver tests.

### Server design notes for steps 5 to 8 (decided while building; read before continuing)

- **Modules:** `directord/src/harness.rs` (`Event`, `Cli`, `Opening`, `cut`), `harness/claude.rs`,
  `harness/codex.rs` (pure: a line in, events and lines to write out; fixtures in
  `harness/fixtures/`, made by the scratchpad's `make-fixtures.mjs`, scrubbed). The driver is
  `chat/harness_turn.rs`, beside `chat/hiring.rs`, since it needs `chat.rs`'s private turn
  machinery (`Live`, `Start`, `TurnStats`, slots, `StopReason`).
- **Order changed:** Codex first (its recording exists), then Claude Code once this PC's CLI is
  signed in (`claude auth login`) and recorded. The translator lands with the driver in one
  commit: alone, the binary's dead-code check fails.
- **Stored calls keep the CLI's own names** (Claude `Bash {command, description}`, `Edit`, …;
  Codex `shell {command, cwd}`, `apply_patch {changes}`, MCP tools) and ids, so the transcript
  and the approval card (keyed by call id, `awaiting_approval`) show what the CLI did. Only the
  decision maps them to Director's tools: a command to `shell_run {command, cwd}` (policy, then
  the sentinel), an edit to `files_edit`/`files_write` by path (protected names ask), anything
  else asks.
- **An ask:** the CLI's call is stored as its reply's call first (Claude sends the `assistant`
  `tool_use` before `can_use_tool`; Codex sends `item/started` before its approval request),
  then `sessions::set_awaiting(call id)`, the CLI is answered deny + `interrupt` (Claude) or
  `cancel` (Codex), and the turn ends. `Start::Approved(call_id)` starts a harness turn whose
  input is "You may now make that call: …" and allows that same command in the same folder (or
  that same path) once in that turn, without review. Check what Claude writes as the denied
  call's `tool_result` (step 1's Claude recording) before relying on `unanswered_calls`.
- **Tokens:** the turn's usage (Claude `result.usage`; Codex's last
  `thread/tokenUsage/updated` `total`) goes on the turn's last stored reply (a new
  `chat_store` update); every reply is stored with `cost_nanos` 0.
- **Writes** go `Op::HarnessWrite { harness: <the Op::Harness request id> }`, so `Streamed`
  exposes its id.
- **Codex's opening:** `initialize` → `initialized` → `thread/start` (`cwd`, `sandbox:
  "workspace-write"`, `approvalPolicy: "untrusted"`, `approvalsReviewer: "user"`, `model`,
  `developerInstructions`) or `thread/resume` (`threadId` + the same) → `turn/start` (`input:
  [{type: "text", text}]`, `effort`, `sandboxPolicy: {type: "workspaceWrite", writableRoots:
  <folders>, networkAccess: false}`). Approval answers: `{id, result: {decision:
  "accept"|"decline"|"cancel"}}`. A file change's paths come from its `item/started`.
- **The asked call stays unanswered in Director's transcript:** the driver doesn't store the
  CLI's own result for a call it asked the user about (Codex's `declined` item, Claude's
  `tool_result` for the interrupted call), so `Chat::decide` and `chat_store::repair` answer it
  as for any chat ("Denied by the user.", "not run: the user sent a message …").
- **What the CLI hasn't seen** = the entries after its last stored reply (`kind = 'assistant'`,
  its provider): user messages, and tool results Director wrote, which are exactly those whose
  text is `DENIED_BY_USER` or starts with "not run" (so results stored from a CLI never start
  that way: Codex's are "declined", "applied", "exited with code N"; a sentinel denial tells the
  CLI "Director's sentinel denied this: …"). Input text: each such result as "Your call
  <name> wasn't made: <text>", then the messages, blank lines between.
- **The stand-in for driver tests** is in-process (a fake CLI written in Rust behind
  `Machines::serve_fake_harness`, cfg(test)); the real pipe is tested in the machine crate.
  `Harnesses::offering` is behind the machine crate's `test-harness` feature.
- **The live view:** a new `Live { call: NEXT_CALL.fetch_add(..) }` per reply, deltas appended,
  `entry` set once the reply is stored, as `drive_turn` does.
- **Claude's input:** a user message is `{"type":"user","message":{"role":"user","content":
  <text>},"parent_tool_use_id":null,"session_id":""}`; a decision is `{"type":
  "control_response","response":{"subtype":"success","request_id":…,"response":{"behavior":
  "allow","updatedInput":…}}}` or `{"behavior":"deny","message":…,"interrupt":true|false}`;
  Stop sends `{"type":"control_request","request_id":…,"request":{"subtype":"interrupt"}}`.
