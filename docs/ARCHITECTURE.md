# Architecture

## Today

```
 browser (LAN/Tailscale later) ─┐                   ┌─ SQLite (data/director.db)
 desktop app (Tauri) ───────────┼── HTTP /api ── directord ─┼─ OpenRouter: account and catalog API
 later: TUI, Discord, SMS, ... ─┘        │          └─ OpenRouter: chat completions (the Director's model)
                                         └─ serves the built web UI
```

`directord` is one Rust process. Everything else is a client of its HTTP API. It has three
features:

- **Projects.** Create and list.
- **Supply** (`openrouter.rs`, `/supply` pages). Read-only views of OpenRouter:
  - the credit balance;
  - this key's spend, limit and budgets;
  - 30-day usage by model;
  - attached BYOK keys;
  - the model catalog with prices;
  - each model's providers with uptime, latency and throughput.

  Every view is read live, with nothing stored. Each is its own route, so one failure doesn't
  blank the others.
- **The Director chat** (`chat.rs`, `chat_store.rs`, `tools.rs`, `chat_completions.rs`, `/chat`).
  One persistent conversation with the Director, an LLM with tools:
  - `list_projects`;
  - `create_project`;
  - `get_budget`, which reads Supply.

  A turn runs as a background task that appends every step to `chat_entries` as it happens. The
  UI polls for new entries.

Keys come from environment variables (`OPENROUTER_API_KEY`, `OPENROUTER_MANAGEMENT_KEY`) and are
held in a `Secret` type that never prints.

## Decisions

**1. The daemon is the product; every interface is a client.** The back-office box runs
`directord` as a service with nobody logged in. The web UI, desktop app, a future TUI and chat
channels all go through the same API, so a conversation can start on a phone and continue at a
desk. *Rejected:* putting the core inside the Tauri app's Rust process. It would stop when the
window closes and couldn't serve Discord or a browser.

**2. One process, one SQLite file.** A single box serving one business runs tens of agents and
thousands of events a day, which SQLite in WAL mode handles easily. It needs no other server to
install, back up or upgrade. Commits use `synchronous=FULL`, so a committed state change survives
power loss. *Rejected:* Postgres, Temporal, NATS, Redis and Kubernetes. Each is another server to
run on an appliance, and none is needed at this scale. If a hosted multi-tenant version comes
later, it can run one daemon per customer before anything has to be shared.

**3. The API contract is generated from Rust.** API types derive `ts_rs::TS`. `cargo test`
writes them to `apps/web/app/bindings`, and `pnpm check` typechecks the UI against them, so
client/daemon drift is a compile error. *Rejected for now:* OpenAPI (utoipa). Worth it once
third parties consume the API.

**4. Local-only until there is authentication.** The permission model today is "can reach the
loopback socket". `directord` refuses to bind a non-loopback address, and it rejects requests
whose `Host` isn't a loopback name, which blocks DNS rebinding from web pages. Remote access
comes with real auth, likely `tailscale serve` in front of the loopback daemon, trusting
Tailscale's identity headers.

**5. The desktop app bundles the UI and calls the daemon by URL.** It works offline (it shows
"can't reach directord" rather than a blank window), at the cost of possible version skew with
the daemon. The daemon allows CORS from the two Tauri origins only. The window has no Tauri IPC
permissions because nothing uses them yet.

**6. Rust daemon, TypeScript UI, nothing else.** Two languages, one per side of the API.
*Rejected:* a Go backend and a Python agent runtime. The agent runtimes we drive (Claude Code,
Codex) are separate CLIs we talk to over stdio, so we don't need their SDK language.

**7. Money is integer nanodollars (`UsdNanos`).**

- Amounts that arrive as JSON doubles are rounded once, at the edge.
- Price strings, up to 22 decimal places, are parsed digit by digit.
- Every value stays within ±$9M, so it is exact as a JavaScript number too.
- A model call's cost includes what a BYOK provider billed the business's own key, not just
  OpenRouter's fee.

*Rejected:* f64, which breaks at the first subtraction, and a decimal crate, which means one more
dependency plus a string type in the UI.

**8. An agent turn is a durable log, not a request.**

- **Steps.** `POST /api/chat` starts the turn and returns at once. Each model reply and tool
  result is committed as it happens.
- **Exactly once.** A tool that writes commits its effect and its result in one transaction, so
  after a crash a call either finished or never ran. The next turn's repair step marks unfinished
  calls "not run".
- **No automatic resume.** That would spend money with nobody watching.
- **Hard limits:**
  - 10 model calls and 16 tool calls per reply;
  - 8,192 output tokens and 120 s per call;
  - a bounded history window.
- **Untrusted output.** Model output, including tool names and arguments, is parsed into typed
  values before anything runs.

*Rejected:* a blocking request per turn. Closing the tab would cancel a turn mid-step, and turns
outlast HTTP timeouts.

## Where the rest goes (planned, not built)

Each item below becomes a module in `directord` (or its own crate once a second binary needs
it), with its tables in `db.rs` migrations and its types in `bindings/`.

- **Agents are rows, runs are processes.** The Director, managers and workers are persisted
  entities (role, parent, memory scope, budget, permissions). An LLM process runs only while an
  agent has work, then exits. Nothing burns tokens idling.
- **Tickets and a broker.** Managers don't hold providers. They file tickets stating what's
  needed: capability, budget ceiling, deadline, and privacy class (e.g. local-only). A broker
  leases each ticket to a runtime that fits the available supply. On lease it reserves the
  ticket's maximum cost, and on completion it reconciles to actual cost, so two managers can't
  spend the same dollar.
- **Supply is three different things, each in its own unit.**
  - *Metered APIs* (OpenRouter with or without BYOK, direct providers) cost money per token.
  - *Subscription harnesses* (Claude Code, Codex) use up quota windows rather than money. Each is
    tied to an account holder and the vendor's terms, which must allow the use; they are never
    shared across customers.
  - *Local models* (Ollama, llama.cpp, vLLM) are limited by capacity rather than cost.

  The budget shows each kind separately rather than folding them into one dollar figure.
- **Runtime adapters, one module each:**
  - Claude Code over its stream-json stdio protocol.
  - Codex over `codex app-server` JSON-RPC.
  - Plain models over OpenAI-compatible chat completions, which OpenRouter, Ollama and most
    providers speak. This one exists as `chat_completions.rs`, pointed at OpenRouter.
- **Durable runs.** Every agent run appends its events in the same SQLite transaction as the
  state changes they cause. After a crash or reboot, the daemon resumes runs from that log
  instead of redoing paid work.
- **Channels.** Discord, Telegram, SMS and email adapters each map an incoming message to the
  one Director conversation, after checking that the sender is an authorized user.
- **More machines.** A node mode connects outbound to the Director and offers that machine's
  harnesses and local models as supply. Nodes never need inbound ports.
- **TUI.** Another HTTP client, in its own crate.
