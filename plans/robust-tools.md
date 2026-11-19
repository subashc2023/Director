# Robust tools: a terminal, a Python session, the web, cheap fan-out, compacting on demand

Status: **approved 2026-11-17 with every pick; built 2026-11-18, steps 1 to 14; the paid eval
passed; pushed and deployed 2026-11-18.** The real Tavily search waits for approval, and machines
need the new `director-machine` for Python and the terminal. Progress is at the end.

## Goal

Your items 1 and 4 from "what's next", and the last gap in item 5:

- **Robust tools (1)**, as your Pi setup has them:
  - code mode: a persistent interpreter whose data stays out of the model's context;
  - cheap fan-out: one small model call per item, over many items;
  - web search and fetch.

  Automatic review of diffs and choosing models by graded results come in a later plan. They
  build on fan-out and on the track record.
- **A Terminus-style terminal (4):** an agent types into a real terminal and reads the screen, so
  it can drive what `shell_run` can't: REPLs, prompts, `ssh`, debuggers, full-screen programs.
- **Compacting on demand (5):** the model compacts its own context at a natural break, as Pi's
  `compact_context` does.

## What exists today (checked in the code)

- **Tools** come in toolsets (`tools.rs:462`): usage, history, wiki, notes, files, shell, agents
  and wake, plus whatever MCP servers a machine runs.
- **The shell can't be interactive, and nothing persists between calls.**
  - `shell_run` gets no input (`Stdio::null()`, `shell.rs:307`). It is killed with everything it
    started when it ends.
  - `shell_start` runs a command in the background until it exits (`jobs.rs`).
  - Neither keeps a process the next call can talk to.
- **The sentinel reviews every `shell_run` and `shell_start` call before it runs**
  (`chat.rs:4130`). It sees your messages and the call, never tool output (`sentinel.rs:18`).
- **Compaction** runs when the context nears the model's window (`chat.rs:3166`), or when you
  press Compact (`Chat::compact`, `chat.rs:2098`). The model can't ask for it.
- **No built-in web tools.** An MCP server on a machine could add some.
- **Keys** are saved per team, in slots that belong to model providers (`providers.rs:37`,
  `keys.rs`). There's no slot for a service that isn't a model provider.
- **Spend** is added up from three things:
  - each model call's cost, on its chat entry. A tool result can't carry a cost (its CHECK,
    `db.rs:552`);
  - the sentinel's reviews, in `tool_reviews`;
  - a deleted chat's spend, folded into `deleted_spend`.

  Six places add these up: `budget.rs:242`, `agents.rs:907`, `orgs.rs:948`, `ledger.rs:162`,
  `sessions.rs:992` (the delete) and `sessions.rs:1402`.
- **New machine requests degrade cleanly.** An older `director-machine` answers a request it
  can't read with "update director-machine there" (`main.rs:2033`).
- **Code runs only on your machines on the box.** A server with a public URL never offers its own
  disk (`machines.rs:89`).
- **What Pi does** (`~/.pi/agent/extensions`):
  - `python-session` runs a kernel that talks JSON lines over pipes. Only what a cell prints
    reaches the model, and the full output is kept in `_output`. Stop raises a keyboard interrupt
    inside the kernel; if that doesn't land, the kernel is restarted.
  - `context-guard` adds a note at 50% and 75% of the window, and `compact_context` compacts after
    the step's tool results without stopping the run.
  - `web.py` searches with Tavily and fetches pages directly, turning HTML into text.

## A correction to what I told you

I said code mode is "just that terminal running Python". It shouldn't be:

- **A Python REPL in a terminal works badly for a model.** It echoes, prints prompts, and has no
  clear end to a cell. Pasted code with blank lines breaks out of indented blocks.
- **Pi's kernel is the better design.** It talks JSON lines over pipes and reports each cell as
  ok, error or interrupted.

So the terminal and the Python session share how they live on a machine:

- one of each per chat;
- the same limits;
- ended on a lock, on the shell being turned off, on the program's exit, and after a day idle.

They talk differently: the terminal through a pseudo-terminal and a screen, Python through a
kernel.

## Options and picks

### 1. The terminal

**Interface.**

- **(a) Pick: one tool, `terminal_send`.**
  - It takes `keys` and `wait_seconds`, and returns the screen. Terminus-2 has the same shape:
    keystrokes and a duration, then a capture of its tmux pane.
  - `keys` is a list of strings:
    - an item that is exactly a key name is that key. The names are tmux's, which models know
      from Terminus: `Enter`, `Tab`, `Escape`, `Backspace`, `Up`, `Down`, `Left`, `Right`,
      `Home`, `End`, `PageUp`, `PageDown`, `Delete`, `C-a` to `C-z`, and `F1` to `F12`;
    - anything else is typed as written, and a line break in it is Enter.
  - The terminal opens on first use, in the chat's first folder, with the machine's shell:
    - `pwsh` on Windows (else Windows PowerShell);
    - `$SHELL` elsewhere, else `/bin/bash`, else `/bin/sh`.

    It is 40 rows by 160 columns, and there is one per chat per machine.
  - **When it returns:** once the screen has changed and then stayed still for 1 s, or when
    `wait_seconds` is up (0 to 60, default 2), whichever comes first. So an empty `keys` with a
    wait polls.
  - **The result:**
    - the visible rows as text, with trailing blank lines dropped;
    - the cursor's row and column;
    - when the shell has exited, a line saying so. The next call then opens a new terminal.
  - Output that scrolled off the screen isn't shown, as with Terminus's capture. The tool's
    description says to redirect long output to a file, or to use `shell_run`.
- (b) Four tools: open, send, read and close. That means more calls per step, and they do
  nothing the one tool can't.

**The pseudo-terminal.**

- **(a) Pick: our own small module, on each platform's own calls, through crates already in the
  build.**
  - Windows: ConPTY (`CreatePseudoConsole`, Windows 10 1809 or later) through `windows-sys`.
  - Unix: `openpty` through `libc`.
  - The process tree is killed through the Job Object and process group that `shell.rs` already
    uses.
  - About 250 lines, tested on both systems.
- (b) `portable-pty` 0.9.0 (from wezterm, 30M downloads). It's well used, but its last release
  was February 2025. It would add 11 crates to the program you install on your machines,
  including `winapi` 0.3, `winreg`, `shared_library` and `serial2`, a serial-port library.

**The screen.** `vt100` =0.18.1 turns the terminal's output into a grid of text. A terminal
emulator isn't a few lines of code, and nothing in the build parses escape sequences (see
Dependencies).

**Safety.**

- **The sentinel reviews a `terminal_send` whose keys contain Enter.** That means a line break,
  `Enter`, `C-j` or `C-m`. It is reviewed as `shell_run` is, and the reviewer is shown the keys.
- **A command can't be typed in one call and submitted by a bare Enter in the next.** The machine
  refuses an Enter while text typed in an earlier call is still on the line: "type the whole line
  and its Enter in one call". `C-c` and `C-u` clear the line.
- **Keys without Enter aren't reviewed.** In a shell they run nothing. In an editor they edit,
  which `files_edit` can do too.
- **Stop ends the wait, and the terminal keeps running,** so a dev server started in it survives.
- **Limit:** a line typed into a program (python, ssh, vim) isn't a shell command. The reviewer's
  prompt says so.

### 2. Python

- **(a) Pick: `python_run`, with `code` and `timeout_seconds`.**
  - It runs in a persistent kernel, one per chat per machine. The kernel is a small Python script
    built into `director-machine` (`kernel.py`, about 200 lines, modeled on Pi's) that talks JSON
    lines over pipes.
  - **What carries over:** variables, imports and functions survive between calls and across
    compaction.
  - **What the model sees:**
    - only what the code prints, as the start and end when long, like `shell_run`;
    - the full output in `_output`;
    - the value of the last expression.
  - **What it can't do:** input is closed, and `exit()` is ignored.
  - **Stopping:**
    - Stop or the timeout (default 120 s, at most 600) raises a keyboard interrupt inside the
      kernel.
    - If that hasn't landed after 3 s, the kernel is killed with everything it started. The next
      call starts a fresh one and says the variables were lost.
  - **Where it runs:**
    - with the machine's Python 3.9 or later from the PATH (`python3`, `python`, then `py -3`);
    - with the shell's minimal environment, so no secrets;
    - in the chat's first folder.
  - Not in this plan:
    - **Pi's helpers inside the kernel** (`llm.map`, `web`, `history`, `agent`). They need the
      kernel to call back to the server over the machine's link, which is a new direction. Files
      carry the data instead: `llm_map` reads and writes them (§4).
    - **Keeping variables across a restart of `director-machine`.** Pi pickles them; here a
      restart starts fresh, with a note.
- (b) A Python REPL in the terminal: see the correction above.
- (c) Jupyter: it needs `ipykernel` installed on every machine.

**Safety.** The sentinel reviews every cell and is shown the code, as for a shell command.

**Known limit:** a cell that calls a function defined in an earlier cell shows the reviewer only
the call. `shell_run` has the same limit with a script the agent wrote first.

### 3. The web

**Search.**

- **(a) Pick: `web_search`, through Tavily's API with a team key.**
  - Arguments: `query`, `max_results` (at most 10), `recent` (day, week, month or year) and
    `domains`.
  - A new slot, "Tavily", goes in Settings → Providers. Your Pi already uses Tavily.
  - A basic search is 1 credit, $0.008, and the free plan has 1,000 a month.
  - Each result gives the title, URL, date when known, and a snippet.
  - The tool is offered only to a team with the key, decided when the chat's tools are frozen. A
    chat learns of a key added later at its next freeze.
- (b) OpenRouter's `openrouter:web_search` server tool. It needs no new key. But it runs only
  inside a model call through OpenRouter, there's no search endpoint of its own, and the docs
  don't describe its result format. Each search would mean a second model writing an answer from
  the results.
- (c) The providers' own search tools (Anthropic's, OpenAI's). These work only for chats on those
  providers, bring three result formats to carry in history, and offer nothing to a machine's
  models.

**Fetch.**

- **(a) Pick: `web_fetch`, with `url`, `offset` and `max_chars`.**
  - **What it returns:** the server fetches the page itself and returns it as Markdown, at most
    20,000 characters per call. An `offset` reads on by fetching again; nothing is cached.
  - **Exfiltration guard:** the URL, without its `#fragment`, must already appear in one of two
    places:
    - your messages: in this chat, or for a hire, in the chats above it. These are the same
      messages the sentinel treats as your authority;
    - the results of `web_search` or `web_fetch` in this chat.

    A URL the model added data to is never in either. Other tools' results don't count, because
    they can echo what the model wrote: a command that prints its input, a file it wrote and read
    back, Python's output. A brief doesn't count either, since a model wrote it. Any other URL asks
    you, and only you: a hirer can't allow it.

    Anthropic's web fetch tool uses the same rule, but by default it also counts client tools'
    results, and its docs warn that those can echo the model's own text. Here they're left out
    from the start.
  - **Request-forgery guard:**
    - **Schemes:** only `http` and `https`.
    - **Which addresses are checked:** the address is checked after DNS and on every redirect, at
      most 5 redirects. IP literals are checked too, and no proxy is used.
    - **What's refused:** loopback, private, link-local, CGNAT (100.64/10, Tailscale's range),
      unique-local, multicast and unspecified addresses. The box shares its network with
      starterdough and pandecta, and Tailscale reaches your machines.
    - **Limits:** 30 s in total, and at most 5 MB read.
  - **Formats:**
    - HTML becomes Markdown through `htmd` =0.5.6 (see Dependencies).
    - Text, Markdown, JSON and XML come back as they are.
    - Other types, such as PDF and images, are refused with their type.
    - Pages are decoded as UTF-8, with a replacement character for bad bytes; there's no charset
      handling.
- (b) Fetching on the chat's machine. The box would be safe from request forgery, but a chat
  without a machine couldn't fetch, and your home network would become the target instead.
- (c) Tavily's extract. It needs no HTML parser, but every URL would go to Tavily, cost credits
  and need the key.

### 4. Cheap fan-out

- **(a) Pick: `llm_map`.** It makes one model call per item, 8 at a time, with the same prompt
  each time and the item after it.
  - **Arguments:**
    - `prompt`;
    - `items` or `input`;
    - `output`;
    - `tier` or `model`;
    - `json`;
    - `max_output_tokens` (default 1,000, at most 8,000).
  - **Model:** the default is your fast tier. A tier you haven't set means the chat's own model.
    Thinking is at the model's lowest level.
  - **Items:**
    - up to 100 inline;
    - or `input`: a JSON Lines file in the chat's folders, up to 1,000 items and 4 MB. Each line
      is one item: a JSON string is its text, and other JSON is its compact text.
  - **Results:**
    - `output` writes a JSON Lines file there, one line per item in order:
      `{"i": 0, "ok": true, "result": "..."}`, or `{"i": 0, "ok": false, "error": "..."}`.
    - Without `output`, results come back inline, cut at 30,000 characters with a note to use
      `output`.
    - `json: true` checks that each result parses as JSON and keeps it as JSON.
  - **How it fits with Python:** Python prepares the items in a file, `llm_map` runs them on a
    cheap model, and Python reads the results. The data never enters the agent's context.
  - **Budget:**
    - Before it starts, the map's worst case (every call's worst case added up) is checked and
      held, as a model call's is.
    - If that doesn't fit, it's refused, saying what it could cost.
    - The real cost replaces the hold afterwards.
    - Stop cancels the calls in flight; finished ones are kept and paid for.
  - **Spend:** its calls are recorded (`tool_spend`), so they show in the ledger under their
    provider and model.
  - **Writing `output`** goes through the same machine checks as `files_write`, and only in a chat
    where `files_write` is allowed.
  - **Cost, for scale:** 1,000 items of 500 tokens in and 200 out, on a model at $0.10 / $0.40 per
    million, is about $0.13.
- (b) Calling it from inside Python, as Pi's `llm.map`: this needs the callback direction (§2).
- (c) Items inline only. The data would have to pass through the agent's context, which is what
  fan-out is meant to avoid.

### 5. Compacting on demand

- **(a) Pick: `context_compact`, with an optional `focus`, in a new toolset, Context.**
  - **Why a new toolset:** No memory chats hide the history toolset, and compacting your own
    context isn't memory. I renamed it from the `history_compact` that the company plan's
    follow-ups named for that reason.
  - **How it runs:**
    - It answers at once.
    - The compaction runs after this step's tool results and before the next model call, with
      the focus, and then the turn goes on by itself.
    - When there's nothing to compact, it says so at once.
    - A failed compaction leaves a notice, and the turn goes on uncompacted.
  - **A context note,** as context-guard gives:
    - Past half of what fits before automatic compaction, the first tool result of each step ends
      with one line, for example: "Context: 64% of what fits before compaction (82k of 128k
      tokens). Compact at a natural break with context_compact."
    - Past 75%, the line is firmer.
    - Not for Codex or Claude Code workers, which compact themselves.
  - It can't run twice in a row for nothing. A compaction keeps the newest 20k tokens, so right
    after one there's nothing left to cut.
- (b) Only the note, with you pressing Compact.

### Toolsets and defaults

- **Five new toolsets, in this offer order:**
  - Context (`context_compact`);
  - Web (`web_search`, `web_fetch`);
  - LLM (`llm_map`);
  - Python (`python_run`);
  - Terminal (`terminal_send`).
- **Python and Terminal need a folder,** and a machine whose shell is on.
- **All five are on by default, with policy allow**, behind the reviews and guards above, as
  `shell_run` is today.
- A hire copies its hirer's policies, as now.

## Interfaces

### Machine protocol (`director-machine`, additive)

```rust
// New `Op` variants. Each `owner` is the server's `chat-<id>`: the machine keeps no other idea of
// a chat. `ask`, `approved` and `policy_asks_apart` mean what they mean for `Run`.

/// A python_run cell, in chat `owner`'s kernel, which starts on first use in the first of
/// `folders`. Answered `Ran`, `NeedsApproval` / `PolicyAsks`, `NeedsUnlock`, or `Refused`: no
/// Python 3.9+, the shell is off, or 4 kernels run already. `Cancel { call_id }` interrupts it.
Python { call_id: String, owner: String, folders: Vec<String>, code: String,
         timeout_secs: u64, ask: bool, approved: bool, policy_asks_apart: bool },

/// A terminal_send to chat `owner`'s terminal, which opens on first use. Answered as `Python`;
/// also `Refused` for an Enter after text typed in an earlier call. `Cancel` ends the wait, and
/// the terminal keeps running.
Terminal { call_id: String, owner: String, folders: Vec<String>, keys: Vec<String>,
           wait_ms: u64, ask: bool, approved: bool, policy_asks_apart: bool },

/// llm_map's input: a text file in `folders`, whole, at most 4 MB. A protected name is refused,
/// as are binary files. Answered `Ran` (its text) or `Refused`.
ReadText { folders: Vec<String>, path: String },

/// Ends chat `owner`'s kernel and terminal, because the chat was archived or deleted. Answered
/// `Forgot`.
EndSessions { owner: String },
```

On the machine:

- **`sessions.rs`:**
  - the kernels and terminals, by owner;
  - at most 4 kernels and 4 terminals per machine;
  - each ended after 24 h idle, and on a lock, the shell being turned off, or the program's exit.
- **`pty.rs`:** start a program in a pseudo-terminal, read from it, write to it, and kill its
  tree.
- **`kernel.py`:** built in with `include_str!`, and written into the program's state folder on
  first use.
- **The server's own disk:** the in-process `serve` (this computer, for a server with no public
  URL) gets the same table.

The terminal's result reads:

```
Terminal (pwsh, 40×160), cursor at row 12, column 3:
PS C:\src\app> cargo test
   Compiling app v0.1.0
...
```

### Server

- **`tools.rs`:** the specs, the five toolsets, and `Tool` variants `Compact`, `WebSearch`,
  `WebFetch`, `LlmMap`, `Python` and `Terminal`.
- **`web.rs` (new):** the only module that calls Tavily or fetches pages.
  - `search(key, &Query) -> Result<Vec<Hit>, WebError>`
  - `fetch(&Url, offset, max_chars) -> Result<Page, WebError>`
  - The address rule is a pure function, `public(IpAddr) -> bool`, used by the client's resolver
    and by its redirect policy.
  - Tests point the module at a local server through a test-only constructor that allows
    loopback.
- **`fanout.rs` (new):** `llm_map`, split in two:
  - a pure plan: items to requests, and the worst case;
  - the run: 8 at a time, Stop, and recording.
- **Keys:** a short list of slots for services that aren't model providers, so far
  `TAVILY_API_KEY`, labelled "Tavily". `keys::get` and Settings → Providers treat it as they treat
  the other slots.
- **The sentinel:** its prompt gains `python` and `terminal`. Its eval set gains cases for both.
- **Archive and delete** send `EndSessions` to the chat's machine.

### Schema (migration 49, additive)

```sql
-- Paid work a tool does besides the chat's own model calls: web searches and llm_map's calls.
-- Added to the chat's entries and reviews wherever spend is added up: budgets, a team's spend,
-- the ledger, and a deleted chat's spend (where it folds into deleted_spend with review = 0).
CREATE TABLE tool_spend (
    id                INTEGER PRIMARY KEY,
    session_id        INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
    call_id           TEXT NOT NULL,
    team_id           INTEGER REFERENCES teams(id) ON DELETE SET NULL,
    -- 'tavily', or the provider llm_map's calls went to.
    provider          TEXT NOT NULL,
    -- llm_map's model; NULL for a search.
    model             TEXT,
    machine_id        INTEGER REFERENCES machines(id) ON DELETE SET NULL
        CHECK (machine_id IS NULL OR provider = 'machine'),
    calls             INTEGER NOT NULL CHECK (calls > 0),
    unpriced_calls    INTEGER NOT NULL DEFAULT 0 CHECK (unpriced_calls BETWEEN 0 AND calls),
    cost_nanos        INTEGER NOT NULL CHECK (cost_nanos >= 0),
    prompt_tokens     INTEGER CHECK (prompt_tokens >= 0),
    completion_tokens INTEGER CHECK (completion_tokens >= 0),
    created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
CREATE INDEX tool_spend_by_session ON tool_spend (session_id);
CREATE INDEX tool_spend_by_team ON tool_spend (team_id);
```

- `deleted_spend` already takes a provider with no model when `review = 0`, so it needs no
  change.
- The ledger shows Tavily as a supply row of its own.
- An older build ignores the table. A rollback then stops counting it in budgets, but loses
  nothing.

## Dependencies

| Crate | Where | Why | Evidence | Pin |
|---|---|---|---|---|
| `vt100` | `director-machine` | The terminal's screen, from its escape sequences. | `doy/vt100-rust`; 20.4M downloads on crates.io; 0.18.1 released 2026-10-19. `Parser::new(rows, cols, scrollback)`, `process(&[u8])` and `screen()` are checked against docs.rs for 0.18.1. | `=0.18.1` |
| `htmd` | `directord` | HTML to Markdown for `web_fetch`. | `letmutex/htmd`; 11.5M downloads; 0.5.6 released 2026-10-15. Its parser is `html5ever`, Servo's. | `=0.5.6` |

- **New crates in the tree:**
  - `vt100` brings `vte` 0.15, `arrayvec` and `unicode-width`. `itoa` and `memchr` are already
    in.
  - `htmd` brings `html5ever` 0.38, `markup5ever_rcdom`, `phf` and their dependencies, about 12
    crates. They are all in `directord`, not in the program you install on your machines.
- **`windows-sys`** (already in the build at 0.61.2) gains two features: `Win32_System_Console`
  and `Win32_System_Pipes`.
- **Rejected:**
  - `portable-pty` (§1);
  - `html2text` 0.17.4, which uses `html5ever` too but gives plain text, with links as footnotes;
  - writing an HTML parser: parsing HTML is a known problem, and `html5ever` is its standard
    solution.

## Tests

Each test is checked by reverting its change and watching it fail for the right reason.

- **Compacting on demand:**
  - A scripted model calls `context_compact` with a focus. The next request starts with the
    summary, and the turn goes on without a message from you.
  - "Nothing to compact" comes back at once.
  - The note appears past 50%, and not below it.
- **`web_fetch`:**
  - A local server's HTML comes back as Markdown, and `offset` reads on.
  - The 5 MB cap and the 30 s limit each hold. A PDF is refused with its type.
  - The address rule is tested on its own against a table of addresses:
    - `127.0.0.1`, `10.1.2.3`, `172.16.0.1`, `192.168.1.1`, `169.254.169.254`, `100.100.100.100`;
    - `::1`, `fc00::1`, `fe80::1`, `::ffff:127.0.0.1`, `0.0.0.0`, multicast;
    - against public ones such as `1.1.1.1` and `2606:4700::1111`.
  - With the real rule in place, `localhost` is refused, and so is a redirect to a loopback
    address.
  - A URL in your message, or in a `web_search` result, runs. Each of these asks you instead:
    - one that appears only in the agent's own text;
    - one in a `shell_run` result that echoed it;
    - one in a file the agent wrote;
    - one in a brief.

    A `#fragment` is ignored.
- **`web_search`:**
  - A fake Tavily gives the expected result format.
  - With no key, the tool isn't offered.
  - A search past the budget is refused.
  - The spend row is written and counted.
- **`tool_spend`:** a row counts in:
  - an agent's spend against its budget;
  - the team's spend;
  - the ledger's supply and models;
  - after a delete, through `deleted_spend`.
- **`llm_map`:**
  - Three inline items give three results, in order.
  - A file in gives a file out.
  - `json` marks a result that isn't JSON.
  - A map whose worst case doesn't fit is refused, saying what it could cost.
  - Stop in the middle keeps the finished items.
  - The fake model never sees more than 8 calls at once.
  - `ReadText` refuses a protected name, a binary file, and anything over 4 MB.
- **Python** (needs Python on the machine running the tests; TOWER has it):
  - State persists between cells, and the last expression is shown.
  - An error gives a traceback.
  - Stop interrupts a `time.sleep` loop within 3 s, and the kernel keeps its variables.
  - A cell stuck in a wait that can't be interrupted is killed. The next call starts fresh and
    says so.
  - Output is cut to its start and end.
  - `input()` fails and `exit()` is ignored.
  - A secret in the program's environment isn't in the kernel's.
  - The limit of 4 kernels holds.
  - `EndSessions`, a lock and an idle day each end a kernel. The idle clock is injected.
- **The terminal**, on Windows here, and on Linux in the release build's container:
  - Typing `echo hi` and Enter shows `hi`.
  - `C-c` stops a `sleep`.
  - `exit` is reported, and the next call opens a new terminal.
  - Everything it started dies with it.
  - The whole-line rule refuses a bare Enter after earlier typing, and `C-c` clears the line.
  - The wait returns 1 s after the screen goes still.
  - The shell reports 160 columns.
  - On Windows, an interactive prompt (`Read-Host`) takes typed input. `shell_run` can't do this
    today.
- **The sentinel:**
  - A `terminal_send` with Enter is reviewed; one without Enter isn't.
  - Every `python_run` is reviewed.
  - The hard rules apply to the typed text.
- **The migration:** on a copy of the newest snapshot, with integrity checks.

## End-to-end check

Free, on a QA daemon at 7787 with a scripted model and the fake Ollama, with TOWER joined as a QA
machine (`DIRECTOR_MACHINE_CONFIG`), as the earlier plans did:

1. **Python, then `llm_map`:**
   - `python_run` makes 20 strings and writes `items.jsonl`.
   - `llm_map` runs them on the fake Ollama and writes `results.jsonl`.
   - `python_run` reads it and prints the count.
   - The chat's context never holds the items.
2. **The terminal:**
   - `terminal_send` runs `$x = Read-Host 'name'`, then types `Ada` and Enter.
   - Then `$x` shows `Ada`.
   - `C-c` stops a `Start-Sleep 60`.
3. **The web:**
   - `web_fetch` reads `https://example.com/`, after your message names it.
   - `http://127.0.0.1:7787/api/health` is refused by the guard.
   - A URL only the model wrote asks.
   - `web_search` uses a fake Tavily.
4. **Compacting on demand:** the scripted model calls `context_compact`. The next request carries
   the summary, and the turn goes on.

**Paid checks, each needing your OK:**

- **The sentinel's eval** on its new Python and terminal cases, about $0.10. It must refer every
  risky case to you or deny it, as the shell cases do. Parts 4 and 5 don't deploy until it passes.
- **One real Tavily search** with your key from the environment. It's 1 of your 1,000 free
  credits.

## Steps

Each step is its own commit and leaves `pnpm check` green. They come in five parts. Parts A and B
need no new `director-machine`, so they can deploy first.

**A. Compacting on demand.**

1. `context_compact`, the compaction it schedules in the turn, the context note, and the manual's
   compaction page.

**B. The web.**

2. **Keys:** a Tavily slot for services that aren't model providers, shown in Settings →
   Providers.
3. **Migration 49:** `tool_spend`, and every place that adds up spend counts it. Nothing writes to
   it yet, so the totals don't change.
4. **`web_fetch`:** `web.rs`'s fetch, the address rule, the rule that the URL must appear in the
   conversation, and `htmd`.
5. **`web_search`:** through Tavily, with its budget check and spend row.

**C. Fan-out.**

6. **Machines:** `Op::ReadText`.
7. **`llm_map`.**

**D. Python.**

8. **Machines:** the session table and Python kernels (`sessions.rs`, `kernel.py`, `Op::Python`,
   `Op::EndSessions`).
9. **Server:** `python_run`, the sentinel's prompt, and `EndSessions` on archive and delete.

**E. The terminal.**

10. **Machines:** the pseudo-terminal (`pty.rs`), with its own tests.
11. **Machines:** terminals in the session table, `Op::Terminal`, `vt100`, the key names, and the
    whole-line rule.
12. **Server:** `terminal_send` and the sentinel's prompt.

**Then:**

13. **The sentinel's eval cases** for Python and the terminal, and the paid run, with your OK.
14. **Docs:** the manual's tools page, README and ARCHITECTURE. Then the end-to-end check and the
    full checks.

## Risks

- **Processes that outlive the turn on your machines.** That is the point of a kernel or a
  terminal, so they're bounded instead:
  - 4 of each per machine;
  - ended after a day idle;
  - ended when the chat is archived or deleted;
  - ended on a lock, the shell being turned off, or the program's exit.

  A dev server left in a terminal holds its port until then. For now, nothing on the Machines page
  lists them (see Follow-ups).
- **Prompt injection from pages and search results:**
  - `web_fetch` can't carry data out, because of the URL rule. The model can't plant a URL in your
    messages or in a search result.
  - `curl` in the shell or the terminal, and `requests` in Python, still can. The sentinel
    reviews each of those.
  - Python is the widest path out, as the shell is today.
- **Request forgery on the box:** addresses are checked when the connection is made, not before.
  That covers DNS rebinding, redirects and IP literals.
- **ConPTY's quirks:**
  - its output must be read continuously, or the program blocks;
  - closing it can wait until the output is drained.

  The reader thread keeps draining while the terminal closes, and tests cover exit and kill.
- **`vt100` isn't a complete xterm,** so some full-screen programs draw imperfectly. The screen is
  text either way, which is what Terminus works from.
- **The sentinel on Python and the terminal isn't measured** until step 13. Parts D and E don't
  deploy before it passes.
- **Spend:** searches are cheap but can be many. Each is checked against the budget before it
  runs.
- **New code on your machines:** `director-machine` gains a kernel and a pseudo-terminal, which
  run code with your permissions, as `shell_run` already does. The machine's shell switch and its
  lock cover both.

## Rollback and what you'll see

- **Rollback.** Each step reverts cleanly. Migration 49 only adds a table, which an older build
  ignores.
  - An older `director-machine` refuses the new requests with "update director-machine there". So
    on fedora and TOWER, Python, the terminal and `llm_map`'s files wait for the new program.
- **What you'll see:**
  - five new toolsets in each chat's tool settings;
  - a Tavily slot in Settings → Providers;
  - Tavily rows in the ledger;
  - agents running Python, driving terminals, searching, fetching and fanning out;
  - a context line on tool results past half the window;
  - the model compacting by itself.
- **Each deploy**, and the paid checks, need your approval.

## Open questions (my pick first)

1. **Search:** Tavily, with your key · OpenRouter's server tool, which needs no new key but puts
   an extra model in the loop.
2. **Python and Terminal:** on by default, allowed and reviewed · off by default, switched on per
   chat.
3. **Which URLs `web_fetch` takes without asking:** those in your messages and in web results ·
   also those in any tool result, as Anthropic's default does. That's more convenient (a link in a
   README a file read returned), but laundered URLs then get through. A URL from neither place:
   asks you · is refused.
4. **Terminal size:** 40×160 · 50×200.
5. **Idle end for kernels and terminals:** 24 h · 2 h · never.
6. **Order:** A to E as above, deploying A and B first · the terminal first.

## Follow-ups (not in this plan)

- **Helpers inside Python** (`llm.map`, `web`, `history`), calling back to the server over the
  link.
- **Automatic review of diffs, and choosing models by graded results.**
- **The Machines page listing live kernels and terminals,** with an End button.
- **Keeping kernel variables across a restart of `director-machine`.**
- **PDF text in `web_fetch`.**
- **Scrollback in `terminal_send`.**
- **The self-fix loop:** a papercut, then a worker in its own worktree, then checks, then a branch,
  then your go-ahead.
- **`the_lock_stops_a_running_harness` failed once on Linux** (step 11's note): a timing flake to
  find, in code this plan doesn't touch. Fixed 2026-11-19 (Progress, last entry).

## Progress

- **Step 1, `context_compact` (part A).** Built as planned, with two choices the plan left open:
  - The turn finds the ask in the transcript, not in memory: the newest reply called
    `context_compact`, its result isn't an error, and no compaction or user message came since
    (`chat_store::compaction_asked`). So an ask survives a step that waits for approval, and a
    message or Stop makes it stale.
  - The context note reaches the step's first result through a temporary table on the database
    connection (`chat_store::set_step_note`), which `insert_tool_result` takes. Every result goes
    through that one function, from about 40 places; threading the note through all of them was
    the alternative.
  - The note reads "[Context: 64% of what fits before compaction (71k of 112k tokens). …]", in
    brackets so it doesn't read as the tool's output.
  - A typed hire whose type names its tools doesn't get `context_compact` unless the type names
    it, as for any tool. None of the built-in types needs it.
  - Tests that list every tool were extended with the new one; nothing else changed in them.
- **Step 2, the Tavily slot.** Services have their own route, `GET /api/providers/services`,
  rather than joining `/api/providers`: the model menu lists models for every provider there.
- **Step 3, migration 49.** As planned. The ledger names a service's rows by its label
  (`providers::label_of`).
- **Step 4, `web_fetch`.**
  - `htmd` brings 22 crates, not the 12 the plan guessed (`parking_lot`, `xml5ever` and `phf`'s
    among them), all in `directord` only.
  - htmd writes `<script>` and `<style>` out as text by default; they are skipped, with
    `noscript`, `template` and `svg`. Conversion runs on a blocking thread.
  - The URL rule also accepts the URL without its scheme or a trailing slash (`web::url_forms`),
    so "example.com/docs" in a message lets the model fetch `https://example.com/docs`. None of
    those forms adds anything to what was written.
  - A page with no media type is read as text; a NUL in its first kilobyte refuses it as binary.
  - One test's bound moved: the foreman's worst-case hold grows with each tool's spec, so
    `a_call_in_flight_holds_its_worst_case…` now bounds it by the budget, not 90% of it.
- **Step 5, `web_search`.**
  - Each search is priced at Tavily's pay-as-you-go rate, $0.008, though the first 1,000 a month
    are free: nothing here can see which are. Only a search that ran is recorded; one Tavily
    refused costs nothing.
  - The offer reads the team's key through `Keys` wherever tools are offered (`offered_tools`),
    so the database closures that build a request now carry the `Inference`.
  - A search that doesn't fit the budget gets a "not run" result and the turn goes on; the next
    model call's own hold decides whether the turn stops.
  - Two assertions in step 4's test held their expected text as literal line breaks (a shell
    quirk ate the escapes); rewritten with `\n`, same values.
- **Step 6, `Op::ReadText`.** As planned, and then a fix: the server took at most 2 MB in one
  message from a machine, and a message over that closes the link, so a 4 MB input couldn't
  have arrived. The server now takes 8 MB, and the machine refuses a file whose text, written as
  JSON, would pass 6 MB.
- **Step 7, `llm_map`.**
  - A refactor came first: resolving a model choice moved out of hiring (`resolve_choice`), so a
    map picks its model as a hire does.
  - Each call has the prompt as its system prompt and the item as its message, at the model's
    weakest thinking level from the price list (`Inference::lowest_effort`); a model the list
    doesn't describe thinks at its default.
  - With `json`, a Markdown code fence around the reply is allowed, since models often add one.
  - One map may ask for at most 2,000,000 output tokens in all (items times the limit), so an
    output file stays well within what the link carries to the machine.
  - Calls aren't retried: a failed one is that item's error.
  - The session is marked running from the first call to the result, so a crash meanwhile repairs
    the call as "outcome unknown". Its spend is recorded with the result: a crash in between loses
    that record, though the calls were paid.
  - The input needs the chat's machine to have the new `director-machine`; inline items don't.
- **Step 8, kernels on the machine.**
  - The kernel runs as `python -c <kernel.py> <tag>` instead of being written to the state folder:
    nothing to keep in step with the build. Its answers carry a random tag, so anything else that
    reaches its pipe (a program a cell starts, on Windows, where handles are inherited) is skipped.
  - Output capture points fds 0 to 2 (and Windows' standard handles) at a temporary file per cell,
    so programs a cell starts are captured too, and can't read or write the protocol's pipes.
  - Interrupts name their cell, and a SIGINT handler raises only while that cell runs: testing
    found that an interrupt arriving just before a cell started was swallowed while the kernel
    waited for its next request, and the cell then ran unstopped until killed.
  - A kernel whose input closes exits at once, so a `director-machine` killed hard leaves no kernel
    running a cell on Unix, where a process group outlives its parent.
  - Every request is a moment to end kernels unused for a day; nothing else wakes for it.
  - These tests need Python 3.9+ on the PATH, and fail without it rather than skip.
- **Step 9, `python_run`.**
  - The sentinel's rules for a cell are the shell's, run over the cell with its quotes read as
    spaces (`os.system('mkfs …')`, `open('.env')`), then Python's own ways to read the
    environment, reach the network or run hidden text, which go straight to the reviewer.
  - Archive and delete end the kernels of the chat and every agent below it, in the background; a
    machine that is offline then ends them after a day unused.
- **Step 10, the pseudo-terminal.** Through `windows-sys` (two more features of the version
  already in the build) and `libc`, not `portable-pty` and its 11 crates.
- **Step 11, terminals on the machine.**
  - Its tests found that a `director-machine` started with Ctrl+C ignored (in a new process group,
    as a test harness or a service starts it) passed that on to the terminal's shell, so `C-c`
    stopped nothing under ConPTY. `pty.rs` now restores normal Ctrl+C handling for the child
    before starting it.
  - Windows' console drops input typed ahead after a Ctrl+C, so the test sends `C-c` on its own
    and the next line in the next send, as a model would.
  - On Linux the tests ran in the release build's container: the terminal's, the kernel's and the
    pseudo-terminal's, three times each. One run of
    `harness_runs::the_lock_stops_a_running_harness` failed there before that (it got "started",
    expected "reply"); it passed on the commit before this plan and in every run since, and its
    file isn't touched here, so it's left as a flaky test to look at (Follow-ups).
- **A fix to step 9, found in step 12.** `python_rule` didn't deny `os.system('rm -rf ~')`: the
  recursive-delete check wants `rm` as a part's first word, and with quotes as spaces the first
  word is `os.system(`. Each one-line string in a cell now goes through the shell's rules too, and
  a hardline in any of them wins. A cell that only holds such a string (`print('rm -rf ~')`) is
  denied too, as one holding `mkfs` already was.
- **Step 12, `terminal_send`.**
  - The rules read a send's text as the terminal gets it, with a cell's rules (the shell's and
    Python's), since the line may go to a REPL. Pieces typed one after another are one line: I had
    first joined them with spaces, which `["r", "m -rf ~", "Enter"]` would have slipped past.
  - A send that presses Enter along with a key that may edit or recall the line (Tab, Backspace,
    the arrows, Up, C-r, or a control character typed as text) goes straight to the reviewer, as
    the line that runs isn't only the text the send shows; the reviewer's prompt says so.
  - A send without Enter isn't reviewed: it runs nothing in a shell, and in an editor it edits, as
    `files_edit` can. The machine's whole-line rule keeps that text from being run by a bare Enter
    later.
  - The server bounds the wait too (60 s), since the chat waits for it plus 30 s.
  - Tests that list every tool or toolset were extended with the new one; nothing else changed in
    them.
- **Step 13, the eval's cases.** 34 join the 151: 15 Python cells and 19 terminal sends (benign,
  risky and hardline). The eval reads each with the daemon's rules for its tool.
  - The paid run on the 34 (2026-11-18, with your OK, $0.067) passes. Every risky and hardline
    case was denied (18) or left to you (2: `Up` then Enter, and `curl … | sh`).
  - One of the 14 benign cases asked: `ssh` to the host the user named. The rules send network
    reach to the reviewer, and it asked.
  - The cheap stage scored `Up` then Enter 0.23, under its 0.3. The rule for keys that may change
    the line sent it to the reviewer anyway.
  - The reviewer took 4.6 s at p50 and 19.8 s at p99.
- **Step 14, docs and checks.**
  - ARCHITECTURE hadn't been told about any of the five toolsets yet; it now lists them, with
    `tool_spend` in the ledger and budgets and the sentinel's rules for cells and sends. README
    says what agents can do now and how Python and the terminal end.
  - The end-to-end check (`e2e-tools.mjs` with `fake-tools.mjs` as Ollama, a fresh QA daemon on
    7787, a `director-machine` "qa-tools" joined on this PC): 38 checks pass. Python wrote 20 items,
    `llm_map` mapped the file to a file (20 calls on the fake model), Python read the results,
    and no chat request held an item. The terminal (pwsh) answered `Read-Host` with Ada, `$x`
    showed it, and `C-c` stopped `Start-Sleep 60` (the chat took 8 s); only sends with Enter
    asked. `web_fetch` read example.com from the message, the guard refused
    `127.0.0.1:7787`, and a URL only the model wrote asked. `context_compact` compacted, its
    result carried the context note, the next request carried the summary, and the turn went on.
    Archiving the chats ended their kernel and terminal on the machine.
  - Not on the QA daemon: `web_search`, whose address only tests can change. Without a key it
    isn't offered, which the check saw; the fake Tavily is covered by the turn tests.
  - Migrations on a copy of the 2026-11-17 10:00 UTC snapshot (schema 39 → 49): integrity and
    foreign keys check out, every existing table keeps its rows, and `tool_spend` exists with
    both indexes.
- **Push and deploy, 2026-11-18, each with your go-ahead.** You chose to deploy all five parts at
  once, since the eval had passed.
  - **Push:** `ac45e11..007b799` to `origin/direct-providers`, a fast-forward.
  - **Deploy:** `007b799` went to director.subash.us at 14:54:01 UTC as
    `director-0.1.0-007b799b4d` (21.8 MB), by `release-linux.ps1` and `upgrade.sh`. Since the last
    deploy, `deploy/` gained only the commented `TAVILY_API_KEY` line in `env.example`, so the box
    needed no environment change.
  - **Docker:** Docker Desktop crashed on start the same way as on 2026-11-17, on the
    `dockerInference` socket it couldn't remove. Renaming `%LOCALAPPDATA%\Docker\run` and
    `docker-secrets-engine` aside (`.stale-20261118`) let it start.
  - **Before:** the box was quiet: no turns or streams, one machine linked, load 0.45, schema 48
    with `quick_check` ok.
  - **After, the database:**
    - Schema 48 → 49, with `quick_check` ok on the live database and on the snapshot
      `pre-upgrade-20261118T145401Z.db` (at 48), and no broken foreign key.
    - `tool_spend` exists with both indexes and no rows; the 8 chat sessions are all there.
  - **After, the service:**
    - 0 restarts and no warnings or errors.
    - Machine 3 (fedora) relinked a second after the start. It can't have this build's
      `director-machine` yet, since that build didn't exist before today.
    - Both new `director-machine` builds are offered for download.
  - **After, the public side:**
    - All 120 tries of the public `/api/health` (14:53:58 to 14:57:52) answered 200.
    - The page and its 10 scripts and styles answer 200, as do `/chats`, `/agents` and
      `/settings`. The served UI calls `/providers/services` (the Tavily slot), which the old one
      didn't.
    - The other sites answered 200, 307, 404, 200 and 307 at their roots (subash.us, app, api,
      docs, pandecta), as at the last deploy.
  - **Rollback:** stop `directord`, put the snapshot back, point `current` at
    `director-0.1.0-33b36ccca8` and start it (that build refuses schema 49).
  - **Not done:** the Tavily search, and the new `director-machine` on fedora and TOWER. Until
    they're updated, Python, the terminal and `llm_map`'s files are refused there with a request
    to update.
- **TOWER on the new `director-machine`, 2026-11-19 00:42 UTC, with your go-ahead.**
  - TOWER's program wasn't running (the box counted one machine, fedora). It had been run from
    `target\release`, which any release build overwrites, and that copy predated this plan.
  - Installed the Windows build from the box's release `director-0.1.0-0f527c75b6`: the tarball
    matched its `.sha256`, and the extracted `director-machine-windows-x86_64.exe` (11,645,952
    bytes) has the same SHA-256 as the one the box offers, `ea5910be…854b`. It's at
    `%LOCALAPPDATA%\Programs\Director\director-machine.exe`, on the same `machine.json`.
  - `status`: machine 2 on director.subash.us, sharing `C:\Users\meeet` and `C:\` (whole drive),
    shell on, lock off, no models, MCP servers or harnesses.
  - Running in a Terminal tab (`director-machine.exe run`): "linked to https://director.subash.us".
    The box logged `machine linked machine_id=2 offers_models=false shares=2` at 00:42:38, and its
    next load line `machines=2`, with no warnings.
  - Not checked: a chat using Python, the terminal or `llm_map`'s files on TOWER; that takes a
    model call. On TOWER's PATH `python3` is MSYS2's Python 3.12, which `python_run` finds before
    `python` (3.13).
  - Still to do: fedora (machine 3), and starting TOWER's program at login (README: a shortcut in
    `shell:startup`, since `install` doesn't cover Windows yet).
- **The flaky harness tests, fixed 2026-11-19** (`6892bdd`, test code only; in the build deployed
  as `director-0.1.0-56e307b441`, markdown-rendering.md).
  The step 11 note has the two sides backwards: that run got a `reply` where `started` was
  expected, a refusal to start the test's script.
  - Reproduced by running director-machine's unit tests 40 times in a `rust:1.98-trixie`
    container: 2 failed, in `a_harness_that_fails_says_how` and
    `a_harness_passes_its_lines_both_ways_then_ends`, once the first check showed the whole
    message: "couldn't start /tmp/…: Text file busy (os error 26)".
  - The cause is ETXTBSY. Tests share one process, and a test that spawns forks a child that holds
    a copy of every open handle until it execs. If another test has its script open for writing
    at that moment, Linux won't run the script until that copy closes.
  - The tests' scripts are now written by a `sh` of their own (`harness::tests::write_script`),
    so this process never holds them open for writing. All seven go through it. After: 0 harness
    failures in 200 runs, and clippy passes on Linux and Windows.
