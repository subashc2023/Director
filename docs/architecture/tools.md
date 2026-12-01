# Tools and approvals

The tools a chat's model may call, the settings and policies that govern them, and how a call
that needs a decision waits and moves up the agent tree. Part of the
[architecture map](../ARCHITECTURE.md) (the diagram of how an ask moves). The review before a call
runs is in [sentinel](sentinel.md); the agents' own description of the tools is the manual's
`director/tools` page (`docs/manual/tools.md`).

Code: `tools.rs` (the definitions, parsing, settings), `chat/calls/tool_calls.rs` (answering
calls, `run_tool`), `agents.rs` (asks), `director.rs` (the Director's settings).

## Toolsets

Each tool is named `<toolset>_<verb>`. A toolset id is lowercase letters; `mcp` is left for MCP
servers' tools, `mcp__<server>__<tool>`.

| Toolset | Tools | Notes |
| --- | --- | --- |
| `history` | `history_search`, `history_read` | Find and read what compaction took out ([context](context.md#recall)) |
| `wiki` | `wiki_list`, `wiki_read`, `wiki_search`, `wiki_write`, `wiki_edit`, `wiki_delete` | The team wiki ([wiki](wiki.md)) |
| `notes` | `notes_read`, `notes_write`, `notes_edit` | Only a chat with the Director ([wiki](wiki.md#the-directors-notes)) |
| `files` | `files_list`, `files_read`, `files_search`, `files_write`, `files_edit` | Run by the machine holding the chat's folders |
| `shell` | `shell_run`, `shell_start`, `shell_stop` | The same machine; `shell_start` in the background ([agents](agents.md#waking-later)) |
| `agents` | `agents_delegate`, `agents_overview`, `agents_decide` | Only the Director or a manager ([agents](agents.md#hiring)) |
| `models` | `models_pick` | Below |
| `wake` | `wake_after` | A timer that wakes the chat ([agents](agents.md#waking-later)) |
| `context` | `context_compact` | Compacts once the step's tool results are in ([context](context.md#compaction)) |
| `web` | `web_fetch`, `web_search` | Below |
| `llm` | `llm_map` | Below |
| `python` | `python_run` | The chat's Python kernel on its machine (`Op::Python`) |
| `terminal` | `terminal_send` | Types keys into the chat's terminal and answers with its screen (`Op::Terminal`) |
| `tasks` | `tasks_update` | Below |
| `mcp__<server>` | the server's tools | An MCP server on the chat's machine ([machines](machines.md#mcp-servers)) |

The machine keeps a chat's kernel and terminal ([machines](machines.md#kernels-and-terminals)).

**`context_compact`.** The turn finds the ask in the transcript (`chat_store::compaction_asked`),
so it survives a wait for approval.

**`models_pick`** (`chat/calls/picking.rs`, `picking.rs`, `arena.rs`) scores the models a chat may
hire on LMArena's public leaderboards and lists their cost/quality frontier. Each board is a
parquet file from Hugging Face, read at most daily, parsed off the async threads and kept in
memory. Names are matched by key; a model with a row per thinking level scores its lowest.

**`web_fetch` and `web_search`** (`web.rs`):

- `web_fetch` reads a page from the daemon, HTML as Markdown (`htmd`): at most 5 MB in 30 s, http
  and https only, public addresses only ([security](security.md#what-the-server-fetches)).
- A URL runs at once only if it appears in the user's messages or in a `web_search` or
  `web_fetch` result (`chat_store::url_seen`). Any other asks, since a URL can carry data out.
- `web_search` asks Tavily with the team's key, is offered only with one, and holds and records
  $0.008 a search (`tool_spend`, [spend](spend.md)).

**`llm_map`** (`chat/calls/fanout.rs`, `fanout.rs`) runs one prompt over up to 100 items inline,
or 1,000 from a `.jsonl` file in the folders (`Op::ReadText`): a model call each, 8 at a time, at
the model's lowest thinking level. Its worst case is held against the budget before any call. Its
results come back inline or as a `.jsonl` file in the folders.

**`tasks_update`** (`tasks.rs`) replaces the chat's task list (`chat_sessions.tasks`), in one
transaction with its result.

- A list is a JSON array of at most 30 `{title, status, agent?, note?}`: a title at most 100
  characters, a note 300, and `agent` an agent below the caller.
- It is Director's own bookkeeping, a daemon tool with the default policy like `notes_*`, so the
  sentinel never sees it and nobody is asked. The base prompt tells an agent to keep a list for
  work of more than a few steps.
- Every agent on Director's own tools is offered it; a Claude Code or Codex worker isn't, since
  its CLI keeps its own list.
- `agents_overview` gives each agent's progress ("3/7; now: Add the API route": done of those not
  dropped, and the tasks working), and `BoardAgent::tasks` the list. A checkpoint tells the chat
  its list ([context](context.md#the-system-entry)), which is how it survives compaction.
- The list isn't counted in the account's stored bytes (at most about 12 KB a chat).

## Definitions

- **One row each.** Each built-in tool's name, toolset, summary, whether it writes, and its
  machine's name are a row of `tools::TOOLS`. tools.rs's first comment lists everything else a
  new tool takes.
- **Their size.** Every call of a chat carries its tools' definitions, so a test
  (`chat/engine/prompt.rs`, `MOST_DIRECTOR_TOOL_CHARS`) holds the Director's, with every built-in
  toolset on, to 29,000 characters. A new tool or a longer description that passes it raises the
  number in the same change, with the reason.
- **MCP tools** are offered after the built-in ones (`tools::mcp_specs`), their names and
  toolsets taken by their syntax, since what a machine offers changes.
- **Old names** (`read_file`, `shell`, `delegate`…, from before the `<toolset>_<verb>` names)
  still reach their tool (`tools::canonical`), for good: chats under way froze them, stored calls
  keep them, and machines' messages use them. Stored policies were moved to the new names. A
  machine is sent its own name for each of its tools (`tools::machine_name`), so installed
  `director-machine`s need no update, and the sentinel is shown that name too, as its prompt and
  evaluation use.

## Tool settings

- **Whose.** The Director's settings (`director.rs`, `GET/PATCH /api/director`) are every chat's
  with it: `sessions::settings` gives such a chat the Director's, with its own hidden toolsets on
  top, which are only a No memory chat's `history`, `notes` and `wiki`. `PATCH /api/sessions/:id`
  refuses tool settings for one. A hire keeps the copy it took at the hire, narrowed by its type
  ([agents](agents.md#agent-types)), and changes its own.
- **When they apply.** The session's settings are read before every model call, so a change made
  during a turn applies from the next call: which tools run, not which are sent.
- **A hidden toolset's** tools aren't offered to a new chat or branch, and are refused if called
  anyway. A chat already under way keeps sending them until its next system entry, and its next
  message tells the model which are off.
- **Policies.** Each tool is allow (the default), ask or deny. A policy is stored only where it
  differs from its tool's default.
  - An MCP tool asks by default, since the sentinel reviews it only under Autopilot
    (`tools::default_policy`).
  - A denied tool isn't offered either (`prompt::offered`), so a model never believes it has one
    it can't call. As with a hidden toolset, a chat under way keeps sending it until its next
    system entry, is told it's off, and a call is refused.

## Asks

- **Ask** ends the turn and stores the waiting call on the session (`awaiting_call_id`). Nothing
  waits in memory. Under Autopilot the sentinel decides it first
  ([sentinel](sentinel.md#autopilot)).
- **The user's decision** goes to `POST /api/sessions/:id/decision`.
  - Allow resumes the turn with that call.
  - Deny answers it. In a chat the user started, that ends the turn; a hire's turn goes on from
    the denial, as after an agent's.
  - A new message instead answers it "not run".
- **Run anyway.** A call the sentinel denied may run once: `POST /api/sessions/:id/run-anyway`
  asks the model to make it again, and the same call then runs without review.
- **Asked whatever the policy** (protected): a file tool's call on a name the machine protects, a
  shell command whose working folder is protected, a model's change to the wiki's `index`,
  `agents/` or `skills/` pages, a change to the `agents` or `soul` note, a harness worker's file
  outside its folders, and a `web_fetch` of a URL only the model wrote.
- **What a machine answers.** It tells a policy ask from a protected path: `PolicyAsks` for a
  policy ask (an MCP call's too), and `NeedsApproval` only for a protected path.

## Asks go up

A hired agent's ask goes first to the nearest hirer above it that may decide (`agents::wait`,
`decider_from`): one offered `agents_decide`, and not denied it.

- **Held** in `awaiting_with` (NULL is the user), and queued in that hirer's chat as a message
  naming the call and why it asks, which wakes it.
- **The hirer answers** with `agents_decide`:
  - allow runs the call in the agent's turn;
  - deny gives the agent the note as its error and starts its turn again from it
    (`tool_calls::denied`; a CLI is told by `harness_turn::unseen`), or ends it while the agent
    is paused or its tree is past its unattended turns;
  - pass moves the ask up, and from a chat with the Director to the user.
- **Safe answers.** Each answer is a compare-and-set on the waiting call and its holder, so a
  stale or second answer changes nothing, and the user may answer any ask first.
- **Silence above.** A hirer whose hire's ask is held above it reports nothing meanwhile
  (`agents::waits_above`).
- **Why it waits** is named (`agents::Ask`): its policy, the sentinel's referral, or protected.
  A protected ask always goes to the user, and so does every ask when the account says so
  (`director_settings.asks_go_to`, Settings → Director).
- **The turns limit.** An agent's allow counts as one of the tree's turns without the user, and
  past them the ask goes to the user instead.

The user's asks show on the Agents page's Needs you ([web app](web-app.md#needs-you)) and reach
their devices ([notifications](notifications.md)).

Plans: `plans/providers-and-tool-policy.md`, `plans/superagent.md`, `plans/the-company.md`,
`plans/hire-asks.md`, `plans/tool-definitions.md`, `plans/model-picking.md`,
`plans/robust-tools.md`, `plans/team-view.md`, `plans/wake-timers.md`.
