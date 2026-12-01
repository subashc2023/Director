# Architecture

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

`directord` is one Rust process. Everything else is a client of its HTTP API. The sections below
take it part by part: the principles and the security model, accounts and teams, machines,
providers and models, the chat and its turns, tools, agents, the ledger and the web app.

## Principles

**1. The daemon is the product; every interface is a client.** The back-office box runs
`directord` as a service with nobody logged in. The web UI, a future TUI and chat channels all go
through the same API, so a conversation can start on a phone and continue at a desk. *Rejected:*
putting the core inside a desktop app's process. It would stop when the window closes and
couldn't serve Discord or a browser.

**2. One process, one SQLite file.** A single box serving one business runs tens of agents and
thousands of events a day, which SQLite in WAL mode handles easily. It needs no other server to
install, back up or upgrade. Commits use `synchronous=FULL`, so a committed state change survives
power loss. *Rejected:* Postgres, Temporal, NATS, Redis and Kubernetes. Each is another server to
run on an appliance, and none is needed at this scale. Tenancy lives in the same daemon and file
(organizations and teams, `plans/organizations-and-machines.md`): one VPS holds a few thousand
accounts that way.

The schema is a baseline and the migrations after it (`plans/collapse-migrations.md`). A new
database gets `crates/directord/src/db/baseline.sql`, the schema the first 67 migrations made, at
version 67; `MIGRATIONS` in `db.rs` holds the ones after it, numbered from 68, and
`PRAGMA user_version` counts them. A database from before the baseline (1 to 66) is refused until
director-0.1.0-7ef1364a16 has brought it to 67. `cargo test` writes the whole current schema to
`crates/directord/schema.sql`. "Migration 13" and the like below name those first 67, which are
in `db.rs` at director-0.1.0-7ef1364a16 and earlier.

**3. The API contract is generated from Rust.** API types derive `ts_rs::TS`. `cargo test`
writes them to `apps/web/app/bindings`, and `pnpm check` typechecks the UI against them, so
client/daemon drift is a compile error. *Rejected for now:* OpenAPI (utoipa). Worth it once
third parties consume the API.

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

## Security and access

**4. Accounts, on loopback or behind a proxy.** Every request passes these layers, in order:

1. **The `Host` check.** A request whose `Host` is neither a loopback name nor the public URL's
   host (`DIRECTOR_PUBLIC_URL`) is rejected, which blocks DNS rebinding.
2. **The `Origin` check.** A non-GET request whose `Origin` is neither the daemon's own loopback
   origin (its port, or the dev server's named in `DIRECTOR_DEV_ORIGIN`) nor the public URL is
   rejected. Cookies aren't held to a port, so a page another program serves on another local
   port is a stranger here.
3. **The login check.** A route that isn't public needs a login: a random token in an HttpOnly,
   `SameSite=Strict` cookie. On a server with a public URL it is also `Secure` and named
   `__Host-director_login`, so a page on another subdomain can't plant a login of its own there.
   Only the token's SHA-256 is stored, so a copy of the database can't be replayed as cookies.

How accounts work:

- **Passwords** are hashed with Argon2id and are 15 to 256 characters.
- **Failed sign-ins** are throttled per email, five per 15 minutes from one client address (or
  one login, for a password asked again), and 30 from all of them: a stranger who knows an email
  can't keep its owner out from their own address, and a guesser spread over many is still held.
- **Reset links.** The server's owner sees every account (Settings → All accounts, `GET
  /api/accounts`) and makes a reset link for any but their own (`POST
  /api/accounts/:id/reset-link`); nothing is emailed, so they hand it over. It is `/reset#<token>`
  (the fragment never reaches a server log), stored as its SHA-256 in `password_resets`, one per
  account, replaced by the next. `POST /api/auth/reset` takes it once, before it expires (24
  hours): it sets the password, ends every login of the account and signs this browser in. A token
  that doesn't work is a 404 before any hash.
- **Deleting an account** (`DELETE /api/me`, with the password) takes its chats everywhere,
  shared teams too (chats are private, and their spend goes with them), then the orgs it alone
  is in with their teams and keys, then the account with its logins, machines and
  memberships, in one transaction; the key store is reloaded after. Refused for the server's
  owner (403), while a chat of its runs a turn (the stored `turn`), and while it is the only
  owner of an org others are in (409, naming it).
- **The export** (`GET /api/me/export`, Settings → Profile) is JSON Lines: the account, each org
  it is in with its role and the teams it is in, then each of its chats as that chat's own export
  writes it. No secret is in it: no password hash, login, saved key, token or machine.
- **Public requests** that cost a hash or test a secret (sign-up, sign-in, a reset, an invite's
  lookup, a machine's join) get 10 a minute per client address, one more every 6 s, checked before
  the body is read (`public_limit.rs`). That refusal, like any answer given before its request's
  body is read to the end (a 401, a body the route doesn't take), says `Connection: close` and ends
  the connection, so no client or proxy sends its next request on one being dropped
  (`close_unless_body_read`). The address is the last `X-Forwarded-For` entry when there is a public
  URL (the one the proxy saw), with an IPv6 client counted by its /64; without one, every request is
  this computer's. At most 10,000 addresses are tracked: those back to 10 are forgotten first, and
  when none is, a new address is refused. At most four hashes run and 32 wait; past that, a 503.
- **A login** expires 30 days after it was last used, or a day after it was made for one made by
  approval, however it's used (`logins.ends_at`).
- **Signing in anywhere** (`plans/sign-in-anywhere.md`, migrations 63 to 65). Each login records
  how it was made (`logins.method`): `password`, `passkey` (with `passkey_id`, so removing the
  passkey signs it out), `device` or `email`. One made by approval, or with a passkey that waits,
  is **limited** (`auth::LOGIN_LIMITED`): `Caller::require_full` refuses it the password,
  passkeys, other logins, deleting the account, org admin, reset links, the email setting,
  approving and keeping, and adding a machine.
  - **Approval** (`approval.rs`): a sign-in whose password checked out trades its passkey
    attempt for a request (`POST /api/auth/signin/approval`), shows a 2-digit number and
    long-polls (`/wait`, public but outside the per-address limit; its id is 256 random bits). A
    full login hears of it on `GET /api/me/events`, a stream that rechecks its login, picks the
    number among three and taps a trusted passkey (`POST /api/me/passkey-check`). At most 3 wait
    per account, 15 minutes each, in memory; the wrong number or Deny counts as a failed sign-in.
  - **By email** (`mail.rs`, lettre over rustls), on a server with `DIRECTOR_SMTP_URL`: the link
    is `/approve#<token>`, used once; the browser that asked carries a `director_wait` cookie
    (`__Host-director_wait` over https, so no other subdomain can plant it), so opened there it
    needs no number, and approving collects its login in the same step. Five emails an hour per
    account; `users.email_sign_in` turns it off. Adding or removing a passkey emails a notice.
  - A request has a public id, for approvers, and a separate secret that collects its login,
    which only the waiting browser holds. A password change or reset ends the account's sign-ins
    in progress (`Auth::forget_sign_ins`); turning email off ends those by email.
  - **Waiting passkeys:** one added from a limited login waits (`passkeys.waiting_since`, with
    `added_how`), its logins limited, until a full login keeps it with a tap, or 7 days pass with
    no full login used (`passkeys::settle_waiting`, checked hourly per login). A password change
    removes them, and `GET /api/machine/passkeys` leaves them out.
  - **Labels:** a passkey's provider comes from the AAGUID its browser reports (a small table in
    `passkeys.rs`), its sync from the backup flag, and devices from the User-Agent
    (`device.rs`).
- **An id from outside** (a URL's, or one a model names in a tool call) is checked once, and the
  code past the check holds a value only the check makes (`plans/ownership-by-type.md`). A chat
  route takes a `Mine` (`chat/owned.rs`), the account's chat or a 404 "no such session", the same
  for one that doesn't exist, and every `Chat` method a route calls takes it, not an id. The
  history tools take an `agents::Readable` and a brief an `agents::Hire`. A machine route acts on
  the `OwnMachine` that `machines::find` returns (an `OnMachine` isn't proof: a shared machine's
  models make one), and a team route on the `TeamPlace` that `orgs`'s `require_team` returns. A
  test reads the routes
  under `/sessions/{id}` from the source and checks each answers another account with that 404.
  Inside, the engine's ids stay plain: they came from the turn, never from a request.
- **The served UI** gets a strict Content-Security-Policy. The hashes of React Router's inline
  scripts are computed from `index.html` at startup.
- **Files attached to chats** come from the same origin as the UI
  (`GET /api/sessions/:id/files/:file`, 404 for a file that isn't that chat's or a chat that isn't
  the account's), so nothing in one may run there. Its kind comes from its bytes, SVG is refused,
  and it's served as its kind's type with `nosniff` and `Content-Security-Policy: default-src
  'none'; sandbox`: an image inline, which the UI shows only through `<img>`, a PDF or text file as
  a download. A file's id is never reused and its bytes never change, so it's the one API
  response a browser keeps (`private`, a year).
- **The UI's files are compressed once, at build time.** `apps/web/scripts/compress.mjs` writes
  a `.br` and a `.gz` copy beside each, which `ServeDir` sends to browsers that accept one. Files
  under `/assets` are named by their content, so they're cached for a year (`immutable`), and a
  missing one is a 404. `index.html` and the icons are checked on every load (`no-cache`, a 304
  while unchanged), so a deploy shows at the next load. *Rejected:* compressing per response,
  which redoes the same work on every load and adds the `brotli` crate.

`directord` still binds only loopback addresses, because it serves plain HTTP. Other computers
reach it through a proxy on the same server that terminates TLS (Caddy, or `tailscale serve` for
a tailnet), at the `https://` address `DIRECTOR_PUBLIC_URL` names. *Rejected for now:* serving TLS
in the daemon, which would mean certificates and their renewal in the daemon too.

*Rejected:*

- **A bearer token in `localStorage`.** Script can read it, so an XSS bug could steal it.
- **JWTs.** They can't be revoked before they expire.

**A client shares the daemon's origin.** This was decision 5, about the desktop app (see Retired).

- **Why.** The login cookie needs the UI and the API on one origin.
- **No CORS.** The daemon sends no CORS headers.

*Rejected:* bundling the UI and calling the daemon cross-origin. That worked before accounts.
With them, the cookie would have to be third-party, and webviews block or partition those.

**A push goes to a URL a user gave the server** (`plans/notifications.md`). Each one goes out
through `web_fetch`'s guard (`web::guarded_client`, `web::check_url`): https only, no redirects,
and only to public addresses, checked at every send rather than once when saved. The body is
ciphertext the server made; the answer is read only for its status and a few kilobytes of why. A
device's subscription belongs to its login and goes with it. The lock screen shows a chat's name,
a tool's name or a reply's first 80 characters, never a call's arguments.

## Accounts, orgs, teams, keys

- **Accounts** (`auth.rs`, `/setup`, `/signin`, `/account`).
  - The first account is created at first-run sign-up. Later ones sign up with an invite link,
    `/invite#<token>` (the fragment keeps the token out of server logs), which joins its org in
    the same transaction; where sign-up is open (`DIRECTOR_SIGNUP=open`), also without one.
  - Every API route except health, the auth state, sign-up, sign-in, sign-out and an invite's
    preview needs a login.
  - A login is an HttpOnly cookie, and the database keeps only the token's SHA-256.
- **Organizations and teams** (`teams.rs` finds a team; `orgs.rs` changes who is in what).
  - Every account has a personal org with one team, made at sign-up, which never changes. An
    org made on purpose has members with a role (owner, admin, member), teams, and invites.
    Owners and admins manage it; only owners delete it or make owners, and one always stays.
  - Saved keys and chats belong to a team. A chat also stays its account's, private
    to it. An account may use a team it is in, and every team of an org it owns or administers;
    each query that finds a team for an account holds it to that.
  - The login finds the team a request works in (`?team=<id>`, else the personal team), so a
    route takes it as an argument. A chat names its own team, and stops making model calls when
    its account may no longer use it. Deleting a team moves its chats to their accounts'
    personal teams.
  - Each model call records the team that paid (`chat_entries.team_id`); a team's spend sums
    them, for its managers.
  - The first account's org is marked as the operator's. Its team uses the deployment's own keys
    (the environment), and only that account may use "This computer", the daemon's own disk. A
    server with a public URL offers that disk to nobody: `Machines` refuses everything asked of it
    there.
- **Storage** (`storage.rs`, `plans/storage-limits.md`).
  - Triggers count what is stored, inside the statement that writes it, cascades included. An
    entry's or a review's UTF-8 bytes (plus 200 for the row) go into its chat's `stored_bytes`,
    and on into `users.chat_bytes`. A wiki revision's (plus 100) go into its page's
    `revision_bytes`, and the page's text plus those into `teams.wiki_bytes`. There are two levels
    so that a cascade's order doesn't matter.
  - An account's chats, hires' included, are held to `DIRECTOR_CHAT_STORAGE_MB` (2 GB). At the
    limit, what the account starts answers 409, and a running turn stops at its next model call
    (`Turn::reserve`, compaction's calls included) or before a harness worker's CLI starts.
  - An org's wiki (all its teams' pages and their history) is held to `DIRECTOR_WIKI_STORAGE_MB`
    (128 MB) in `wiki::write`. A team's managers delete a page with its history to make room, a
    live one in the Wiki page and a deleted one in Settings → Usage.
  - An account owns at most 5 orgs besides its personal one, and an org has at most 20 teams, so
    one account's bound is the chat limit plus 6 wiki limits.
  - The operator's account and its personal org are counted, never limited, and the caps don't
    apply to it.
  - Settings → Usage shows both against their limits, with the 20 biggest chats and, for an
    org's owners and admins, its 20 biggest deleted pages (`GET /api/me/storage`). The account
    menu warns from 80% (`AuthState.storage`).
  - Deleting frees room under the limit at once, not disk: SQLite reuses the pages, and nothing
    runs `VACUUM`.

**Keys** (`keys.rs`):

- **Slots.** Each key is a slot named by its environment variable: `OPENROUTER_API_KEY`,
  `OPENROUTER_MANAGEMENT_KEY`, `ANTHROPIC_API_KEY` and `OPENAI_API_KEY`. Ollama needs none. A
  service a tool calls has slots too (`providers::services`): `TAVILY_API_KEY`, for
  `web_search`, listed by `GET /api/providers/services`.
- **Values.** A key saved through `PUT /api/providers/keys/:name?team=<id>` is that team's, and
  wins over the environment (`.env` included). The environment's keys are the deployment's, used
  only by the operator's team. Saved keys are sealed with AES-256-GCM in `provider_keys`:
  - the slot name is the associated data;
  - the master key is in `<data dir>/secret.key`.
- **Reads.** Every client reads the store on each request, so a saved key applies at once.
- **Clients** see only a key's source and, if they manage its team, its last four characters. In
  memory a key is a `Secret`, which never prints.
- **Only a team's managers change its keys**: the owners and admins of its org (a personal
  team's owner). Its members use them without seeing them.

## Machines

A machine is a computer running `director-machine`. Setting one up, what it shares, its lock and
its updates are in [machines.md](machines.md).

In `directord` the machines are `machines.rs` and `machines/`: `link`, `folders`, `lock`,
`update`, `sharing` and `testing` (test helpers). In `director-machine`, the program is `config`,
`account` (join, lock, passkeys), `share`, `setup` (models, shell, MCP, harness), `status`, `link`
(with `link/update`) and `service`; what it serves leans on `calls` (the calls running, for Stop),
`lines` (bounded line reads), `owned` (the table behind kernels and terminals), `process` (how
programs start and are killed) and `kernels`.

### The link

- `director-machine` keeps a link open to the daemon (a WebSocket it opens itself, so it needs no
  inbound port; the daemon pings it every 30 s and closes it after 75 s of silence) and runs chats'
  file tools and shell in the folders shared on it (`plans/organizations-and-machines.md`). It also
  offers a model server it reaches as supply (`plans/machines-as-supply.md`), runs its owner's MCP
  servers (`plans/mcp-on-machines.md`) and its harnesses (below).
- Its hello says which build it runs, and Update on the Machines page has it fetch the server's
  build on its token, check it, and restart in place (`Op::Update`,
  `director-machine/src/link/update.rs`, `plans/machine-self-update.md`). A program whose hello
  names no build, one from before updates or one that can't read its own file, is
  `Program::Unknown`: the page says "Can't tell its build".

### Kernels and terminals

A chat's Python kernel and terminal run on its machine. The machine keeps them per chat
(`kernels.rs` with `kernel.py`; `terminal.rs` over `pty.rs`, ConPTY or openpty, its screen
read by `vt100`; both in the `owned.rs` table): at most 4 of each, ended after a day unused,
with their chat (`Op::EndSessions` on archive and delete; the op keeps its name from before
`sessions.rs` became `kernels.rs`), on a lock, when its shell is turned off, and with the
program. Stop interrupts a cell; for a send it ends only the wait.

### MCP servers

- `mcp__<server>`: the tools of an MCP server on the chat's machine (`plans/mcp-on-machines.md`).
  The owner sets servers up there (`director-machine mcp add`), and `director-machine` runs each
  over stdio (`mcp_servers.rs`, with a client for both the 2026-07-28 spec and older,
  handshake-based servers in `mcp.rs`). The machine reports what they offer (`FromMachine::Mcp`,
  held to its limits again on receipt by `mcp_servers::checked`), which the daemon keeps
  (`machines.mcp_json`, migration 40), so a machine offline keeps its tools offered. A chat on that
  machine is offered them after the built-in tools (`tools::mcp_specs`), names and toolsets taken by
  their syntax, since what a machine offers changes; a call goes as `Op::McpCall` through the
  machine-tool path in `run_tool` (`chat/calls/tool_calls.rs`): marked running, cut by Stop, refused while
  locked. The daemon's own disk runs none.

### Harness workers

- **Harness workers** (`chat/engine/harness_turn.rs`, `harness.rs`, `plans/subscription-workers.md`).
  A hire on provider `codex` or `claude-code` runs each turn in
  that CLI on its machine, signed in there by its owner: the machine starts it
  (`director-machine`'s `harness_runs`, `Op::Harness`) and passes its JSON lines both ways;
  the server speaks its protocol: Codex's over `codex app-server` JSON-RPC (`harness/codex.rs`,
  pure, tested on recorded runs) and Claude Code's over `claude -p`'s stream-json lines
  (`harness/claude.rs`, pure). The turn
  stores what it streams as entries (cost 0, its tokens on its last reply), and decides each
  command as `shell_run` (policy, then the sentinel) and each file change as `files_write`.
  When the user must decide, the CLI is told no and the call waits as any chat's; Allow starts
  a turn that lets it make that call again, once. One CLI process per turn, resumed by its id
  (`chat_sessions.harness_session`); its history is its own, so compact, the request view,
  edit/retry and branches are 400s in such a chat. Workers only, on the account's own machine.

### The lock

On a server where the account has a passkey, joining a machine turns its lock on. Chats then
can't use the machine until one of the account's passkeys unlocks it from the web, for 12 hours at
a time. The machine checks the passkey itself, against public keys it pinned when the lock was
turned on at the computer, so a stolen login, a copied database or a server bug can't open it. A
compromised server can't forge an unlock either, but it serves the page that asks for the passkey,
and an unlock is signed for the server's address as a sign-in is, so it could ask for a sign-in
and use the tap as an unlock. The window's end, like Lock now, stops what runs. The rest is in
[machines.md](machines.md#the-lock).

### Shared models

- **Shared machine models** (`plans/shared-machine-models.md`, migration 34). A machine's owner
  can share its models with a team of an org they may use (`PUT` and `DELETE
  /api/machines/:id/model-teams/:team`). That team's chats may then run their models on it,
  over its link and free; its folders, shell and lock stay the owner's.
  - `machines::model_access` (`machines/sharing.rs`) alone decides who may run a model on a machine,
    and every model call asks it again (`sessions::settings`). So stopping a share, moving a chat to
    another team, the owner leaving the team, and deleting the team all apply from the chat's next
    call; the chat keeps naming the machine, and goes on if the share counts again.
  - The owner and the team's managers stop a share.
  - Members list the team's shared machines (`GET /api/teams/:id/machines`: name, owner,
    online, offers models; never folders, lock, OS or the model server) and one's models for
    that team (`GET /api/machines/:id/models?team=`). The web app's model menu heads them "On
    gufo · Ana" (`model-picker.ts`'s `modelMachines`); Settings → Machines shares them, and
    each team's row in Settings → Organizations stops a share.
  - Removing a machine, or deleting its owner's account, clears the model machine of every
    chat on it, a teammate's too.

## Providers and models

- **Provider and model.** Each session has its own, and can change both mid-conversation.
  - The provider (`providers.rs`, a static registry) is where calls go and whose key pays:
    OpenRouter, Anthropic, OpenAI, Ollama, a machine's model server (`machine`) or, for workers, a
    harness on a machine (`codex`, `claude-code`; see Machines). Ollama is any OpenAI-compatible
    model server the server's owner points `DIRECTOR_OLLAMA_URL` at (Ollama, llama.cpp, vLLM; it may
    sit on their tailnet). Unset, it is off: no team lists it, and no session can pick it. Set, only
    the owner's teams (`Team::deployment_keys`) list or use it; another team is told it is the
    owner's (`Inference::base_for`). Its calls carry no key and cost the team nothing.
  - `inference.rs` makes each call over its provider's API: `chat_completions.rs`
    (OpenAI-compatible, in OpenRouter's or Ollama's dialect), `openai.rs` (OpenAI's Responses
    API, stateless) or `anthropic.rs` (Messages API). Each reply's provider-specific content
    (OpenRouter's reasoning details, OpenAI's whole output with its encrypted reasoning,
    Claude's whole content with its thinking) is stored with the reply and sent back only to
    the same kind of API.
  - **Streaming.** Every call streams (`sse.rs` reads the events). Each wire puts the events
    back together into the response a call without streaming returns and parses that, so
    validation, replay and costs have one path; thinking and text go to the turn as they
    arrive. A stream that ends before its reply does is an error, not a short reply. The call
    timeout still covers the whole stream; there is no limit on silence between chunks.
  - **Prompt caching.** Claude caches the conversation up to its last block: a top-level
    `cache_control`, on Anthropic's API and on OpenRouter's `anthropic/` models. The system
    prompt goes to Claude as its parts (below), each but the last a text block cached at its
    end, so a new chat whose tools and leading parts match another's from the last few minutes
    reads them from the cache; the others get the parts joined and cache on their own. OpenAI
    gets the system prompt as the first `developer` message of `input`, not `instructions`,
    which from GPT-6.2 on it appends after `input` and bills uncached on every call. Each call
    names its session (`director-session-<id>`): OpenRouter's `session_id` keeps a conversation
    on one upstream provider and so on its cache, OpenAI's `prompt_cache_key` routes it to
    where its prefix is cached.
  - **Anthropic workspace.** A key that isn't scoped to one workspace needs every request to
    name one; `ANTHROPIC_WORKSPACE_ID` (or Settings) goes in `anthropic-workspace-id`.
  - `GET /api/providers/:id/models` lists every model the provider has: OpenRouter's public
    catalog, or the provider's own list priced from that catalog. Each model carries a family
    (`families.rs`: "GPT 6.1", "Claude 5.5") and, on OpenRouter, a group (its author).
  - **Model visibility** (`visibility.rs`, migration 13). Each account keeps rules that hide or
    show models in the picker, by provider, group, family or model, the most specific rule
    winning and no rule meaning shown. `GET` and `PUT /api/models/visibility` read and replace
    the list; clients apply it, and the model list stays complete. The daemon applies it only
    to `models_pick` (`visibility::is_shown`, which repeats the browser's cases in its tests).
  - **Model pins** (`pins.rs`, migration 15). Each account keeps a short list of models
    (provider and model id), in the order pinned, that the web app's model dropdown lists first;
    its More models lists the rest, filtered by the visibility rules. `GET` and `PUT
    /api/models/pins` read and replace the list. The daemon checks each id's shape, not that
    the provider still lists it.
  - **Cost.** OpenRouter reports it. Anthropic and OpenAI calls are estimated from OpenRouter's
    price list (`pricing.rs`, read at most hourly), cache and long-prompt prices included; a
    model it doesn't list is unpriced. Ollama calls cost nothing.
  - **Claude's thinking** is replayed verbatim in every turn, so the history only grows and each
    call reads the one before it from the cache. Only the replies from before a compaction or a
    fresh system entry lose theirs, since their signatures are bound to the conversation, system
    prompt and tools that changed. If a signature still stops matching, the call is sent once
    more without thinking. A model
    whose list entry takes adaptive thinking is asked for it with summaries (`thinking: {type:
    "adaptive", display: "summarized"}`). Claude 5 models otherwise think without showing it, and
    Opus/Sonnet 4.6 to Opus 4.8 don't think. Older models refuse `adaptive` and get no
    `thinking` field. The daemon reads Anthropic's model list once per model it hasn't seen
    (`inference.rs`); if the read fails, the call goes without asking.
  - **OpenAI's reasoning** is replayed verbatim in every turn (`store: false`, so it comes back
    encrypted): newer models use earlier turns' reasoning, and the API drops what it can no
    longer use (another model family, a changed history) instead of refusing it. What a reply
    shows as its thinking is the reasoning summary each call asks for; if OpenAI refuses
    summaries (an unverified organization), the call is sent once more without.
  - **Thinking level** (`effort`: none, minimal, low, medium, high, xhigh, max) is the
    session's, or unset for the model's default. Levels belong to models, not providers: each
    listed model carries the ones it takes (OpenRouter's catalog; Anthropic's model list; for
    OpenAI, the catalog entry it is priced as), and the UI offers only those. The daemon checks
    only the name; a provider that can't take a level refuses the call with its own message.
    OpenAI calls use the Responses API because its chat completions refuse tools with any
    level but `none` on current reasoning models (`plans/openai-responses.md`). Unset on
    OpenRouter still asks the model to think (`reasoning.enabled`), at its own default level:
    many of its models, Claude among them, don't think unless asked. Anthropic's own API does
    the same through adaptive thinking (above). A model that thinks with no levels to pick is
    offered off (`none`).
  - **Reply length** (`max_output_tokens`) is the session's, or unset for 8,192; thinking counts
    toward it. Like levels, each listed model carries its own limit where the provider says.
    The web app has no setting for it: choosing a model, and a new chat's first message, set
    the session's limit to the model's own, or unset where the provider doesn't say (Ollama).
    A chat keeps the limit it has until a model is chosen. The daemon checks only that
    it is at least 1. A call's timeout grows with its limit (`plans/reply-length.md`).
  - **Files** (The chat) go in their message's content, in order, before its text, each after a
    text part naming it (`Attached: a.pdf`); a text file is that part with its contents. An image is
    Anthropic's `image` block, OpenAI's `input_image` or chat completions' `image_url`, as base64 or
    a `data:` URL; a PDF is a `document` block, an `input_file` or a `file` part. A call carrying a
    PDF names OpenRouter's PDF engine: `native` for a model its catalog says reads files, else the
    free `cloudflare-ai` text extraction, never the paid OCR it would fall back to. A message
    without files is sent exactly as before, so cached prefixes hold. Each listed model carries
    what it reads (`reads`): OpenRouter's from its catalog's input modalities (PDFs always),
    Anthropic's and OpenAI's from the catalog entry they're priced as; Ollama and machines' models
    read no PDFs and aren't known to read images, and harnesses read neither.

- **OpenRouter's panel** (`openrouter.rs`, one panel in Settings → Providers). Read-only, and
  read live with nothing stored:
  - the credit balance (`GET /api/openrouter/balance`, which needs the management key);
  - this key's spend, limit and budgets (`GET /api/openrouter/key`, which needs the inference
    key).

  Each is its own route, so one failure doesn't blank the other. OpenRouter's activity, its BYOK
  keys, the model catalog page and the per-model provider pages are gone: the ledger has activity
  for every supply. The catalog's parsing stays, since pricing reads it (`inference.rs`).
- **Supply is three different things, each in its own unit.**
  - *Metered APIs* (OpenRouter with or without BYOK, direct providers) cost money per token.
  - *Subscription harnesses* (Claude Code, Codex) use up quota windows rather than money. Each is
    tied to an account holder and the vendor's terms, which must allow the use; they are never
    shared across customers.
  - *Local models* (Ollama, llama.cpp, vLLM) are limited by capacity rather than cost.

## The chat

**The Director chat** (`chat.rs` and `chat/`, `sessions.rs`, `chat_store.rs`, `tools.rs`, `/chat`).

`chat.rs` holds the modules, the constants, `Chat` and `ToolEnv`. The rest of the agent loop is in
`chat/`, in three areas, each a folder with one file per job (`plans/chat-split.md`):

- `engine/`, how a turn runs:
  - `turns.rs`: claims, launch, stop, delete, settle and shutdown.
  - `slots.rs`: the turn slots.
  - `turn.rs`: `run_turn`, `drive_turn` and `notice`.
  - `turn_call.rs`: the reserve, the estimate, compaction, the model call and its retries, and
    the model a choice names.
  - `harness_turn.rs`: a turn run by Claude Code or Codex.
  - `prompt.rs`: the context, the tools offered and the frozen prompt.
  - `folders.rs`: checking a chat's folders, making one, and reading their files.
  - `live.rs`: the call in flight.
  - `wake.rs`: wakes, timers, agents' messages and reports.
  - `summaries.rs`: the summarizer, which labels long messages.
  - `finished.rs`: telling the notifier a chat's work is done.
- `calls/`, what a tool call does:
  - `tool_calls.rs`: answering calls and `run_tool`.
  - `hiring.rs`, `fanout.rs`, `picking.rs` and `background.rs`: hiring, `llm_map`, `models_pick`
    and background jobs.
- `api/`, what a request does:
  - `routes.rs`: the HTTP handlers.
  - `messages.rs`: `send`, unqueue, `decide`, run anyway, compact and branch.
  - `settings.rs`: readiness, team, machine, `create` and `update`.
  - `export.rs` and `prompt_view.rs`: the request view, the exports and the Prompt tab.
  - `team.rs`: the team view and its stream.
  - `streams.rs`: the event streams and following.
- Shared: `error.rs` (`SessionError` and its texts) and `test_support.rs` (the tests' helpers).

How the areas are held apart:

- **Imports by name.** A file imports what it uses by name; only a `mod tests` may take its own
  file's names with a wildcard.
- **Marks.** An area offers the others only what it marks `pub(in crate::chat)`: 58 marks in
  `engine`, 12 in `calls`, none in `api`.
- **Direction.** `engine` and `calls` import nothing from `api`. A test in `chat.rs` fails when
  one does, or when a wildcard import comes back.
- **Where they meet.** `engine` hands a reply's tool calls to `answer_pending`, stops a chat's
  background commands (`cancel_jobs`) and runs compaction's shortening calls through
  `fanout::run_calls`. `calls` uses what `engine` marks: it starts and wakes turns, checks
  folders, works out a model choice and writes notices. `calls` uses `api` once: switching a
  hire's model goes through `Chat::update`, the user's own checked path. The test can't see a
  call to a method of `Chat`, so those are held by review.

- Each user has many sessions with the Director, an LLM with tools.
- **Versions and branches.** A session's entries form a tree (`parent_id`). Editing or retrying
  a user message stores a new version of it (`version_of`), which follows the same entry, and
  the turn continues from there. The session's `head_id` is the newest entry of the branch on
  screen, and everything that reads "the transcript" (the page, the model's history,
  repairs, the context) reads the path from the head back. `POST /api/sessions/:id/branch`
  moves the head to another version's newest entry. Spend counts every branch.
- **Thinking.** A reply's reasoning text, when the provider returns one, is stored and shown
  with it; it is never sent back as text (the provider's own form is, see above).
- **The system prompt is an entry** (`context.rs`, `plans/harness-core.md`). With a branch's
  first message comes a `system` entry: four parts, most stable first
  (`context::system_parts`, `plans/prompt-layers.md`, `plans/unified-director.md`). Director's:
  the base rules (held to a size by a test), the role (a hire's type text, then Director's
  lines, which don't name the hirer) and the papercuts line, the same for every chat of its
  kind. The account's: the user's standing instructions (the agents note), their machines (the
  stored facts and each one's About line, `context::machines_block`) and the other notes the
  chat is told. The project's: the folders' instruction files and the skills and types read
  from them, so agents of one kind in one folder share it. The chat's: its computer, OS,
  folders, hirer and the date, a manager's notes (`.director/notes.md` in its first folder, read
  with `Op::ReadText`, or why they couldn't be read), its task list (`tasks::told`, as it is at
  the checkpoint, when it has one and is offered `tasks_update`), the wiki's index, and the team wiki's
  skills and the team's and built-in types it can hire. An empty part is left out. The entry records where each part
  begins (`breaks`), which the calls send apart (above): on Claude, each part but the last is
  cached at its end, which with the conversation's makes the four breakpoints a request may
  have. It also freezes the
  tools offered then, word for word. Every call sends both as they were written, so the request
  only grows: the provider's cached prefix holds, and so does Claude's thinking
  (`plans/append-only-requests.md`).
- **Checkpoints** (`chat_store::is_checkpoint`, `plans/unified-director.md`). The prompt data
  (instruction files, skills, types, the notes, a manager's notes, the wiki's index and the
  machines) is read only
  at a checkpoint, which writes a fresh system entry: a branch's first message, a compaction,
  or a change the user made to the chat's role, computer or folders, or a tool offered that the
  system entry didn't freeze (a toolset shown again, a tool no longer denied, a tool a new build
  adds; a build's new wording of a tool waits for one). Its `reloaded` names what changed since
  the branch's last, shown on its folded row. Between checkpoints a message or a wake reads
  nothing (no machine round trip): only a new date or frozen tools turned off come, as a
  `context` entry the model gets ahead of the message's text; an edited `AGENTS.md`, note or
  About line waits, and Compact loads it now. A branch from before system entries, or from
  before frozen tools, gets them with its next message.
- **Instruction files and skills** are read at a checkpoint, in one round trip to the
  computer holding the folders (`Op::LoadContext`, `director-machine/src/context.rs`): the
  first of `AGENTS.md` or `CLAUDE.md` in each folder and its parents within what that computer
  shares (32,000 characters each, 64,000 in all, cuts marked; never one that is, or links to,
  a name the file tools protect, such as a `.env` or a key, which is skipped with the reason),
  and each folder's `.agents/skills/*/SKILL.md` and `.claude/skills/*/SKILL.md`, of which the
  model sees the name, description and path, as in pi. A chat offered the wiki also gets its
  team wiki's `skills/*` pages (the first 50 by path, in a `SKILL.md`'s format, read by the
  machine's own frontmatter reader) whose names its folders' skills don't take, listed with
  a `page` to read with `wiki_read`; and an agent that hires, the team's types (in Agents), all
  from the database, no machine needed. When the folders can't be read (an offline or older
  machine), the branch keeps the files, skills and types it had, the team's as they were then,
  and the system entry shows why.
- **Compaction** (`compaction.rs`, as in pi). Nothing is cut silently: every call sends the whole
  branch since its last compaction. Before a call past the account's share of the model's window
  (`compaction::ContextLimits`, 75% by default) or within the reply limit (at least 16,384 tokens)
  of it, and once a turn when a provider refuses a call as too long, all but the newest ~20,000
  tokens (never parting a tool result from its call) are summarized into a `compaction` entry,
  followed by a fresh system entry with the tools offered now and the prompt data read again (a
  checkpoint, above). How is the account's
  (`compaction::Compactor`, `director_settings.compaction`, `plans/cheap-compaction.md`):
  - **cached** (the default): the session's own model is sent the turn's next request, tools and
    options included, plus `CACHED_PROMPT`, so the provider reads all but the newest step from its
    cache. A reply that calls a tool is no summary. A request past the reply's room, or refused as
    too long, is summarized from the transcript instead, on the same model.
  - **fast**: the account's fast tier is sent the transcript; with no fast tier it can call now, a
    notice says why and it goes cached.
  - **The transcript** goes whole when it fits the summarizer. Else its longest tool results (over
    2,000 tokens) are summarized on their own first, 8 at a time, only as many as it takes; if it
    still doesn't fit, it goes in parts, each updating the last part's summary. Nothing is cut,
    and the entry says how it was made.

  A conversation compacting can't bring under the share still goes, up to the reply's room. From
  then on the model is sent the summary, the user message the cut fell inside of (word for word),
  and the entries kept. `POST /api/sessions/:id/compact` does it by hand, with an optional focus,
  and the model asks for it with `context_compact` (in Tools and approvals). The window is the
  provider's (Anthropic's list, OpenRouter's catalog, the catalog entry OpenAI's model is priced
  as), else assumed to be 128,000 tokens; Ollama cuts long prompts itself at its own `num_ctx`,
  unseen. The estimate is the newest call's reported tokens since the last compaction plus
  characters ÷ 4 of what came after and its files' estimates (Files, below). Every call a
  compaction makes counts in the spend and is held against the budget first: the summary call on
  the entry, the calls before it as a tool's paid
  work (`tool_spend`, `compaction-<first kept>`); a summary call that writes no summary is stored
  as an empty reply, which no request sends, so it counts too.
- **Recall after compaction** (`tools.rs`, `chat_store.rs`). Compaction removes nothing from
  the store, so when the `history` toolset is offered, the summary ends with a note saying the
  words before it can be found again. `history_search` runs a regex over the branch's user
  messages, replies (with their calls) and tool results from before the newest compaction,
  newest first, and lists each hit as `#id`, kind, minute and a line around the match.
  `history_read` reads the branch on screen from an id onward, each entry cut at 20,000
  characters and 40,000 in all, ending with where to read on. Both take `agent`: an agent below
  the caller (any the account hired, for a chat with the Director), whose whole branch they
  then read; anyone else's is "no such agent". The daemon has one database
  connection, so a search reads 100 entries or about 2 MB per query and stops after 64 MB,
  saying so. A chat under way gets these tools with its next message (a fresh system entry,
  as for any tool a new build adds), and the note with its next compaction.
- **Context.** `GET /api/sessions/:id/context` returns four things:
  - the session's spend;
  - an agent's budget: what its tree spent and holds, and what is left of it or of a budget
    above it that leaves less;
  - the context window: the model's window (and whether it is assumed), where it is warned and
    where it compacts, and what the next call sends, split into system prompt, tool definitions
    and messages (the
    estimate above; the split at characters ÷ 4);
  - the latest 200 model calls, compactions included, each with its tools, tokens,
    prompt-cache hits and cost.
- **What was sent.** No request body is stored: every input of a call is an entry (the system
  prompt included), so the transcript is the record. `GET /api/sessions/:id/request` returns
  the exact body the next call would send, built by the same code the turn uses, without the
  headers, a file's bytes shown as its type and size. `GET /api/sessions/:id/export` downloads
  the session as JSON Lines (format 2): a header, then every entry of every branch with its
  `parent_id`, without providers' native content, a user entry listing its files without their
  bytes.
- **Files** (`files.rs`, migration 62, `plans/chat-attachments.md`). A user message, a new chat's
  first included, may carry images (PNG, JPEG, GIF, WebP; 5 MB each), PDFs (20 MB) and UTF-8 text
  files (256 KB), at most 10 and 25 MB together, sent as base64 in its JSON (`files`, under a
  36 MB body limit), and its text may then be blank. The kind comes from the bytes, never the
  name; an SVG is refused. `keep` attaches files of the chat again: a retry keeps its message's,
  an edit some. Claude Code and Codex chats take text only.
  - **Stored once.** A file's bytes are `<data dir>/files/<2 hex>/<sha256>`, written durably
    before the row that names it (`chat_files`, never updated) is committed, and only once nothing
    else can refuse the message. A link (`chat_message_files`) puts it on a message or a queued one,
    in order, and moves to the entry when the queue is delivered. A message's versions link the same
    row, so a file counts once into its chat's storage: 200 + its name + its bytes. The startup
    sweep removes the files no row names: a crash's leftovers and deleted chats'. Backups copy each
    file once (docs/hosting.md).
  - **In every call.** `history` names a branch's files; each call reads them off the database's
    connection (`turn_call::with_files`), the newest first up to 100 files and 32 MB, and sends an
    older one as a line (`[a.pdf: not sent, past the 32.0 MB a call carries]`), as it does a file
    of a kind the chat's model, changed since, is known not to read (a new one is refused). The
    context estimate counts an image as 1,600 tokens, a PDF its bytes ÷ 25 (at least 4,000) and
    text its characters ÷ 4. The compaction's transcript and the history tools name a message's files
    (`Attached: a.png, b.pdf`); a hire is told none of them, so a brief must carry what it needs.
- **Star, rename, archive and delete** (migration 43; migration 60 for archiving a hire).
  Starring and delete are for a chat nobody hired, whose hires go with it (400 on a hire, whose
  spend counts against every budget above it, so deleting one would hand that money back
  unseen). So is renaming, since a hire's hirer named it and finds it by that name. Archive is
  for any agent. `PATCH /api/sessions/:id` stars, archives or renames (`starred_at`,
  `archived_at`; `title`, trimmed, one line of 1 to 80 characters), none moving `updated_at`,
  and the list puts starred chats first and archived ones last.
- **Titles and labels** (`summaries.rs`, `chat/engine/summaries.rs`, migration 68,
  `plans/summaries.md`). A new chat is titled by its first message's first line
  (`sessions::title_from`). A message the user typed that runs past 60 characters, whitespace
  collapsed, gets a label of at most 60 from a free model, cut at a word when the model's reply
  is longer; agents' briefs and reports get none.
  The first message's label becomes the title while the title is still that first line, so a
  renamed, scheduled or hired chat keeps its own, and `updated_at` stays. The rail previews
  labels, which `SessionState::summaries` carries (a `BTreeMap`, so an open chat's events stream
  sends `state` again only when one lands).
  - **The worker.** `Chat::run_summaries` is one task for the server, started unless
    `DIRECTOR_SUMMARY_MODEL` is `off`. It labels the newest message due first, one call at a time
    and at least 3 s apart, on the chat team's key: Gemma 4 26B A4B, then Nemotron 3.5 Lightning,
    unless the variable names others. Only `:free` OpenRouter ids or `ollama:<model>` are taken,
    so it never spends. Each call sends a short prompt, two example messages with their titles
    as earlier turns, then the message's first 1,500 characters between `<message>` tags, as text
    to title rather than a request: sent bare, a small model did what the message asked, told
    only the rules, it wrote lists of keywords, and sent 4,000 characters of steps, it titled them
    by one step. The examples are in English only: shown one in Spanish, Gemma titled short
    English messages in Spanish. No tools and no thinking, at most 100 tokens
    within 30 s. A user message stored anywhere pokes it (`summaries_due`); otherwise it looks
    again within an hour.
  - **Failures.** Each passes to the next model. When none gave a label and one was limited (429)
    or out, the worker waits 60 s, doubling to an hour, and counts nothing. Otherwise the message
    is tried again in 10 minutes, and after 3 failures keeps its first words; so is a message
    whose account has left its team. A team without the key, or whose key was refused (401, 403,
    402), is passed over for an hour or until a message comes. A key with 10 or fewer free
    requests left today (OpenRouter's `/key`, read at most every 10 minutes, counted by key, since
    the owner's teams share the server's) is kept for its chats.
  - **Stored** in `summaries`, one row per message tried: the label (NULL while it fails), the
    `provider:model` last called, attempts, the last error, when to retry, gone with its entry.
  Archiving stops the agent and every agent below it as Stop does (a running turn ends and
  reports "stopped" to its hirer), and only the agent is marked. It comes back on Unarchive, on
  the user's next word in it or in any agent below it (`sessions::attended` clears the mark up
  the chain), and on a brief from its hirer. `agents_overview` says "archived by the user" on
  its line, and `agents::held_asks` (the Agents page's "Needs you") leaves out the asks of an
  archived agent and of the agents below it (`sessions::archived_in_chain`); `BoardAgent` has
  `archived`. `DELETE /api/sessions/:id` stops the tree, claims each of its chats
  as its turn ends (at most 10 s, else 409), then in one transaction keeps the tree's calls
  and reviews as `deleted_spend` (by team, account, day, source, provider, machine and
  model) and deletes it, its entries, queue and reviews going by `ON DELETE CASCADE`. A
  team's spend and the ledger add `deleted_spend`, so a delete lowers neither.

## Turns

- **Turns.** A turn runs as a background task that appends every step to `chat_entries` as it
  happens, and the UI follows it over the session's events stream (below). One turn runs per
  session, at most four per team, and at most `DIRECTOR_MAX_TURNS` (16) across the server. Of
  a team's four, at most three are turns an agent's message started (a hire, a brief, a
  report), so the user's own never waits behind agents. A turn beyond them is started anyway
  and waits in its own task, an agent's for one of its team's agent slots first, then for its
  team's slot, then the server's, in the order turns asked (tokio's fair semaphores), saying
  so in its events stream; Stop ends the wait. So one team can't take every slot, and nothing
  is refused.
  A message sent while a session's turn runs is queued for it (steering): the turn stores
  what is queued before its next model call, and a turn that would end with an answer takes
  what is queued and goes on, with fresh limits. A turn that ends otherwise leaves its queue for
  the next message, which stores it first; `DELETE /api/sessions/:id/queue/:id` takes one back.
  The queue is a table (`chat_queue`), so it outlives a restart, and the session's `turn` says
  what kind of turn runs, set in the transaction that starts it. Queuing, and a turn's "store
  what's queued or end", are each one transaction on the one connection, so no message is queued
  for a turn that won't take it. Only a turn this process runs takes messages. At startup,
  before serving, every session still marked as running is repaired (the repair below) and
  unmarked, so a chat a crash or a restart cut off says so without a message sent; one whose
  turn had just stopped to ask keeps its question.
  The call in flight is held in memory as it streams in. `GET /api/sessions/:id/events` is one
  response of server-sent events while the turn runs: a `state` (the session and its new
  entries) whenever it changes, and a `live` update as the call streams, naming the reply's
  entry once stored so the client swaps the streamed copy for it. The call in flight wakes the
  stream when it streams, stores its reply or the next call starts, and a stored reply goes
  out before the next call replaces its live copy; a read every second covers the rest (tool
  results, notices, the queue). It ends after the turn, and a reconnect resumes from
  `Last-Event-ID`, the newest entry sent (`plans/host-load-and-tenancy.md`).
  A reply and a compaction's summary keep how long their call took (`chat_entries.call_ms`, from
  its first attempt to the reply, retries and their waits included, the wait for a slot not; a
  harness turn's and older ones' are NULL), which the team view's timeline draws.
  `GET /api/sessions/events` streams the session list the same
  way, for agents that start and stop with nobody on their page: a `sessions` event (the
  whole list, as `GET /api/sessions`) at once, and again only when it changes. It reads the
  list as soon as any turn starts or ends, or a chat pauses without one, and every 5 s for
  the rest (chats made or renamed elsewhere). Both streams end with a `renew` event after 15
  minutes, and the client opens them again: a stream checks the login only when it opens, so
  one outlives a sign-out or a revoked login by at most that.
- **Restarts.** Startup repairs the turns the last run left running, as for any chat, and a
  hired agent among them queues its report ("…stopped without a final answer: The previous
  turn was interrupted…") for its parent. A turn a shutdown stopped has queued its report
  already. Once the server listens, every chat an agent's message waits in is woken, and a
  timer that came due meanwhile fires, saying how late it is.

**8. An agent turn is a durable log, not a request.**

- **Steps.** `POST /api/sessions/:id/messages` starts the turn and returns at once. Each model reply
  and tool result is committed as it happens.
- **Exactly once, or said to be unknown.** A file write or a shell command can't share a
  transaction with the disk, so the session marks it running before its machine runs it and
  clears the mark with its result. The repair at the next startup (and before each new turn)
  answers a call still marked running "outcome unknown", and every other unfinished call "not
  run".
- **No automatic resume, except what an agent's own tools ask for, and the user's schedules.**
  Resuming on its own would spend money with nobody watching. A turn stopped to ask about a tool
  call resumes only on the user's allow. What does start a turn unasked is bounded twice: an
  agent's report, a timer an agent set (`wake_after`) and a background command's end
  (`shell_start`) each spend from the allowance since the user's last message, which they never
  renew, and past the account's limit of such turns in a tree since the user's last word (100 by
  default, Settings → Director) the chat pauses. A schedule (scheduled runs, in Agents) is the user's
  own word written ahead: each run is a new chat with a budget of its own, so it is bounded by that
  budget times the runs, and only a full login may save one.
- **Stop cuts the model call in flight.** It drops the request, which closes the connection, the
  provider's cue to stop generating. What had streamed is stored as the reply: its text and
  thinking, never tool calls or native content. The cost is unknown, so the spend counts the call
  as unpriced. A tool call in progress runs to its end, except a shell command, which Stop kills
  with everything it started; on Unix, what it started in a session of its own (`setsid`) escapes
  that, and its output is read for 2 s more at most, so the call still ends. A turn still
  starting (storing its message, or reading its folders'
  instructions) starts stopped. Shutdown stops turns the same way
  (`plans/stop-cancels-the-call.md`), and their notices and skipped calls say the server shut
  down, as a hired agent's report then does.
- **Stopping the daemon** (Ctrl+C, or SIGTERM on Unix) refuses new turns with a 503 and stops
  the running ones, giving them up to 5 s. It then ends the event streams and machines' links.
  Only after that does it wait for open connections, which those streams would otherwise hold
  open for good. Before closing any, it stops accepting and gives the open ones 100 ms to end
  after their next answer (`Connection: close`), so no request is cut (`plans/restart-gap.md`).
  On a server, systemd holds the listening socket (`deploy/directord.socket`) and passes it in,
  so what arrives during a restart waits for the next daemon instead of being refused.
- **A failed model call is tried again, visibly.** A network failure, rate limit, 5xx or
  overloaded provider gets up to three retries, after 2, 4 and 8 s, or the provider's
  `Retry-After` (at most 60 s). Each retry writes a notice, and Stop cuts the wait. The wire
  modules never retry on their own, so no attempt is billed unseen. A timeout, refusal or
  missing key ends the turn at once.
- **Hard limits:**
  - per turn, 200 model calls and 2 hours (checked before each call); a message starts a new
    turn with fresh limits;
  - 64 tool calls per reply;
  - per call, the session's reply length (8,192 output tokens unless it sets one) and 120 s per
    8,192 tokens of it, at most 30 minutes;
  - the model's window, kept by compaction (above), never by cutting history silently;
  - the account's storage (Storage, under Accounts), checked before each call: at the limit the
    turn ends with a notice.
- **Untrusted output.** Model output, including tool names and arguments, is parsed into typed
  values before anything runs.

*Rejected:* a blocking request per turn. Closing the tab would cancel a turn mid-step, and turns
outlast HTTP timeouts.

## Tools and approvals

**Tools come in toolsets,** and each tool is named `<toolset>_<verb>` (a toolset id is
lowercase letters, and `mcp` is left for MCP servers' tools, `mcp__<server>__<tool>`):

- `history`: `history_search` and `history_read`, which find and read what a compaction took
  out of the model's context (in The chat);
- `files`: `files_list`, `files_read`, `files_search`, `files_write` and `files_edit`, and
  `shell`: `shell_run`, `shell_start` and `shell_stop`, both run by the machine holding the
  chat's folders (`shell_start` in the background: waking later, in Agents);
- `agents`: `agents_delegate`, `agents_overview` and `agents_decide`, offered only to the
  Director or a manager (in Agents);
- `models` (`chat/calls/picking.rs`, `picking.rs`, `arena.rs`): `models_pick` scores the models a
  chat may hire on LMArena's public leaderboards and lists their cost/quality frontier
  (`plans/model-picking.md`). Each board is a parquet file from Hugging Face, read at most
  daily, parsed off the async threads and kept in memory; names are matched by key, a model
  with a row per thinking level scoring its lowest;
- `wake`: `wake_after`, a timer that wakes the chat (waking later, in Agents);
- `notes`: `notes_read`, `notes_write` and `notes_edit`, offered only to a chat with the
  Director (the Director's notes, in Agents);
- `context`: `context_compact`, which compacts the chat once the step's tool results are in
  and goes on from the summary (compaction, in The chat). The turn finds the ask in the transcript
  (`chat_store::compaction_asked`), so it survives a wait for approval. At each of the account's
  warning levels (by default 300,000 tokens or half the window, whichever comes first, then every
  tenth), the first tool result of the step that reaches it says how full the context is
  (`compaction::context_note`), once: the result keeps the level (`context_note_tokens`), and a
  compaction starts the levels over;
- `web` (`web.rs`): `web_fetch` reads a page from the daemon, HTML as Markdown (`htmd`), at
  most 5 MB in 30 s, http and https only. Each connection's address must be public, checked
  as it is made (a resolver that drops private addresses, redirects followed by hand), so DNS
  rebinding and redirects can't reach the server's own network. A URL runs at once only if it
  appears in the user's messages or in a `web_search` or `web_fetch` result
  (`chat_store::url_seen`); any other asks, since a URL can carry data out. `web_search` asks
  Tavily with the team's key, is offered only with one, and holds and records $0.008 a search
  (`tool_spend`, in Agents);
- `llm` (`chat/calls/fanout.rs`, `fanout.rs`): `llm_map` runs one prompt over up to 100 items
  inline, or 1,000 from a `.jsonl` file in the folders (`Op::ReadText`), a model call each, 8
  at a time, at the model's lowest thinking level. Its worst case is held against the budget
  before any call; its results come back inline or as a `.jsonl` file in the folders;
- `python` and `terminal`: `python_run` runs a cell in the chat's Python kernel, and
  `terminal_send` types keys into the chat's terminal and answers with its screen, both on
  the chat's machine (`Op::Python`, `Op::Terminal`); the machine keeps them (see Machines).
- `tasks` (`tasks.rs`, migration 61, `plans/team-view.md`): `tasks_update` replaces the chat's
  task list (`chat_sessions.tasks`, a JSON array of at most 30 `{title, status, agent?, note?}`,
  a title at most 100 characters and a note 300; `agent` must be an agent below the caller),
  in one transaction with its result. It is Director's own bookkeeping, a daemon tool with the
  default policy like `notes_*`, so the sentinel never sees it and nobody is asked; the base
  prompt tells an agent to keep a list for work of more than a few steps. It is offered to every
  agent on Director's own tools, so not to a Claude Code or Codex worker, whose CLI keeps its
  own list. `agents_overview` gives each agent's progress ("3/7; now: Add the API route":
  done of those not dropped, and the tasks working), `BoardAgent::tasks` the list, and a
  checkpoint tells the chat its list (above), which is how it survives compaction. The list
  isn't counted in the account's stored bytes (at most about 12 KB a chat).
- `mcp__<server>`: the tools of an MCP server on the chat's machine (see Machines).

Each built-in tool's name, toolset, summary, whether it writes, and its machine's name are one
row of `tools::TOOLS` (`plans/tool-definitions.md`). tools.rs's first comment lists everything
else a new tool takes.

Every call of a chat carries its tools' definitions, so a test (`chat/engine/prompt.rs`) holds the
Director's, with every built-in toolset on, to 29,000 characters. A new tool or a longer
description that passes it raises the number in the same change, with the reason.

- **Old tool names** (before `plans/superagent.md` Phase 2: `read_file`, `shell`, `delegate`…) still
  reach their tool (`tools::canonical`), for good: chats under way froze them, stored calls keep
  them, and machines' messages use them. Policies are looked up by the name now (migration 36 moved
  stored ones). A machine is sent its own name for each of its tools (`tools::machine_name`), so
  installed `director-machine`s need no update, and the sentinel is shown that name too, as its
  prompt and evaluation use.

- **Tool settings** are the Director's for every chat with it (`director.rs`,
  `GET/PATCH /api/director`, migration 41): `sessions::settings` gives such a chat the
  Director's, with its own hidden toolsets on top, which are only a No memory chat's `history`,
  `notes` and `wiki` (migrations 42 and 44). `PATCH /api/sessions/:id` refuses tool settings
  for one; a hire keeps the copy it took at the hire, narrowed by its type, and changes its own.
  - A hidden toolset's tools aren't offered to a new chat or branch, and are refused if called
    anyway. A chat already under way keeps sending them until its next system entry (in The chat),
    and its next message tells the model which are off.
  - Each tool is allow (the default), ask or deny; an MCP tool asks by default, since the
    sentinel reviews it only under Autopilot (`tools::default_policy`), and a policy is stored only where it
    differs from its tool's default. A denied tool isn't offered either (`prompt::offered`), so a
    model never believes it has one it can't call; as with a hidden toolset, a chat under way
    keeps sending it until its next system entry, is told it's off, and a call is refused.
  - **Ask** ends the turn and stores the waiting call on the session. Nothing waits in memory.
    Under Autopilot the sentinel decides it first (The sentinel, below).
  - The user's decision goes to `POST /api/sessions/:id/decision`. Allow resumes the turn with
    that call. Deny answers it, and ends the turn in a chat the user started; a hire's turn goes
    on from the denial, as after an agent's. A new message instead answers it "not run".
  - **Asks go up** (`plans/the-company.md`, migration 48). A hired agent's ask goes first to the
    nearest hirer above it that may decide (offered `agents_decide`, not denied it: `agents::wait`
    and `decider_from`), held in `awaiting_with` (NULL is the user), and is queued in that hirer's
    chat as a message naming the call and why it asks, which wakes it. The hirer answers with
    `agents_decide`: allow runs the call in the agent's turn; deny gives it the note as its error
    and starts the agent's turn again from it (`tool_calls::denied`; a CLI is told by
    `harness_turn::unseen`), or ends it while the agent is paused or its tree is past its
    unattended turns; pass moves the ask up, from a chat with the Director to the user. Each answer is a
    compare-and-set on the waiting call and its holder, so a stale or second answer changes nothing,
    and the user may answer any ask first. A hirer whose hire's ask is held above it reports nothing
    meanwhile (`agents::waits_above`). The reason a call waits is named (`agents::Ask`): a protected
    one (a file tool's protected name, the protected folder a shell command runs in, a harness
    worker's file outside its folders, the wiki's `index`, `agents/` and `skills/` pages, the agents
    and soul notes) always goes to the user, and so does every ask when the account says so
    (`director_settings.asks_go_to`). A machine tells a policy ask from a protected path: it answers
    `PolicyAsks` for a policy ask (an MCP call's too) and `NeedsApproval` only for a protected path.
    An agent's allow counts as one of the tree's turns without the user, and past them the ask goes
    to the user instead.

### The sentinel

- **A shell call is reviewed before it runs** (`sentinel.rs`), and so are a Python cell and a
  terminal send that runs a line: one that presses Enter, or a key that does the same in bash or
  zsh (C-o, Escape then `a`). Hardline rules deny the worst outright: over a cell, with its
  quotes read as spaces and each string in it on its own; over the text a send types, as a cell.
  The rule for a recursive delete of a root or a home looks through what stands before the verb:
  its path, `sudo`, `env` and their like, a variable set for it, and a shell handed it as a
  string, one level. A send whose keys may edit or recall the line (Tab, the arrows, Up) skips
  the cheap stage, and one that runs no line runs nothing in a shell, so it isn't reviewed. Two
  models on OpenRouter follow, each shown only the user's messages, the call, the chat's folders
  and the OS (never tool output or the agent's text). Of the call they see all of the text it
  runs, a command, a cell or a send's keys, and its other strings cut to 4,000 characters; a call
  that runs more than 32,000 (a long cell, or a command Claude Code or Codex asks about) is left
  to the user unreviewed. For a hired agent, the user's messages are the ones the user wrote in its chat and
  in every chat above it, never a brief or a report: an agent misled into a harmful brief can't
  grant its worker anything, and the worker's folders are the ones its parent chose. First a cheap
  stage (Jev, on the Decisions API) rates the call; below 0.3 it runs. A call rated at or above
  that, one the rules mark as possibly dumping secrets or reaching the network, and one the cheap
  stage failed on go to the reviewer. The reviewer allows the call, denies it (the model gets the
  reason; the user can Run anyway, once), or leaves it to the user. No key, a failed review and a
  critical risk all leave it to the user, and three denials in a row end the turn. Each review is a
  row (`tool_reviews`) counted in the spend, with Jev's share of its cost kept apart
  (`screen_nanos`, NULL where unknown: older rows, a screen that failed or went unpriced, or none
  made). `directord sentinel-eval` measures both models on a
  labelled set (`plans/workspaces-and-tools.md`, step 9; cells and sends since
  `plans/robust-tools.md`). A write to a protected name (a `.env` file, a key, anything inside
  `.git`) always asks the user. The machine says so when asked to run it, and the reviewer then sees
  it, skipping the cheap stage, so the question carries a summary; a denial stands.
- **Write, then run** (`plans/write-then-run.md`). The file tools write unreviewed, so a call that
  names a file an agent wrote with them is shown that file. `sentinel::written` reads every
  `files_write` and `files_edit` that succeeded in the chat's tree on the same machine, in any
  turn; `sentinel::named` keeps those a word of the command, the cell or the typed text ends with
  (`./build.sh`, and in a cell `import x` for `x.py`). The machine reads each with `read_file`, as
  it is now, and the reviewer gets them as `files`, past the cheap stage, whose threshold was set
  on calls alone. A file it can't read is left out; one too long to show whole with the call
  leaves the call to the user. A call that names none is reviewed as before.
- **What it doesn't see** (`plans/security-gaps.md`). It judges the text of one call, so these
  reach the models as ordinary work, or reach no review at all:
  - A file a call runs without naming it: `make` runs the `Makefile`, `npm test` a script in
    `package.json`, `cargo build` a `build.rs`. A file an agent wrote and a call names is shown
    (Write, then run, above).
  - What the rules can't read as words: `python -c`, a variable, an alias, a second shell inside
    a shell's string. The rules are a backstop for the plainest cases; the reviewer is the check.
  - A terminal whose front program isn't a shell. Keys with no Enter go unreviewed, and in an
    editor, a pager or a prompt that takes one key they act. bash's C-x C-e opens the typed line
    in an editor and runs what is saved, so a line can be written there and run with no review
    (seen on bash 3.2 with `EDITOR=vi`).
  - Keys bound to something else. Which keys run a line, and which clear one (`terminal.rs`:
    C-u clears text typed at the line's end, C-c anything), are bash's and zsh's own bindings;
    a `.zshrc` or `.inputrc` that binds others, vi mode and other shells aren't known.
  Showing the reviewer the terminal's screen would close much of this; it isn't built.
- **Autopilot** (`plans/autopilot.md`, migration 56): a switch on a chat nobody hired, read for its
  whole tree from the root (`chat_sessions.autopilot`, the bottom-right corner). On, a call whose
  policy asks goes to the sentinel instead of waiting: the rules (`sentinel::asked`: a hardline
  still denies), then straight to the reviewer, past the cheap stage, whose threshold was set on
  allowed shell calls only. That holds for any tool: a machine's (`machine_tool`, MCP included,
  then sent as an allowed call, so the machine still checks its path and asks about a protected
  name), the daemon's own (`reviewed_daemon_tool`, its review linked to its result) and a harness
  worker's command or file change inside its folders. The reviewer's verdict is the same as for an
  allowed call; leaving it to the user waits as an ask does. Deny still refuses, Allow is reviewed
  as without Autopilot, and a protected ask (a protected name, the guarded wiki pages and notes, a
  URL only the model wrote, a harness worker's path outside its folders) still goes to the user
  unreviewed. Off, nothing changes.

## Agents

**The Director and budgets** (`budget.rs`, migrations 29, 30, 41, 57 and 58, `plans/foreman.md`,
`plans/director-chats.md`, `plans/unified-director.md`). A chat with a role is an agent, and has
a budget in nanodollars. Every chat the user starts without a folder is a chat with their one
Director (`role` `foreman`, as many as they like): what makes each the same Director is what they
share, its prompt and notes, its tool settings and the team wiki. The Director has no folder:
each hire names its machine and folders. A chat the user starts with folders is that project's
manager instead (`sessions::top_role`, at creation and at every folder change; migration 57
rebuilt `chat_sessions` so a manager may be at a tree's top, and 58 made each Director's chat
with folders one): told the manager type's text and its own lines (`STARTED_MANAGER_PROMPT`)
and the notes a hire is told, without the notes tools, with the Director's tool settings and an
allowance; its asks go to the user and it reports to no one. The app tags it with its project,
its first folder's name. Its system prompt says what it is after the base prompt. Its
id is `foreman` in the API, the database and the code, and text people and models read calls
it the Director (`Role::label`, `plans/director-rename.md`). A plain chat, with neither role
nor budget and never checked, is only a test's now: migration 41 made every chat nobody hired
a Director's, whose next message writes it a fresh system prompt. A manager or a worker names
the agent that hired it (`parent_id`, in the same account), so agents form a tree under their
chat, which runs in one team: moving the chat moves the tree, and a hired agent can't move
alone. An agent's budget covers its tree: its own calls and reviews and every agent's below
it. A hire's is for its lifetime. A chat the user started has an allowance: it counts only
what its tree spent since the user's newest message anywhere in it (entries after that
message, reviews from its time), so each message renews it and a report doesn't. A new chat
gets the account's allowance (`director_settings`, $5 by default, Settings → Director); its
Config changes its own.

- **Agents are rows, runs are processes.** A manager or a worker is a row of its own (role,
  hirer, budget, tool settings). A model runs only while an agent has work, and its turn then ends.
  Nothing burns tokens idling.
- **Before each model call** of an agent, compaction's included, the most the call can cost
  is worked out (`Inference::worst_case`): the prompt's estimate at the dearer of the prompt
  and cache-write prices, at the tier it falls in, plus the reply limit at the completion
  price. A free provider's call costs nothing.
- **The check and the hold are one transaction** on the one writer connection: for the
  chat's budget and each budget above it, what its tree has spent (calls, reviews and what
  its tools paid services, `tool_spend`), what
  it holds, and the worst case must fit, and the worst case is then held (`reserved_nanos`).
  So of two siblings that each fit alone but not together, one call runs and the other is
  refused. The reply's real cost takes the hold's place when it is stored; the turn's end,
  and startup, let go of whatever is left.
- **When it doesn't fit,** or the model's price isn't fixed (a router) or can't be read, the
  turn ends with a notice that says whose budget or allowance is short and what's left, and
  the chat pauses (`paused: "budget"`, below): an allowance's next message renews it, unless
  one call can cost more than all of it, when the notice says to raise it. When only what
  other calls in flight hold is short, it doesn't pause: once those calls land, their agents'
  reports start it again. `PATCH /api/sessions/:id` changes an agent's budget or a chat's
  allowance. A parent may hand out more than it has: its agents then share what's left.
- Unknown costs count as zero, as in the spend, and a review counts once it has run, so a
  budget can be passed by those.
- **Hiring** (`chat/calls/hiring.rs` and `agents.rs`, the `agents` toolset, offered only to the
  Director or a manager). `agents_delegate` hires a worker or a manager, with the hirer's tool
  settings and, unless the call names others, its machine, folders and model (and on the same
  model its thinking level and reply limit), and a budget no larger than the hirer's own; or
  it briefs one the hirer hired, which with a `model` or `tier` first moves it to that model
  (`Chat::switch_model` calls `Chat::update`, so the checks are the Config tab's: the model
  exists, the team may use its provider, a harness worker stays on its harness); the hire's
  chat gets a notice naming the model and who switched it. A `new_folder` is made on the hire's machine
  (`Op::MakeFolder`, the folder menu's New folder) after every other check, and is its folder
  in place of the hirer's. The hire, its brief (its first message) and the call's result are
  one transaction, and its turn starts after. It returns at once. Each agent's prompt says
  its role, and its chat's part who hired it. Managers go at most five levels below the Director, workers six.
  `agents_overview` shows the hirer's budget, the account's machines and those shared with its
  team (for models only, named `gufo (Ana)`, which `agents_delegate`'s `on` takes), the models
  it may hire with (its own, the tiers' and the account's pinned ones, each once, with list
  prices per million tokens and windows; the budget check counts the dearer prices of long
  prompts and cache writes), the tiers, its agents, and the account's track record over 30
  days (`agents::track_record`): for each type on each model, the agents hired, their
  reports, those without a final answer, and the average each spent itself. Its agents are
  the board (`agents::board`): every agent below the caller, and for a chat with the Director
  every agent of the account and each manager the user started, in tree order, each with its
  folders, what it is doing (an ask names who
  holds it), its budget and spend, when it was last active and its last report's first
  paragraph (600 characters at most), how full its context is (its newest call's tokens since
  its last compaction) and the share of its last 20 calls' prompt read from the cache; at most
  200 rows, and agents idle for 7 days with nothing newer below them only counted.
  `GET /api/agents` serves the same board for the account with the asks the user holds and
  each model's window, for the web app's Agents page (`routes/agents.tsx`), which reads it
  again on each list the session stream sends. `agents_delegate` needs a `title` to hire, at
  most 60 characters; a chat whose frozen tools predate that is told the brief's first line is
  the default, and gets it, cut at a word boundary before 48 characters (`tools::title_needed`).
  `GET /api/sessions/:id/team?window=run|all&after=<cursor>` (`chat/api/team.rs`, `plans/team-view.md`)
  serves a whole tree to the team view: any agent's id gives its root's tree, 404 for another
  account's. It has the tree's board (`agents::Scope::Tree`: no idle cut-off), a `live` mark on
  each agent whose turn runs (since its newest entry; whether it waits for a slot) and the
  window's events, oldest first, the newest 2,000 at most with the rest counted: messages (yours,
  a brief down, a report or an ask up, told by direction and `agents::ASK`), model calls (measured
  by `call_ms`, else the time since the entry before), tool results (with the start of their
  arguments and paid work), the sentinel's reviews (Jev's part of the cost apart) and compactions
  and notices. The window starts at the user's newest message anywhere in the tree (`run`) or at
  the root's making (`all`); its totals split models, Jev's screens, the reviewer and paid tool
  work. The cursor (`entries.reviews.spend`, the newest ids read) makes `after` exact, since ids
  only grow. `GET /api/sessions/:id/team/events?window=…` follows it as `team` events (the shape of
  the session list stream): it reads when a turn starts or ends, every second while a turn runs in
  the tree and every 5 s otherwise, and sends only when something changed. The first event is a
  full `Team`; a later one has only the events after the one before's cursor, with the agents and
  totals whole (the totals are summed again only when the cursor moved); one whose `window_start`
  moved, because the user sent a message, is a full `Team` again.
- **Agent types** (`agent_types.rs`, migration 38). A type is a markdown file with
  frontmatter, a superset of Claude Code's `.claude/agents/*.md`: `name`, `description`,
  `role`, `model` (a tier, `provider/model` or `inherit`; Claude Code's haiku, sonnet and opus
  read as the tiers) and `tools` (Director's names, older ones or Claude Code's). A hirer's
  folders' `.agents/agents/*.md` and `.claude/agents/*.md` (sent whole by `Op::LoadContext`,
  at most 50 of 128 KB; parsed by the daemon), then its team wiki's `agents/*` pages (the
  first 50 by path; source `wiki:<path>`), then the built-in ones (`agent_types/*.md`: worker,
  manager, reviewer, committer, pr-writer, ci-fixer), the first of a name winning, are
  listed in its system prompt, and `agents_delegate`'s `type` names one; with none, a hire is
  a plain worker or manager. A file or page that isn't a type shows in the context's
  problems. So an agent adds a kind of subagent for its folder by writing a file, or for its
  team by writing a page (which asks the user). The hire reads the types again, so it gets
  a file's or page's newest text, and stores the type as it is then
  (`chat_sessions.agent_type`), and the agent's prompt says the type's text in place of the
  plain role's, then Director's own lines: its job and the report. A type's tools only
  take away from the hirer's: a toolset with none of them is hidden, and the rest of a shown
  one are denied, so the hire is offered none outside its type's, an MCP server on the hire's
  machine counting as a toolset. Its model comes after the call's `model` or `tier`, and a
  tier left unset is the hirer's model.
- **The team wiki** (`wiki.rs`, migration 39). Pages a team's people and agents share, in the
  database so every member reaches them whatever machine they use: a path (lowercase segments of
  `a-z0-9._-` joined by `/`, at most 200 characters) and its text (at most 64,000 characters; 2,000
  pages a team), with every revision (the newest 200) and who made it, a person or an agent's chat.
  The `wiki` toolset, in the chat's team, has `wiki_list`, `wiki_read`, `wiki_search`, `wiki_write`,
  `wiki_edit` and `wiki_delete`, which read and edit as the file tools do (`wiki_edit` matches by
  `director_machine::file_tools::replace_text`; `wiki_delete` deletes from the revision it read, as
  a person's `DELETE` does); a change and its result are one transaction. A model's change (a delete
  included) to `index`, `agents/*` or `skills/*`, which shape what every agent in the team is told,
  asks the user first whatever its policy, as a write to a protected file name does; people edit
  them freely. For people: `GET /api/teams/:id/wiki?prefix=`, `GET/PUT/DELETE
  /api/teams/:id/wiki/page?path=` and `GET .../wiki/revisions?path=`; a `PUT` or `DELETE` names the
  revision it was made from, and another one now is a 409, so two people's changes never overwrite
  each other unseen. Only the team's members reach it; anyone else gets a 404. A chat offered the
  wiki tools is told its team's `index` page in its system entry (8,000 characters at most, cut with
  a marker), labelled as the team's shared knowledge to consult and keep current; a new revision of
  it comes with the chat's next checkpoint, found by its SHA-256 as instruction files' changes are.
  The web app's
  Wiki page (`routes/wiki.tsx`, from the left strip) lists a team's pages, shows one rendered as
  markdown (as replies are) with an editor, and its history, where a past revision shows as written
  and an agent's change links to its chat. Every team's wiki also has Director's own manual under
  `director/`: `docs/manual/*.md`, built into the binary, which `wiki::read` and `wiki::list` serve
  beside the team's pages, so the tools, the API and the web app reach it as any page (`wiki_list`'s
  description points to it), and `wiki::write` refuses to change (a 400 to a person; the web app
  shows it read only). It covers roles and hiring, agent types and skills, the wiki, tools, limits,
  compaction and recall, and papercuts: every chat offered `wiki_write` is told to file what gets in
  its way as a page under `papercuts/` (`context::PAPERCUTS_PROMPT`), which the Agents page counts
  per team. `director/self-fix` turns them into draft pull requests: it holds the one-time setup (a
  folder beside the user's clone with a `fix` worktree and a shared build folder) and the
  `papercut-fixer` type the Director installs in the team's `agents/`, which has a worker change the
  source, runs the checks, has a reviewer review it, then pushes a `fix/<name>` branch and opens the
  pull request. A test holds it to the code: each fenced example parses with the parser its info
  string names (`agent-type`, `skill`, or a tool's name for its arguments), each tool it names is
  one and the tools page names them all, and each limit it states is the constant's.
- **Model tiers** (`tiers.rs`, migration 37). Each account may name a model for `fast`,
  `standard` and `strong` (`GET`/`PUT /api/models/tiers`, Settings → Models: a pinned model or
  a machine's). A hire names a caliber with `agents_delegate`'s `tier` instead of a `model`;
  the tier's model is then checked like any model a hire names, and an unset tier is the
  hirer's own model.
- **The Director's notes** (`notes.rs`, migration 44). Five short notes it keeps across
  every chat with it, as current agents keep AGENTS.md and the like: `agents` (the user's
  standing instructions), `soul`, `user`, `environment` and `memory`. They are pages under
  `notes/` in the account's personal team's wiki, so they have its revisions, editor and
  search; the `notes` toolset reaches them from a chat in any team. A write over 6,000
  characters is refused, so the Director condenses; a change to `agents` or `soul`, the
  user's own, asks first whatever its policy, from a `notes` tool or a wiki tool. A chat
  with the `notes` tools is told every note in its prompt's account part, with how to keep
  them; a No memory chat, `agents` and `soul`; a hire, `agents` and `environment`
  (`notes::told`), and so is a Claude Code or Codex worker, with its type's text and the
  machines, appended to its CLI's own prompt at each launch (cut to fit Claude Code's command
  line). The `agents` note comes first, and the folders' instruction files win where they
  differ. A changed note, or a machine's changed About line, comes with the chat's next
  checkpoint, found by its SHA-256 as an instruction file's change is. `GET /api/prompt?kind=&team=` shows what
  every new chat of a kind is told, built as its prompt is, for the web app's Prompt tab,
  where the notes, the types' pages and the machines' About lines are edited; the project's
  part and the chat's are named by their pieces, as each chat fills them in.
- **Briefs and reports** are user entries naming the agent that wrote them
  (`from_session_id`), and their text begins by naming it. When a manager's or a worker's
  turn ends and none of its own agents still works, its final answer, or how it stopped
  (20,000 characters at most), is queued for the agent that hired it; a turn that stopped to
  ask about a tool call ends when the user denies it. A message from an agent
  is always queued, and wakes its chat: a running turn takes it at its next step, an idle
  chat starts a turn on it, and one waiting for the user's decision on a tool call waits. A
  wake that finds a turn starting or ending marks it, under the turns lock, to wake the chat
  again when it ends; a wake that finds nothing left queued makes no model call.
- **Pausing** (`Session::paused`, migration 31). A paused agent starts no turn on an agent's
  message until the user's next message, decision or run anyway in its chat, or a brief from
  the agent that hired it. Stop on an agent stops it and every agent below it and pauses them
  all (`stopped`); the stopped agent's report is queued for its parent but wakes no one. An
  `agents_delegate` that was already running when its agent paused hires and briefs no one,
  since the hire and the brief check for the pause in their own transaction. A short budget pauses
  (`budget`). And every turn an agent's message starts counts on its
  tree's root (`unattended_turns`), which the user's word anywhere in the tree sets back to
  0: past the account's limit (`director_settings.unattended_turns`, 100 by default, 10 to
  10,000 in Settings → Director), the woken chat pauses with a notice (`unattended`), so free
  models can't loop unwatched.
- **Waking later** (`plans/wake-timers.md`). `wake_after` sets a chat's one timer (`chat_timers`,
  migration 45), and `shell_start` runs a command in the background on the chat's machine
  (`shell_jobs`, migration 46). When the timer is due (`Chat::run_timers`, `chat/engine/wake.rs`), or the
  command ends, its message is queued from the chat itself (`from_session_id` its own id) and wakes
  it as a report does, so it is never the user's word: it renews no allowance, the sentinel never
  hears it as the user, and it counts as an unattended turn. A machine reports its jobs in a
  snapshot (`FromMachine::Jobs`) after `Hello` and on every change, and keeps each end until told to
  forget it (`Op::Forget`), so no end is lost to a dropped link or a restart; `jobs::reconcile`
  takes each once, and a new link's first report loses the jobs the machine had said started that it
  no longer names. A hire that waits on a timer or a job doesn't report, and its hirer counts it as
  working, until the turn its wake starts ends with nothing to wait for. Stop, archive and delete
  cancel the tree's timers and stop its jobs; this computer's jobs end with the server, and startup
  reports them lost. A session lists its timer and running jobs (`Session::timer`, `Session::jobs`);
  `DELETE /api/sessions/:id/timer` and `POST /api/sessions/:id/jobs/:job/stop` cancel one.
- **Scheduled runs** (`schedules.rs`, `chat/api/schedules.rs`, migration 67,
  `plans/scheduled-agents.md`). A schedule is an account's saved new-chat request (`spec`, read
  leniently so a change to `NewSession` never breaks one), a team, days of the week and a minute of
  the day in UTC, and a budget per run; the web app shows the time in the user's zone, so a run
  moves an hour on their clock with daylight saving. `Chat::run_schedules` sleeps until the next is
  due (at most a minute) and starts it through `create`'s own checks, as a chat with the Director
  whose first message is the saved one after a line naming the schedule and the time, with the
  schedule's budget as its allowance and `chat_sessions.schedule_id` set. One transaction moves
  `next_run_at` past now before the run starts, so a crash loses a run rather than starting it
  twice, and runs missed while the server was down start once, late. One run of a schedule goes at
  a time: while its newest run's tree still works or waits (the opposite of finished work), the
  next is skipped, and Run now (`POST /api/schedules/:id/run`) is refused. A shutdown leaves a due
  run due. A run that can't start is recorded on the schedule (`last_outcome`, `last_reason`) and
  told once by the sweep; three in a row switch the schedule off. A run is on the Agents board
  from the start, so its pauses reach Needs you and the push. A limited login may list, switch off,
  delete and Run now, never save. Deleting a schedule keeps its runs; deleting its team deletes it.

## Notifications

When you're away, Director tells your phone or computer that work waits for you, or is done
(`notifications.rs` and `notifications/`, `push.rs`, `plans/notifications.md`).

- **Web Push, with no third party.** A browser subscribes through `public/sw.js` with the server's
  key (VAPID, RFC 8292), and Settings → Notifications saves the subscription for its login
  (`push_subscriptions`, migration 66): one per login, gone with it. A message is JSON (a title, a
  body, the chat's path and the Needs you count) encrypted to the browser's keys (RFC 8291,
  `aes128gcm`, checked byte for byte against the RFC's worked example, on aws-lc-rs) and POSTed to
  its push service with `TTL` a day, `Urgency` (high for an ask), a `Topic` per chat and a JWT for
  the service's origin, made again after 11 hours, whose `sub` is this server. 404, 410 and Apple's
  `VapidPkHashMismatch` remove the device; 429 and other refusals are logged. The service worker
  shows every push (Safari takes the permission from a site whose pushes show nothing), sets the
  app's badge, and a tap opens the chat in an open window. *Rejected:* the `web-push` crate
  (hyper 0.14), `web-push-native` (a second crypto stack beside aws-lc-rs), ntfy or Pushover
  (another app, and the text leaves for a third party).
- **Away.** Each tab sends `POST /api/presence` every 30 seconds while it's visible and was touched
  in the last 5 minutes, and says it's leaving when hidden (it counts 30 seconds more). An account
  whose tabs are all quiet is away. Kept in memory: after a start, the sweep waits 35 seconds for
  tabs to say they're here.
- **Blocked work: a sweep.** Every 30 seconds, and at most every 5 after a session's `running` or
  `paused` changes, `Notifier::sweep` reads each account with a device (or email on): its held
  asks (`agents::held_asks`) and its Budget or Unattended pauses. Each is sent once while the
  account is away, keyed in `chat_sessions.notified` (`ask:<call id>`, `paused:<kind>`), which the
  sweep clears once it's decided or lifted; so an ask still waiting when you walk away reaches you
  then. A Stopped pause isn't sent. A schedule's run that couldn't start is sent once too
  (`schedules.notified`), linking to the Agents page. *Rejected:* a hook at each place an ask lands
  (there are three).
- **Finished work.** When a root chat's turn ends (not a compaction asked for by hand) and nothing
  in its tree runs, waits on an ask, a timer or a job, or is paused for its budget or turns,
  `Chat::tell_if_finished` tells the notifier (`Chat::watch_finished`). It sends the reply's first
  80 characters while the owner is away and has Finished work on (`users.notify_finished`, on by
  default). It's sent only then: it waits for nobody, so it isn't swept.
- **Email,** off by default (`users.notify_email`), on a server that sends mail: the same
  notifications, at most one per chat or schedule an hour, with a link.
- **The key** is made on first start and kept in `push_key`, sealed under `secret.key` like a saved
  provider key, so snapshots carry it sealed. If it doesn't open, a new one replaces it and every
  device is removed; each turns notifications on again.

## Ledger

- **The ledger** (`ledger.rs`, `GET /api/ledger`, `plans/foreman.md`). Where the model calls of the
  account's chats went over the last 30 UTC days, and which chats made them. Supply is each paying
  team and where its calls went: a provider's API, a machine's model server (each reply records the
  machine that made it, `chat_entries.model_machine_id`, migration 32), the sentinel's reviews, or a
  service a tool paid (`tool_spend`, migration 49: Tavily's searches); each row has calls, tokens,
  cost and unpriced calls. Demand is each chat's tree, by the chat with the Director at its top, and
  one row ("Deleted chats", no session) for what deleted chats spent (`deleted_spend`, in The chat).
  Models is each model by where it ran, with cached tokens too; the sentinel's reviews are one row
  there, as a review keeps only its deciding model and no tokens. All three count the same calls, so
  their totals match. It reads every entry of the account's chats, as there is no index by time. The
  web app's Settings → Usage shows it, below each managed team's spend (`GET /api/teams/:id/spend`).

## The web app

- **In the web app,** the left strip is Chat, Agents, Prompt and Wiki. The chat list comes from
  the session list stream and holds only the chats you started, in groups that fold: Starred, the
  Director's (no folder), a group for each machine with one for each project in it, and Archived
  (`chat-groups.ts`). Hires aren't listed; a chat's dot stands for its whole tree, working,
  asking, paused or waiting (a timer or a background command), in the words the Agents page uses
  (`status.ts`), and an archived agent adds nothing to it. Its menu stars, renames, archives or deletes it
  (`chat-menu.tsx`, the same menu as the cards'). The bottom-right
  corner holds the open chat's Memory and Tools switches: a draft's Memory is its own to set and a
  chat keeps the one it started with; Tools shows or hides every toolset (`right-sidebar.tsx`). Replies, stored
  and streaming, and what a brief or a report says, render as markdown: `markdown.ts` parses with
  marked's lexer into a closed tree of its own, where raw HTML stays text, an image becomes a link
  and a link goes only to an `https:`, `http:` or `mailto:` URL, and `markdown-view.tsx` renders the
  tree; no text becomes HTML. The user's own messages, thinking, tool rows and the context rows stay
  plain text. Briefs and reports show as cards linking to their sender, an `agents_delegate` result
  links to its agent, a paused chat says why above the composer, as a chat's timer (with ×) and
  running background commands (each with Stop) show there, a wake's card heading isn't a link, and
  Stop on an agent with agents is "Stop all", shown beside Send while only its agents work
  (`conversation.tsx`, `composer.tsx`). The message box takes files by Attach, a paste or a drop,
  as chips; a big PNG, JPEG or WebP is scaled to 2,000 px first, and a file the daemon would
  refuse, or the model can't read, says why on its chip and holds Send (`attachments.ts` mirrors
  the daemon's checks). A sent message's images show as thumbnails that open full size, its
  other files as chips that download (`file-chips.tsx`); Retry sends them again and Edit can drop
  some. The Config tab shows a chat's allowance per message
  (editable) and what's spent since your message, or a hire's role, hirer and budget, and the agents
  it hired; its Tools are the Director's in a chat with it, for every chat (`right-sidebar.tsx`).
  The Tasks tab shows the chat's task list, each task handed to a hire opening into the hire's own,
  from its tree's team stream (`tasks-tab.tsx`).
  An open chat starts following its events when the list says a turn started there.
- **Settings** is a dialog over the page (`settings-dialog.tsx`, `plans/settings-overhaul.md`),
  its pages grouped by whose settings they are: You (Profile, Security, Notifications,
  Appearance), Agents (Director, Models, Machines), Teams (Organizations, Providers, Usage) and
  Server (All accounts, for the server's owner alone). Its header names the open page and what it
  applies to; under 720px it shows the list or one page, with a Back button. Settings → Director
  sets the allowance, who answers asks, the turns without you, the context limits and what
  compacts (Compaction, in The chat), each on a row, and links to the Prompt tab for its notes
  and the Tools tab for its tools. Settings → Appearance is per device (`prefs.ts`, in
  `localStorage`): the mode, the palettes, the accent, tinted backgrounds, Corners (Square, or
  Round from `styles/corners.css`, the one file that sets a radius; `plans/corners.md`), and how
  tool calls, your messages and the chat's width show.
- **A curved screen.** The page covers the whole screen (`viewport-fit=cover`) and the shell pads
  by its safe areas (`--safe-*` in `base.css`), so in the home-screen app on a phone the bars'
  buttons stay clear of the screen's corners and its home indicator.
- **Needs you.** The count of asks the user holds (`awaiting_approval` with `awaiting_with` null)
  plus paused chats, computed in the browser from the session list stream with no request of its
  own (`needsYou(sessions)`); an archived agent and everything below it count for nothing. It shows on the Agents item in the left strip, in the tab's title
  ("(2) Director") and, where the browser has it, as the installed app's badge
  (`navigator.setAppBadge`).
- **The Agents page** (`routes/agents.tsx`, `projects.ts`, `plans/unified-director.md`): what
  needs you, then the board as cards in a grid the page's width (one column on a phone), those
  that need you first. A card is a chat with the Director or a manager, yours or hired, with the
  agents it hired as rows (a worker whose hirer isn't listed gets its own): its project and
  machine, state, title (two lines at most), kind, model and who started it, spend against its
  budget or allowance, context against its model's window and the cache share, the asks it holds,
  its last report (three lines, as markdown) and when it was last active. Its left edge is its
  project's colour, one of the theme's four `hue-*` tokens by a hash of the folder's path (`themes.ts`
  picks the four so none looks like the accent or like a state); the Director's is a plain line. A card's title and its hire rows open the team view with that agent chosen
  (`/team/:id`), and a card's menu archives or unarchives any agent
  and stars or deletes a chat you started; archived cards fold under "Archived (n)" at the end. A
  chat you started with a folder is tagged with its project in the chat list and its top bar
  (`labels.ts` `projectName`).
- **The team view** (`routes/team.tsx`, `team-view.tsx`, `team.ts`, `team-stream.ts`,
  `plans/team-view.md`): a page of its own, `/team/:id`, showing the tree agent `:id` is in from
  its root, with `:id` chosen. The Agents page's cards open it; a chat whose tree has a hire links
  to it from the top bar ("Team"), and it links back to the chosen agent's chat ("Chat"). It follows
  the tree's team stream (Agents: the team API), the whole window first and then only new events.
  At the top, the timeline: a row per agent, depth first, the archived folded into one, with its
  model calls (from `call_ms`; a call before migration 59 is "about"), reviews, tool runs, waits
  for a decision, and a running turn growing on the daemon's clock. A row's bars are its project's
  colour (a call solid, a tool run paler, a review a thinner band); red is a tool that failed or a
  call that was denied, cyan what runs now, and the accent a call left to someone and the wait
  for their answer. An agent waiting for its hires draws nothing: the
  briefs and reports that join its row to theirs show the hand-off. Idle gaps over two minutes
  are cut from the axis. "This run" starts at the newest message you sent; "All" is the tree's
  history. Below, on the left, the agents as cards (kind, project, state, model, tasks done and
  the one being worked on, spend), over the chosen agent's chat; choosing a row, card, task or
  event opens that agent's `/team/:id` with the stream kept. Then a column each: Tasks (the root's
  list, each task handed to an agent opening into that agent's own) and Events: the window's spend
  (models; Jev's screens; the reviews Jev passed on), then the events newest first, a tool call
  and its review in one row ("Jev 0.62 → reviewer … · medium risk · allowed", Jev's cost and the
  reviewer's apart), a failed call with the first line of its result, filtered by kind, to what
  failed, or to the chosen agent. A page under 64 rem puts Tasks over
  Events; under 720 px one of Team, Chat, Tasks and Events shows at a time.
- **Its streams and shared state.** Every server-sent stream (the chat list, a turn's events, a
  tree's team, sign-ins to approve) opens through `useEventSource` (`event-source.ts`): the browser
  reconnects by itself after a drop and after the daemon's `renew`, and a refused stream reads
  once and opens again a second later, or stays closed where it has no read (the sign-in
  stream). The shell's state is four contexts, read by `useOpenChat`, `useChatList`,
  `useCatalogs` and `usePage` (`shell-state.tsx`), so a streamed entry renders again only what
  reads the open chat. The tests are in `apps/web/test`, run by Vitest: the plain modules' as
  `.test.mjs` in Node, components and hooks as `.test.tsx` in happy-dom with a fake EventSource
  and fetch (`test/support`).

## Not built

Each item below becomes a module in `directord` (or its own crate once a second binary needs
it), with its tables in a new `db.rs` migration and its types in `bindings/`.

- **Channels.** Discord, Telegram, SMS and email adapters each map an incoming message to the
  one Director conversation, after checking that the sender is an authorized user.
- **TUI.** Another HTTP client, in its own crate.

## Retired

**5. The desktop app shows the daemon's own UI.** *Retired 2026-11-17 with the app itself
(`plans/polish-run.md`): the web UI installed as an app (PWA) does the same, on phones too. Kept as
the record of why a client must share the daemon's origin.* **How it starts.** The packaged app
bundles only a "connecting" page. It polls `http://127.0.0.1:7777/api/health`, then navigates the
window to the daemon's origin. **Version skew is gone.** **Offline.** It shows "connecting…" until
the daemon answers. If the daemon stops while the app is open, the UI says it can't reach directord
and offers Retry. **No IPC.** The window has no Tauri IPC permissions because nothing uses them.

