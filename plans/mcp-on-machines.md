# MCP servers on machines

Status: approved 2026-11-17 with the four picks, built the same day (see Built, at the end),
pushed (`c6089ab`) and deployed as `director-0.1.0-c6089ab8f4` (see Deploy). It is item 1 of "What else" in
`plans/superagent.md`, which also set the shape: MCP servers run on a machine, never on the
server, and only the machine's owner can switch one on.

## Goal

A machine's owner lists MCP servers in that machine's own config. `director-machine` runs each
one over stdio. Their tools are offered to the owner's chats on that machine as
`mcp__<server>__<tool>`, and they run like the file tools: on the machine, behind its lock, and
stopped by Stop. An agent can write an MCP server, but only the owner, at the computer, can add it.

**Done means:**
- A chat on a machine with an MCP server can call its tools.
- By default each call asks you first, and the chat's Config can set a tool to Allow or Deny.
- The end-to-end check below passes on a QA daemon with a joined machine and a fake MCP server.

## What's there now

- **Tools are a fixed list in this build** (`tools.rs` `TOOLSETS` and `specs`). Policies and
  hidden toolsets are checked against that list (`check_policies`, `parse_hidden`).
- **A chat freezes its tools in its system entry** (`plans/append-only-requests.md`):
  - a tool that goes off is told to the model, not removed;
  - a tool that comes on writes a fresh system entry, which is one cache break.
- **A machine runs a call it is sent** (`Op::Run`). It checks the folders and the lock itself,
  and answers `NeedsApproval` when the call has to ask. Stop sends `Op::Cancel`. A call that
  writes is marked running first, so a crash leaves "outcome unknown".
- **The program's config is changed only at the computer.** Every command (`share`, `shell`,
  `lock`) edits `machine.json`, and a running program applies the edit within 2 s
  (`ConfigWatch`). A server can't change it.
- **Hired agents inherit the hirer's tool settings,** narrowed by their type's `tools:` list
  (`agent_types::narrowed`).

## The MCP spec today

The current revision is **2026-07-28**, and it is stateless:
- There is no `initialize` handshake. Every request carries `_meta` with
  `io.modelcontextprotocol/protocolVersion` and `io.modelcontextprotocol/clientCapabilities`,
  both required, and optionally `io.modelcontextprotocol/clientInfo`.
- `server/discover` is a mandatory RPC that returns the server's supported versions.

On stdio, a client that wants to also reach older servers ("legacy", 2025-11-25 and earlier, all
handshake-based) **SHOULD** probe like this:
1. Send `server/discover` first.
2. A `DiscoverResult` or `UnsupportedProtocolVersionError` (-32022) means a modern server.
3. **Any other error, or silence, means a legacy server.** Then fall back to `initialize` and
   `notifications/initialized`. The spec says the fallback must not be keyed to one error code.

**Framing:** one JSON-RPC message per line, with no embedded newlines. stderr is for logs only.

**Shutdown:** close stdin, wait, then kill.

**Tools:**
- `tools/list` is paginated (`nextCursor`).
- `tools/call` returns `content` (text, image, audio, `resource_link`, `resource`), an optional
  `structuredContent`, and `isError`.
- A modern server may answer `resultType: "input_required"` (elicitation). It doesn't if the
  client doesn't declare that capability.
- Annotations such as `readOnlyHint` **MUST** be treated as untrusted.
- There **SHOULD** always be a human in the loop who can deny a call.
- Tool names may contain `.`.

Sources: the spec's versioning, stdio, base protocol and tools pages for 2026-07-28 on
modelcontextprotocol.io.

## Assumptions

- **Stdio servers only.** Remote (Streamable HTTP) servers, resources, prompts, elicitation and
  sampling are later.
- **The owner's machines only.** A team's shared machines are shared for models only, as today,
  and the server's own disk ("this computer") never runs MCP: no tenant code on the server.
- **Secrets an MCP server needs** (an API token) go in `machine.json` as `--env` values. That file
  already holds the link token and is the owner's alone. The values never leave the machine, and
  `status` prints only their names.
- **A server's text is the owner's choice of trust.** Tool descriptions and results reach the
  model as they are, capped in size. That makes them a prompt-injection path, exactly as large as
  the server the owner installed.

## Options

**Client: hand-written (pick) or the `rmcp` crate.**
- We need very little of MCP:
  - the `server/discover` probe and the `initialize` fallback;
  - `tools/list` with pagination;
  - `tools/call` and `notifications/cancelled`;
  - answers to a legacy server's `ping` (empty result) and other requests (-32601).

  That is about 400 lines over the tokio this crate already uses.
- `rmcp` is a broad SDK, mostly about servers. I couldn't confirm which spec revision its
  current release speaks: search results disagree, from 0.16 to a 3.0 beta. It would add a large
  dependency tree to the program installed on every machine.
- So: no new dependency.

**When servers start: at `run` (pick) or on first call.**
- Starting them all when the program starts, and again when the config changes, means the tool
  list is known before any chat needs it, with no wait inside a turn.
- The cost is idle processes all day, which is the owner's choice per server.
- Starting on first call would still need the list known up front. It would also put a slow
  start (an `npx` download) inside someone's turn.

**Default policy for an MCP tool: Ask (pick), or Allow.**
- An MCP tool can do anything its server can: send mail, push code, spend money. Built-in shell
  calls are allowed only because the sentinel reviews each one, and this plan doesn't teach the
  sentinel MCP calls.
- So Ask, as the spec's human-in-the-loop line asks. You set Allow per tool or per server in a
  chat's Config, and agents hired from that chat inherit it.
- *Else:* Allow by default, with no review.

**Where the server keeps a machine's tools: in the database (pick), or only in memory while
the machine is online.**
- If they lived only in memory, every network blip would turn a machine's MCP tools off ("told")
  and back on. Turning them back on writes a fresh system entry, a cache break for every chat on
  that machine.
- Stored, they stay offered while the machine is offline. A call then fails the way a file
  tool's call does when its machine is offline.

## Interfaces

### On the machine (`director-machine`)

**Commands:**

```
director-machine mcp add <name> [--env KEY=VALUE]... [--cwd <folder>] -- <command> [<arg>...]
director-machine mcp remove <name>
```

- `<name>` is 1 to 20 characters: lowercase letters, digits and `-`.
- `add` resolves `<command>` on PATH when it adds it, with PATHEXT on Windows. So `npx` becomes
  its full path, which matters on Windows where `npx` is `npx.cmd`. Adding a name that exists
  replaces it.
- `status` lists each server's name, command and args, and its `--env` names without values.

**`machine.json`** gains a map, written only when it's not empty:

```rust
/// `mcp add`: by name.
#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
mcp: BTreeMap<String, McpConfig>,

struct McpConfig {
    /// As resolved on PATH when added.
    command: PathBuf,
    args: Vec<String>,
    /// Added to the minimal environment shell commands get (`shell::ALLOWED_VARS`).
    env: BTreeMap<String, String>,
    /// Where it runs. Default: the home folder.
    cwd: Option<PathBuf>,
}
```

**`mcp.rs`, the client and the servers.**
- Each server runs as a child in its own process group, or a job object on Windows, as shell
  commands do (`shell.rs`'s `Tree`).
- It is probed as the spec says: `server/discover` with a 5 s wait, then the legacy handshake.
  Then its tools are listed.
- When it exits, the next call to it starts it again, at most once every 30 s. A config change
  restarts the servers that changed and stops the removed ones.
- Shutdown closes stdin, waits 2 s, then kills the tree.
- Its stderr goes to the program's own log, never to the server: it may hold secrets.

**Limits** (anything over is skipped and reported as a problem, not cut silently):
- 16 servers;
- 64 tools a machine;
- an `inputSchema` of 16 KB, which must be `"type": "object"` because providers require it;
- 2,000 characters of a description, cut;
- a line of 16 MB;
- 4 calls at once per server;
- 5 minutes a call;
- 40,000 characters of a result, cut with a note.

**Tool names:** `mcp__<server>__<tool>`.
- Characters outside `[A-Za-z0-9_-]` become `_`, so `admin.tools.list` becomes
  `admin_tools_list`.
- The call still uses the server's own name for the tool.
- A name over 64 characters, OpenAI's limit, or one that collides after mapping, is skipped with
  the reason.

**Results:**
- Text parts are joined.
- An image or audio part becomes `[image/png, 12 KB, not shown]`.
- A `resource_link` becomes its URI. An embedded text resource becomes its text.
- `structuredContent` is used only when there's no text, serialized.
- `isError` becomes the outcome's `is_error`.
- `input_required` and any unknown `resultType` become an error result: "the tool asked for
  input, which Director can't give yet".

**Protocol** (`protocol.rs`):

```rust
// FromMachine, new. Sent after Hello once listing finishes, and whenever it changes. An older
// server skips it, as it skips any message it can't read.
Mcp { servers: Vec<McpServer> },

pub struct McpServer {
    pub name: String,
    pub tools: Vec<McpTool>,
    /// Why it offers nothing, or skipped some: it didn't start, a tool's schema is too large, ...
    pub problems: Vec<String>,
}
pub struct McpTool {
    /// `mcp__<server>__<tool>`, as offered to the model.
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

// Op, new. Answered `Ran`, `NeedsApproval` (unless `approved`: when `ask`), `NeedsUnlock` or
// `Refused`. The machine checks that `tool` is one it lists now.
McpCall { call_id: String, tool: String, arguments: String, ask: bool, approved: bool },
```

- `Op::Cancel` also stops an `McpCall`. It sends `notifications/cancelled`, and the call answers
  that it was stopped.
- `McpCall` waits while the machine is locked (`needs_unlock`). Locking stops running calls, as
  it stops shells.
- `serve` (the server's own disk) answers `McpCall` with `Refused`, as it answers `Model`.

### On the server (`directord`)

- **Migration 40:** `machines.mcp_json TEXT`, the last `Mcp` report.
  - `NULL` means never reported: an older program, which offers none.
  - Written on each `Mcp` message.
- **`Machine`** (`GET /api/machines`, the owner's own machines only) gains:

  ```rust
  pub mcp: Vec<McpServerInfo>,   // name, tools (name + summary), problems
  ```
- **Toolsets:**
  - Each MCP server is a toolset with id `mcp__<server>`, after the built-in ones. A chat
    offered it is on the machine, so it needs no folder.
  - `parse_hidden` and `check_policies` also accept `mcp__…` names of valid syntax. They may not
    exist yet, or may be gone.
- **`ToolSettings::policy(name)`:** an unset MCP tool is **Ask**; others keep `DEFAULT_POLICY`.
- **`offered_tools(settings)`** adds the chat's machine's MCP tools, which `sessions::settings`
  reads with the machine.
  - A server that's gone means its tools are off and told, as today.
  - A new server re-freezes once.
  - Each description is prefixed "From the MCP server <name> on <machine>: ".
- **`run_tool`:** an `mcp__` name it finds in the chat's machine's list follows the machine-tool
  path:
  1. hidden and deny checks;
  2. ask, unless approved;
  3. marked running (all MCP calls count as writing, so a crash says "outcome unknown");
  4. `Op::McpCall`;
  5. Stop sends `Cancel`.

  No sentinel review: with the default Ask, you are the review.
- **`agent_types::narrowed`:** a type with a `tools:` list gets the MCP tools it names. The
  machine's other MCP tools are denied for it.

### Web

- **Machines page:** each machine lists its MCP servers with their tool count, or their
  problems. It is read only, since the config is at the computer.
- **A chat's Config → Tools:** the chat's machine's MCP servers appear after the built-in
  toolsets, with the same show/hide switch and Allow/Ask/Deny pickers. Unset reads Ask.

## Tests and the end-to-end check

**Fail on revert** (each watched failing first):
- **Client** (`mcp.rs`, over in-memory streams):
  - a modern server answers the probe;
  - a legacy server's -32601, another code, and silence each fall back to `initialize`;
  - -32022 retries with a listed version and doesn't fall back;
  - pagination;
  - result mapping;
  - `isError`;
  - `input_required`;
  - a legacy `ping` answered;
  - a line over the cap refused;
  - a cancelled call answers "stopped".
- **Machine** (with `examples/fake_mcp.rs`, a ~100-line std-only fake that `cargo test`
  builds):
  - start, list, call;
  - a crash restarts on the next call;
  - a config edit restarts or stops the right servers;
  - `--env` reaches the child and the program's other variables don't;
  - lock refuses calls and stops running ones;
  - name mapping and skips.
- **Server:**
  - an `Mcp` report is stored;
  - a chat on that machine is offered the tools, and a chat elsewhere isn't;
  - an unset MCP tool asks, Allow runs, Deny refuses;
  - a server removed turns its tools off and tells the model;
  - a server added re-freezes once;
  - a crash while running leaves "outcome unknown";
  - a hire with a typed `tools:` list denies the rest.
- **Web:** typecheck and the check scripts.

**End to end, free** (scratchpad `e2e-mcp.mjs`):
- **Setup:**
  - QA daemon on 7787;
  - a fake Ollama scripted to call `mcp__echo__echo`;
  - a `director-machine` joined with its config in the scratchpad (`DIRECTOR_MACHINE_CONFIG`);
  - `mcp add echo -- <fake_mcp>`.
- **Checks:**
  - the request's tools include `mcp__echo__echo`;
  - the call waits for approval, then runs on approval, and the result is in the transcript;
  - with Allow set, the next call runs without asking;
  - Stop cuts a slow call;
  - lock refuses it;
  - `mcp remove echo` turns the tool off and tells the model.

**Optional, with your OK each:**
- **One real server:** the reference `@modelcontextprotocol/server-everything` through `npx`, to
  see a real server's handshake and schemas. It downloads a package from npm, so it needs your
  OK.
- **One paid call (cents):** Claude or OpenAI given a real MCP schema, to confirm the provider
  takes it as sent.

## Steps

Each is its own commit, and each leaves `pnpm check` and the tests green.

1. **`mcp.rs`, the client only,** over any byte streams, with its tests. Nothing calls it yet.
2. **The machine:**
   - `mcp add/remove`, `status`, and config parsing;
   - the server supervisor and `FromMachine::Mcp`;
   - `Op::McpCall` and `Cancel` and the lock;
   - `examples/fake_mcp.rs`.
3. **The server stores and shows them:** migration 40, the `Mcp` message, and `Machine.mcp`.
4. **The server offers and runs them:** toolsets, policies (Ask by default), `run_tool`,
   `narrowed`, and Stop.
5. **Web:** the Machines page list and the chat's MCP tools in Config.
6. **Docs:**
   - the README's machine commands;
   - ARCHITECTURE;
   - the model's manual (`docs/manual`, the tools page);
   - this plan's progress.

Then the end-to-end check. Push and deploy each need your OK. The deploy also waits on Docker,
and every machine needs the new `director-machine` to offer MCP.

## Risks, rollback, what you'll see

- **A new server re-freezes every chat on its machine once:** one cache miss each, on their next
  message. Removing one is told, with no break.
- **Context size.** 64 tools can add tens of thousands of tokens to every call in a chat on that
  machine. Hiding a server's toolset in a chat stops that for new system entries. Deferred tools
  (item 7 in the superagent plan) are the real fix once it bites.
- **Trust.** A server's descriptions and results are untrusted text in the prompt, and its code
  runs with the owner's permissions. The guards:
  - only the owner adds one;
  - Ask by default;
  - the lock;
  - size caps.

  Nothing checks what a server does.
- **Modern servers' list changes aren't seen** until their restart or a config change: that
  needs `subscriptions/listen`, a follow-up. Legacy servers' `list_changed` is seen.
- **Older pieces:**
  - an older `director-machine` sends no `Mcp`, so it offers none;
  - an older server skips the `Mcp` message.
- **Rollback:** revert the commits. Migration 40 adds a nullable column, which an older build
  ignores.

## Not in this plan

- Remote MCP servers (Streamable HTTP) and their OAuth.
- Resources, prompts, elicitation, sampling and `subscriptions/listen`.
- Images in results reaching the model.
- The sentinel reviewing MCP calls.
- Deferred tools.

## Open questions (my pick first)

1. **Default policy.** *Pick:* Ask. *Else:* Allow with no review.
2. **Start.** *Pick:* every server at `run`. *Else:* on first call.
3. **Client.** *Pick:* hand-written, no dependency. *Else:* `rmcp`.
4. **Scope.** *Pick:* stdio tools only. *Else:* also remote servers now.

All four picks approved 2026-11-17.

## Built (2026-11-17)

Commits, each green on its own: the plan (9d7ad58), the client (73b4d14), a refactor exposing
the shell's process tree (c1ea3a6), the machine (c515b81), the server storing reports (b7e33eb),
offering and running the tools (0f8b2f7), the web (a155d1f), the not-started wording (37a275b),
and these docs.

**Where it differs from the plan above:**
- **-32022 doesn't retry.** This client speaks one modern version, so a server that refuses it
  has nothing to retry with: the error names the server's versions, and there's no fallback.
- **A slow modern server still counts as modern.** One that answers the probe after its 5 s
  (an `npx` download) and then refuses `initialize` is taken as modern by that late answer.
- **Results are cut at 20,000 characters,** the cap every tool's `Outcome` already has, not
  40,000.
- **A report fits one message.** On top of 64 tools, a machine's tools together stay within
  1.5 MB serialized, and each server reports at most 10 problems of 300 characters, so a report
  stays under the 2 MB a server reads in one message. The server applies the same limits on
  receipt (`mcp_servers::checked`).
- **A legacy server's `list_changed`** is read after each call to it, which then lists its tools
  again, rather than watched all the time.
- **Policies are stored against each tool's own default** (`tools::default_policy`): stored
  policies left out entries equal to Allow, which would have turned an MCP tool's Allow back
  into Ask.
- **A chat waits 390 s** for an MCP call: its 5 minutes, and 90 s to start its server again.
- **A hand-edited config's** bad server names, or servers past 16, are logged and not started;
  `mcp add` refuses both.
- **Tests** stand in for a machine's MCP servers on the server side with a test-only hook on
  `Machines::serve_in_process`; the machine's tests start `examples/fake_mcp.rs`.

**Checks:**
- director-machine: 94 + 17 tests; directord: 706 (`run-tests.ps1`); `cargo fmt --check`,
  clippy `-D warnings` on the workspace, the web typecheck, its six check scripts and the build.
- Each behavior was mutated away and its test failed: the client 7 of 7, the machine 12 of 12,
  the server 9 of 9 plus both policy-storage paths, the not-started wording.
- End to end, free (`e2e-mcp.mjs` on QA 7787, `fake-mcp-model.mjs` as Ollama, a joined
  `director-machine` running `fake_mcp` as `echo`): ALL PASS, 21 checks. `mcp add`, a bad name
  refused, `status` showing the env name only; Machines listing `echo` with its 6 tools (a dotted
  name mapped); the request offering `mcp__echo__echo` "From the MCP server echo on qa-mcp: ...";
  the call waiting, running once approved; allowed, running without asking; Stop cancelling a
  60 s call in 114 ms; `mcp remove` emptying Machines, and the next request telling the model the
  tools are off.
- Browser, on the same QA daemon: Config → Tools lists `echo` tagged MCP after the built-in
  toolsets, its unset tools reading Ask and the allowed ones Allow; Settings → Machines shows
  "MCP echo · 6 tools", and a command that isn't a server under "1 problem".

**Not verified:**
- The Unix code paths (`Tree::led_by`, `process_group`) weren't compiled here: the Linux build
  needs Docker, which is broken on this PC. (They compiled without warnings in the release build
  below, but no MCP server has run under a Linux machine.)
- A real MCP server (`@modelcontextprotocol/server-everything` through `npx`) and a paid call
  with a real schema: both optional, each needing your OK.
- A legacy (handshake) server as a process: the fallback is tested over in-memory streams only.
- The lock end to end: the QA account has no passkey; the machine's tests cover it with the soft
  passkey.

**Deploy, 2026-11-17 16:20 UTC, with your go-ahead:** `c6089ab` to director.subash.us as
`director-0.1.0-c6089ab8f4` (19.8 MB), by `release-linux.ps1` and `upgrade.sh`, as for `4159b97`.
It also carries the Director rename (`b0c84e7`), which changes no stored value.
- **Before:**
  - Docker started once the folders holding its stuck sockets were renamed aside: `run` became
    `run.stale-20261117b` and `docker-secrets-engine` became `docker-secrets-engine.stale-20261117`,
    both under `%LOCALAPPDATA%`. Nothing was deleted.
  - The release script's exit-code check (`6aeb7b7`) ran against a working Docker for the first
    time. The build took 87 s with no warnings.
  - The box was quiet: no turns or streams, load 0.5, and one machine linked (3, "fedora").
    `deploy/` hadn't changed since `4159b97`, and migration 40 is the only one.
- **The run:**
  - The sum checked on the box. `upgrade.sh` took `pre-upgrade-20261117T162052Z.db`.
  - The old daemon stopped at 16:20:52.315 and the new one listened at .463. Fedora relinked at
    53.836.
  - The script pruned the oldest release (`a64eb64f61`).
- **After:**
  - The schema is 40, and `quick_check` is ok on the live database; the snapshot is at 39 and ok.
  - The startup line offers both `director-machine` downloads from this release.
  - 0 restarts, and 0 warnings or errors.
  - From TOWER, all 100 tries of the public `/api/health` (16:20:44.9 to 16:22:18) answered 200
    across the restart.
  - The live page's 8 scripts are all in this build. Its chunk with the Machines page's MCP list
    (`shell-main-DDKLebuw.js`) answers 200.
  - The other sites answered 200, 307, 404 and 200 at their roots, as at the last deploy.
- **Machines:**
  - TOWER (machine 2) wasn't running. Its `target\release\director-machine.exe` was rebuilt from
    `c6089ab`, so its next `run` offers MCP.
  - Fedora (machine 3) still runs its older build. It keeps working but offers no MCP servers
    until it gets this release's download.
- **Rollback:** stop `directord`, put `pre-upgrade-20261117T162052Z.db` back as the database,
  point `current` back at `director-0.1.0-4159b97a44` and start it, as `upgrade.sh`'s own rollback
  does. The older build refuses schema 40, so it needs the snapshot, and anything written since
  16:20:52 UTC would be lost.
