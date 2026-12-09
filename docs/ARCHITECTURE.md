# Architecture

Director is a self-hosted server, `directord`, and the web app it serves. It pools a team's AI
token sources (API keys, OpenRouter, Claude Code and Codex subscriptions, local models) and runs a
tree of agents for each user: a Director they talk to, and the managers and workers it hires. The
agents' files, shell, Python and terminals are on the users' own computers, each running
`director-machine`.

This page is the map: the principles, where the code is, how a turn runs and how an ask moves,
and the [area pages](#area-pages) that hold the detail.

## Overview

```
 browser, or installed (PWA) ──┐                   ┌─ SQLite (data/director.db)
                                ├── HTTP /api ── directord ─┼─ OpenRouter: account and catalog API
 later: TUI, Discord, SMS, ... ─┘        │          └─ the models: OpenRouter or Ollama
                                         │             (chat completions), OpenAI (Responses
                                         │             API), or Anthropic (Messages API)
                                         └─ serves the built web UI

 director-machine, on each computer ── WebSocket link, opened by the machine ──> directord
                                       (its files, shell, Python, terminal, MCP servers, model
                                       server and harnesses, for the chats that use that computer)
```

`directord` is one Rust process. Everything else is a client of its HTTP API.

## Principles

**1. The daemon is the product; every interface is a client.** The back-office box runs
`directord` as a service with nobody logged in. The web UI, a future TUI and chat channels all go
through the same API, so a conversation can start on a phone and continue at a desk.
*Rejected:* the core inside a desktop app's process. It would stop when the window closes and
couldn't serve Discord or a browser.

**2. One process, one SQLite file.** A box serving one business runs tens of agents and thousands
of events a day, which SQLite in WAL mode handles easily, with no other server to install, back
up or upgrade. Commits use `synchronous=FULL`, so a committed state change survives power loss.
Tenancy (organizations and teams) lives in the same daemon and file: one VPS holds a few thousand
accounts. See [database](architecture/database.md).
*Rejected:* Postgres, Temporal, NATS, Redis and Kubernetes. Each is another server to run on an
appliance, and none is needed at this scale.

**3. The API contract is generated from Rust.** API types derive `ts_rs::TS`. `cargo test` writes
them to `apps/web/app/bindings`, and `pnpm check` typechecks the UI against them, so drift between
the client and the daemon is a compile error.
*Rejected for now:* OpenAPI (utoipa). Worth it once third parties consume the API.

**4. Rust daemon, TypeScript UI, nothing else.** Two languages, one per side of the API.
*Rejected:* a Go backend and a Python agent runtime. The agent runtimes Director drives (Claude
Code, Codex) are separate CLIs it talks to over stdio, so their SDK's language doesn't matter.

**5. Money is integer nanodollars (`UsdNanos`).** Every amount is exact, and stays within ±$9M,
so it is exact as a JavaScript number too. See [spend](architecture/spend.md).
*Rejected:* f64, which breaks at the first subtraction, and a decimal crate, which means one more
dependency plus a string type in the UI.

**6. Accounts, on loopback or behind a proxy.** Every request passes a `Host` check, an `Origin`
check and a login check. A login is a random token in an HttpOnly, `SameSite=Strict` cookie, and
the database keeps only its SHA-256. The daemon binds only loopback and serves plain HTTP; other
computers reach it through a proxy on the same server that terminates TLS. See
[security](architecture/security.md).
*Rejected:* a bearer token in `localStorage` (script can read it, so an XSS bug could steal it);
JWTs (they can't be revoked before they expire); for now, TLS in the daemon (certificates and
their renewal in the daemon too).

**7. A client shares the daemon's origin.** The login cookie needs the UI and the API on one
origin, so the daemon sends no CORS headers. The desktop app showed the daemon's own UI for this
reason until it was retired on 2026-11-17; the web UI installed as an app (PWA) does the same, on
phones too.
*Rejected:* bundling the UI and calling the daemon cross-origin. That worked before accounts.
With them, the cookie would have to be third-party, and webviews block or partition those.

**8. An agent turn is a durable log, not a request.** `POST /api/sessions/:id/messages` starts a
turn and returns at once, and each model reply and tool result is committed as it happens. A call
that touches a disk is marked running before it runs, so after a crash it is answered "outcome
unknown", never run twice. Nothing resumes on its own, except what an agent's own tools ask for,
schedules and tickets, and a team's pool bounds what they spend. See
[turns](architecture/turns.md).
*Rejected:* a blocking request per turn. Closing the tab would cancel a turn mid-step, and turns
outlast HTTP timeouts.

## The code

`crates/directord`, the server, by area:

| Area | Files |
| --- | --- |
| Startup, HTTP and the load line | `main.rs` (startup, shutdown, the `directord` subcommands), `http.rs`, `load.rs` |
| Sign-in and limits | `auth.rs`, `passkeys.rs`, `approval.rs`, `mail.rs`, `device.rs`, `public_limit.rs` |
| Accounts, teams, keys | `teams.rs`, `orgs.rs`, `keys.rs`, `secret.rs`, `storage.rs` |
| The database | `db.rs`, `db/baseline.sql`, `poison.rs` |
| Providers and models | `providers.rs`, `inference.rs`, `chat_completions.rs`, `openai.rs`, `anthropic.rs`, `sse.rs`, `pricing.rs`, `openrouter.rs`, `families.rs`, `visibility.rs`, `pins.rs`, `tiers.rs` |
| The chat | `chat.rs` and `chat/` (below), `sessions.rs`, `chat_store.rs`, `context.rs`, `compaction.rs`, `files.rs`, `summaries.rs` |
| Tools | `tools.rs`, `web.rs`, `fanout.rs`, `tasks.rs`, `timers.rs`, `jobs.rs`, `capped.rs` |
| The sentinel | `sentinel.rs`, `sentinel_eval.rs` |
| Agents | `agents.rs`, `agent_types.rs` and `agent_types/*.md`, `director.rs`, `schedules.rs`, `tickets.rs`, `wiki.rs` and `wiki/` (search and links), `notes.rs`, `memory.rs` and `memory/` |
| Spend | `money.rs`, `pool.rs`, `budget.rs`, `ledger.rs` |
| Machines | `machines.rs` and `machines/`, `relay.rs`, `harness.rs` and `harness/` |
| Notifications | `notifications.rs` and `notifications/`, `push.rs` |

**The agent loop** is `chat.rs` (the modules, the limits, `Chat` and `ToolEnv`) and `chat/`, in
three areas, each a folder with one file per job:

- `engine/`, how a turn runs:
  - `turns.rs`: claims, launch, stop, delete, settle and shutdown;
  - `slots.rs`: the turn slots;
  - `turn.rs`: `run_turn`, `drive_turn` and `notice`;
  - `turn_call.rs`: the reserve, the estimate, compaction, the model call and its retries, and
    the model a choice names;
  - `harness_turn.rs`: a turn run by Claude Code or Codex;
  - `prompt.rs`: the context, the tools offered and the frozen prompt;
  - `folders.rs`: checking a chat's folders, making one, and reading their files;
  - `live.rs`: the call in flight;
  - `wake.rs`: wakes, timers, agents' messages and reports, and chats that waited for money;
  - `summaries.rs`: the summarizer, which labels long messages;
  - `finished.rs`: telling the notifier a chat's work is done.
- `calls/`, what a tool call does: `tool_calls.rs` (answering calls, `run_tool`), `hiring.rs`,
  `fanout.rs` (`llm_map`) and `background.rs` (background jobs).
- `api/`, what a request does: `routes.rs` (the handlers), `messages.rs` (send, unqueue, decide,
  run anyway, compact, branch), `settings.rs` (readiness, team, machine, create, update),
  `export.rs` and `prompt_view.rs` (the request view, the exports, the Prompt tab), `team.rs` (the
  team view and its stream), `schedules.rs`, `tickets.rs` (the ticket queue and its routes) and
  `streams.rs` (the event streams).
- Shared: `owned.rs` (`Mine`, `Readable`), `error.rs` (`SessionError` and its texts) and
  `test_support.rs`.

How the areas are held apart:

- **Imports by name.** A file imports what it uses by name; only a `mod tests` may take its own
  file's names with a wildcard.
- **Marks.** An area offers the others only what it marks `pub(in crate::chat)`; `api` marks
  nothing.
- **Direction.** `engine` and `calls` import nothing from `api`. A test in `chat.rs` fails when
  one does, or when a wildcard import comes back.
- **Where they meet.** `engine` hands a reply's tool calls to `answer_pending`, stops a chat's
  background commands (`cancel_jobs`) and runs compaction's shortening calls through
  `fanout::run_calls`. `calls` uses what `engine` marks: it starts and wakes turns, checks
  folders, works out a model choice and writes notices. `calls` uses `api` once: switching a
  hire's model goes through `Chat::update`, the user's own checked path. The test can't see a call
  to a method of `Chat`, so those are held by review.

`crates/director-machine`, the program each machine runs:

- **Commands:** `config` (`machine.json`), `account` (join, lock), `share`, `setup` (models,
  shell, MCP, harnesses), `free` (when it is free for tickets, checked every 30 s), `status`,
  `link` (`run`, with `link/update` and `link/shutdown`) and `service` (`install`, `uninstall`;
  `service_files`). `hardware` reads what it has, for its hello.
- **What a server asks:** `protocol.rs` (`Op`, `Answer`, `serve`).
- **What it serves:** `file_tools` and `fs_scope` (every path's one check), `folders`, `context`
  (instruction files, skills, types), `shell`, `jobs`, `kernels` with `kernel.py`, `terminal` over
  `pty`, `mcp` and `mcp_servers`, `models`, `harness` and `harness_runs`, `lock`, `update`.
- **Shared:** `calls` (the calls running, for Stop), `lines` (bounded line reads), `owned` (the
  table behind kernels and terminals) and `process` (how programs start and are killed).

`apps/web` is the web app ([web app](architecture/web-app.md)). `docs/manual` is the agents'
manual, compiled into the server ([wiki](architecture/wiki.md)). `plans/` holds one plan per
significant change, indexed by [plans/README.md](../plans/README.md).

## The life of a turn

```
 POST /api/sessions/:id/messages ─ a turn runs here? ─ yes ─> queued (chat_queue), taken before
   │  answers at once                                          that turn's next model call
   v
 claim the chat in memory; at a checkpoint, read the prompt data from its machine; then, in
 one transaction: repair an interrupted turn, store what was queued, store the message, set
 the session's `turn`
   v
 slot: an agent's turn waits for one of its team's 3 agent slots; every turn for one of its
       team's 4, then one of the server's 16 (DIRECTOR_MAX_TURNS). Stop ends the wait.
   v
 ┌─> before each model call: stopped? the same calls and results 3 times? a ticket's
 │   machine not free (wait)? store what is queued; compact when the context is past the
 │   account's share of the window
 │     v
 │   hold: storage under its limit; the call's worst case fits the team's pool and the
 │         hour's most, and is held (`reserved_nanos`), in one transaction on the writer
 │     v
 │   model call: streams into memory (`live`); a failure that passes is retried
 │               after 2, 4 and 8 s, with a notice each time
 │     v
 │   store the reply; its real cost takes the hold's place
 │     v
 │   tool calls? ── none ─> anything queued? ── yes: go on ───────────────────────┐
 │     │                              └─ no: the turn ends; a hire reports up     │
 │     v                                                                          │
 │   each call, in order: deny: refused. ask: stored on the session, turn ends.   │
 │   allow: reviewed first if it runs code (the sentinel), then run, result stored│
 └─────┴──────────────────────────────────────────────────────────────────────────┘

 Stop: drops the model call in flight (what streamed is stored) and kills a running command.
 Restart: before serving, each chat still marked running is repaired. A tool call marked
          running is answered "outcome unknown", every other unfinished one "not run".
```

Detail: [turns](architecture/turns.md), [context](architecture/context.md) (compaction),
[spend](architecture/spend.md) (the hold), [tools](architecture/tools.md),
[sentinel](architecture/sentinel.md).

## How an ask moves up

```
 an agent's tool call waits: its policy asks, or the sentinel's review left it to someone
   │
   ├─ protected (a protected file name or folder, the wiki's index, agents/ and skills/
   │  pages, the agents and soul notes, a harness worker's path outside its folders, a URL
   │  only the model wrote), or the account sends every ask to the user ──> the user
   v
 the nearest hirer above that may decide (offered agents_decide, not denied it):
   held there (`awaiting_with`) and queued in its chat as a message, which wakes it
   │ agents_decide
   ├─ allow ─ the call runs in the agent's turn
   ├─ deny ── the note is the call's error, and the agent's turn starts again from it
   │          (or ends, while the agent is paused)
   └─ pass ── on to the next hirer up that may decide; from a chat with the Director,
              to the user

 The user may answer any ask first. Each answer is a compare-and-set on the waiting call
 and its holder, so a stale or second answer changes nothing.
```

Under Autopilot, a call whose policy asks goes to the sentinel's reviewer first, and only what it
leaves waits as above. Detail: [tools](architecture/tools.md#asks-go-up),
[sentinel](architecture/sentinel.md#autopilot).

## Area pages

| Page | What it covers |
| --- | --- |
| [security](architecture/security.md) | Request layers, logins and sign-in methods, rate limits, ownership by type, served files, outgoing requests |
| [accounts](architecture/accounts.md) | Accounts, organizations, teams, saved keys, storage limits |
| [database](architecture/database.md) | The SQLite file, the baseline and migrations, the writer and read connections, indexes, triggers |
| [providers](architecture/providers.md) | Providers and wires, streaming, prompt caching, thinking, effort, reply length, files in calls, cost, supply |
| [chat](architecture/chat.md) | Sessions, versions and branches, files, the request view and exports, titles and labels, star, archive, delete |
| [context](architecture/context.md) | The system entry, checkpoints, instruction files and skills, compaction, recall, the context endpoint |
| [turns](architecture/turns.md) | Turns as a durable log, slots, the queue, event streams, restarts, Stop, shutdown, tickets giving way, retries, limits |
| [tools](architecture/tools.md) | Toolsets, tool settings and policies, asks and how they go up |
| [sentinel](architecture/sentinel.md) | The review before a call runs, write then run, what it doesn't see, Autopilot |
| [agents](architecture/agents.md) | The Director, managers and workers, hiring, the board and team view, agent types, tiers, pausing, waking, schedules, tickets |
| [wiki](architecture/wiki.md) | The team wiki, the Director's notes, the built-in manual |
| [spend](architecture/spend.md) | Nanodollars, what a call costs, the pool, the check before a call, waiting for money, deleted chats' spend, the ledger |
| [machines](architecture/machines.md) | The link, what a machine has and when it's free, kernels and terminals, MCP servers, harness workers, the lock, shared models |
| [notifications](architecture/notifications.md) | Web Push, presence, the sweep, finished work, email |
| [web app](architecture/web-app.md) | The shell, the chat list, Settings, the Agents page and its tickets, the team view, streams and state |

For people running Director: [hosting.md](hosting.md) (a server), [machines.md](machines.md)
(linking a computer) and [machine-isolation.md](machine-isolation.md) (running it as its own
user).

The swarm eval drives a whole agent tree through one long job on a local build, with long
context and compaction: [its README](../crates/directord/tests/swarm-eval/README.md), and what
each run found and changed in [`plans/swarm-eval.md`](../plans/swarm-eval.md).

## Not built

Each becomes a module in `directord` (or its own crate once a second binary needs it), with its
tables in a new migration and its types in `bindings/`.

- **Channels.** Discord, Telegram, SMS and email adapters, each mapping an incoming message to the
  one Director conversation after checking that the sender is an authorized user.
- **TUI.** Another HTTP client, in its own crate.
