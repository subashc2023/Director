# Architecture

## Today

```
 browser (LAN/Tailscale later) ─┐
 desktop app (Tauri) ───────────┼── HTTP /api ── directord ── SQLite (data/director.db)
 later: TUI, Discord, SMS, ... ─┘                    └─ serves the built web UI
```

`directord` is one Rust process. Everything else is a client of its HTTP API. The skeleton has
one feature, projects (create and list), carried through every layer: SQLite migration, API
route, generated TypeScript type, React Router route, desktop window.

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
- **Runtime adapters, one module each:** Claude Code over its stream-json stdio protocol, Codex
  over `codex app-server` JSON-RPC, and plain models over OpenAI-compatible chat completions
  (which OpenRouter, Ollama and most providers speak).
- **Durable runs.** Every agent run appends its events in the same SQLite transaction as the
  state changes they cause. After a crash or reboot, the daemon resumes runs from that log
  instead of redoing paid work.
- **Channels.** Discord, Telegram, SMS and email adapters each map an incoming message to the
  one Director conversation, after checking that the sender is an authorized user.
- **More machines.** A node mode connects outbound to the Director and offers that machine's
  harnesses and local models as supply. Nodes never need inbound ports.
- **TUI.** Another HTTP client, in its own crate.
