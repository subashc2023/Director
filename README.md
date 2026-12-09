# Director

A self-hosted chief of staff for a business's AI workforce. One always-on daemon pools every
token source the business has (API keys, OpenRouter, subscriptions such as Claude Code and Codex,
local models), and a Director agent the human talks to starts projects, staffs them with manager
and worker agents, and spends what the team puts in its pool.

This repository is the start of that: the daemon, the web UI and `director-machine`, the program
that runs on each computer, wired together end to end. They support these features:

- **Accounts and organizations.** The first visit creates the owner account; after that you sign
  in, and others join with an invite link. Each account has a personal team. An organization
  (Settings → Organizations) has members (owners, admins and members) and teams, and each team has
  its own saved keys and spend. A chat stays private to whoever started it, until they share it
  with its team to read, and runs in one team, whose keys pay for it.
- **Chats:** many sessions, each with its own provider (OpenRouter, Anthropic, OpenAI or the
  owner's Ollama), model (any the provider lists), thinking level (whichever levels the model
  has), replies as long as the model allows, context and spend. Each one is an agent loop with
  tools (allow, ask or deny per tool), a persisted transcript, and the cost of every call.
  - Replies stream in, thinking first. Any message can be copied (a reply's answer, or with its
    thinking too); editing or retrying a message keeps the earlier versions, with arrows to switch
    between them.
  - A message can carry images, PDFs and text files (attached, pasted or dropped; 10 files,
    25 MB), which go to the model in its own API's form, refused before sending when the model
    can't read them. Claude Code and Codex chats take text only.
  - Chats can be starred, renamed, archived and deleted; a deleted chat's spend still counts.
- **The Director and its agents.** Every chat you start without a folder is a chat with your one
  Director: they share its tool settings, the notes it keeps (your standing instructions, what it
  knows of you and your setup, what it has learned) and the team wiki. A chat you start with a
  folder is that project's manager.
  - Once a chat goes quiet, what it taught is kept as memory pages in your wiki; later chats are
    told the pages and search them. Memory can also read your Claude Code and Codex sessions on
    a machine (Settings → Director → Memory).
  - It hires managers and workers that report back to it. Managers hire managers and workers,
    down to six levels below the Director.
  - Their paid calls draw on the team's pool, money you put in (Settings → Usage), topped up
    weekly or kept full up to a most a month if you like. No agent has a budget of its own.
    Past the team's most an hour ($5 unless set), paid calls wait for the next hour, or until
    you say Go on; an empty pool waits for money. Calls on your machines' models cost nothing
    and never wait.
  - Each paid key can show what it really has: OpenRouter's read from OpenRouter, or what you
    enter from a provider's console, with the day it expires and what this week's pace would
    leave unused. A key that runs out makes its calls wait for money rather than fail, and they
    go on once it has money again.
  - A turn has no limit of calls or time: it stops when it repeats the same calls with the same
    results three times.
  - Stop on an agent stops and pauses everything below it too.
  - Agents can also search and read the web (search with a Tavily key), run one prompt over many
    items on a cheap model, keep a Python session and drive a terminal on your machines, and
    compact their own context. They file what gets in their way as papercuts/ pages in the wiki.
- **Asks.** An agent's tool call that needs a decision goes to the agent that hired it, which
  allows it, denies it or passes it up. What reaches you waits on the Agents page, beside every
  agent of yours and what each is doing (Settings → Director can send every ask to you).
  - With a chat's Autopilot on (its bottom-right corner), the sentinel decides its tree's asks
    instead, leaving you only what it can't settle or a protected name.
  - The count of asks you hold plus paused chats shows on the Agents item in the left strip, in
    the tab's title ("(2) Director") and, where the browser supports it, on the installed app's
    icon.
- **Notifications** (Settings → Notifications, on each device) tell you when an agent waits for
  your OK or pauses, and when a chat you started is done, only while no tab of yours is in use.
  - Safari on a Mac, Chrome, Edge and Firefox take them in the browser. An iPhone or iPad (iOS
    16.4 or later) needs Director on its Home Screen first (Share, Add to Home Screen), then
    turning them on in that app.
  - With mail set up, they can come by email too, at most one an hour for each chat.
- **Schedules** (the Agents page) start a chat with the Director from a saved message on the days
  and at the time you pick: a nightly wiki lint, a weekly report. You hear about each run as about
  any chat, and about one that couldn't start.
- **Tickets** (the Agents page) are work for later: you add them (or Save as ticket on a message),
  and so can the Director and its managers. Each waits, by priority, until the machine it needs
  is free (on power and idle, say, by rules you set there), or one with a big enough GPU, then
  runs as a new chat, one a machine at a time. When you come back to the machine, it starts
  nothing new there until it's free again.
- **Usage** (Settings → Usage, or Usage in the account menu): the pool of each team you manage
  and what it spent, then the ledger, your chats' model calls over the last 30 days, by the team that paid and where
  each went (a provider, a machine, the sentinel), then by model (input, cached and output tokens,
  cost) or by agent tree or chat. Settings → Providers
  shows OpenRouter's credit balance and this key's spend, limit and budgets, read-only.
- **Machines.** A chat's folders, files, shell, Python and terminal are on a computer running
  `director-machine`, which keeps a link open to the daemon and serves only the folders shared on
  it. A machine can also offer its model server, its MCP servers, and Claude Code or Codex to your
  chats, and a passkey can lock it against a stolen login (not against the server itself, which
  serves the page that asks for the passkey). It tells the server what it has (CPU, memory, GPUs)
  and whether it's free for tickets. See [docs/machines.md](docs/machines.md).

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) is the map of how it fits together and the decisions
behind it, with a page for each area in [docs/architecture/](docs/architecture/).

## Layout

| Path                     | What it is                                                                   |
| ------------------------ | ---------------------------------------------------------------------------- |
| `crates/directord`       | The daemon (Rust, axum, SQLite). Owns all state; serves the API and web UI. |
| `crates/director-machine`| What touches a computer's disk (file tools, folder checks, Python kernels, terminals), the model calls a machine forwards to its model server, and the `director-machine` program that serves both to a daemon elsewhere. |
| `apps/web`               | The UI (React Router 8 in SPA mode, React 19, TypeScript).                   |
| `apps/web/app/bindings`  | TypeScript types generated from the daemon's Rust API types. Don't edit.     |
| `deploy/`                | Running the daemon as a service on a Debian server: units, Caddy, backups, install and upgrade (see [docs/hosting.md](docs/hosting.md)). |
| `scripts/`               | The release that `deploy/upgrade.sh` installs: `release-linux.sh` builds it, in the image `release-image` pins, from the Release workflow or `release-linux.ps1`; `smoke-release.sh` runs it in plain Debian before the workflow drafts it; `build-machine-windows.ps1` builds the Windows machine program for both. `check-plans.mjs`: the plans index check. |
| `docs/`                  | `ARCHITECTURE.md` (the map: how it works, and why) and `architecture/` (a page per area), `hosting.md` (running a server), `machines.md` (linking a computer) and `machine-isolation.md` (running it as its own user). |
| `docs/manual`            | The agents' manual: markdown the daemon compiles in and serves as the wiki's `director/` pages. |
| `plans/`                 | One plan per significant change, with its progress. `plans/README.md` indexes them. |

## Prerequisites

Rust 1.98.1 (`rust-toolchain.toml` names it, and rustup installs it on the first build), Node
22.22 or later (`.node-version` names the one CI uses), and pnpm (its version is in
`package.json`).

```bash
pnpm install
```

## Run

The daemon listens on `127.0.0.1:7777`. Start it first; every client talks to it.

```bash
pnpm daemon
```

Then pick a client:

- **Web UI with hot reload:** put `DIRECTOR_DEV_ORIGIN=http://localhost:7778` in `./.env` and
  restart the daemon, then `pnpm web`, and open http://localhost:7778 (Vite proxies `/api`).
  Without it the daemon takes writes only from pages on its own port.
- **Web UI as deployed:** `pnpm --filter @director/web build`, restart the daemon, and open
  http://127.0.0.1:7777. The daemon serves `apps/web/build/client` when it exists, using the
  compressed copies the build writes beside each file. Installed as an app from the browser, it
  opens in its own window.
- **For UI work:** on the hot-reload server, http://localhost:7778/style shows every colour and
  control of the theme in use. `python3 scripts/seed-ui.py <data folder>/director.db` fills a fresh
  data folder (after its first account is made) with a sample team of agents; never run it on a
  real one.

The first time you open the UI it asks you to create the owner account, with a password of 15 to
256 characters. After that:

- **Invites.** Accounts are made with an invite: in Settings → Organizations, make an
  organization, then an invite link, and send it yourself (nothing is emailed). It works once, for
  7 days.
- **Open sign-up.** With `DIRECTOR_SIGNUP=open`, anyone can also make an account from the sign-in
  page, with a personal team of its own; it isn't in any organization until invited, and never
  uses the deployment's keys.
- **A lost password.** The owner makes a reset link in Settings → All accounts and hands it over;
  it works once, for 24 hours, and signs out their other devices. If the owner loses theirs, stop
  the daemon and delete the `users` row in `data/director.db`; when no account is left, the next
  visit offers sign-up again.
- **Export and delete.** In Settings → Profile, anyone can export their account and chats as one
  file (the files attached to chats are named in it, not included), and anyone but the owner can
  delete their account.

**Passkeys.** In Settings → Security, anyone can add a passkey (Windows Hello, Face ID, a phone, a
security key), after their password. Signing in then takes the password and then the passkey.
- They work at the server's public URL, or at `http://localhost:<port>` on a server without one;
  not at `127.0.0.1`, a Tailscale name or another address.
- The first one added signs out the account's other devices. Removing one takes the password;
  with none left, the password alone signs in again.
- A reset link removes the account's passkeys too.
- On a server with a public URL, adding a machine takes a passkey on the account.
- Settings lists where each passkey lives (iCloud Keychain, Bitwarden…), whether it syncs, and the
  devices it was added and used on. **Add a phone** goes straight to the browser's phone sheet; a
  computer's empty chat says so until a passkey has been on a phone.
- **When a device can't reach a passkey,** the sign-in page says how to turn on the account's
  providers there (Bitwarden on an iPhone, say) and offers Try again. Or **Approve on another
  device**: a signed-in device picks the number this one shows and taps its passkey. Or, on a
  server that sends mail, **Email me a link**: the link shows the number to pick, or, opened in the
  same browser, signs it in. Each account can turn email off in Settings → Security.
- **A sign-in approved that way is limited:** it lasts a day and can't change security settings
  (password, passkeys, other sign-ins, org admin, adding machines). It offers **Add a passkey
  here**, without the password for 10 minutes; that passkey waits until a device signed in with a passkey taps **Keep**, or until a
  week passes with none of those used. Changing the password removes waiting passkeys and ends
  every sign-in in progress. Machines
  never pin one that waits, and a new passkey unlocks a locked machine only after `lock on` runs
  there again.
- If the owner loses every passkey, run `directord passkeys-off <email>` on the server, with the
  daemon's `DIRECTOR_DATA_DIR`. It removes that account's passkeys and signs it out everywhere,
  and the password alone signs in again. The daemon may keep running.

Daemon settings are environment variables:

| Variable                    | Default                      | Meaning                                                                                 |
| --------------------------- | ---------------------------- | --------------------------------------------------------------------------------------- |
| `DIRECTOR_ADDR`             | `127.0.0.1:7777`             | Listen address. Must be loopback: the daemon serves plain HTTP.                         |
| `DIRECTOR_PUBLIC_URL`       | unset                        | The `https://` address a proxy serves the daemon at, for other computers (see [docs/hosting.md](docs/hosting.md)). |
| `DIRECTOR_SIGNUP`           | `closed`                     | `closed`: after the first account, only invites make accounts. `open`: anyone can.      |
| `DIRECTOR_SMTP_URL`         | unset                        | An SMTP service for sign-in emails, passkey notices and emailed notifications, `smtps://user:password@host:465`. Needs the public URL. |
| `DIRECTOR_MAIL_FROM`        | unset                        | Who that mail is from, `Director <director@example.com>`. Needed with `DIRECTOR_SMTP_URL`. |
| `DIRECTOR_DEV_ORIGIN`       | unset                        | A loopback origin whose page may also change state: the hot-reload server, `http://localhost:7778`. |
| `DIRECTOR_DATA_DIR`         | `data`                       | Directory for `director.db`, `secret.key` and `files/` (files attached to chats); made 0700, and logged if open to others. |
| `DIRECTOR_WEB_DIR`          | `apps/web/build/client`      | Built UI to serve; when unset and absent, API only.                                     |
| `DIRECTOR_MAX_TURNS`        | `16`                         | Chat turns that run at once across all teams (1 to 1,000).                              |
| `DIRECTOR_TEAM_TURNS`       | `4`                          | Chat turns of one team that run at once (1 to 1,000).                                   |
| `DIRECTOR_AGENT_TURNS`      | `3`                          | Of a team's, turns agents started; fewer than `DIRECTOR_TEAM_TURNS`, so yours never wait behind agents. |
| `DIRECTOR_CHAT_STORAGE_MB`  | `2000`                       | What each account's chats may hold, hires' included, in decimal MB (at least 10). The server owner's aren't limited. |
| `DIRECTOR_WIKI_STORAGE_MB`  | `128`                        | What each org's wiki may hold, its teams' pages and their history, in MB (at least 1).  |
| `DIRECTOR_REVIEW`           | `on`                         | `off` runs allowed calls unreviewed, for an eval in a sandbox (`plans/swarm-eval.md`). Debug builds only; a release ignores it. |
| `RUST_LOG`                  | `info`                       | Log filter, e.g. `info,directord::http=warn` to leave out the line each request logs.   |
| `OPENROUTER_API_KEY`        | unset                        | OpenRouter inference key: model calls, and the key spend in Settings → Providers. Or Settings. |
| `OPENROUTER_MANAGEMENT_KEY` | unset                        | OpenRouter management key, read-only: the credit balance. Or Settings.                  |
| `ANTHROPIC_API_KEY`         | unset                        | Anthropic key for sessions on Anthropic. Or Settings.                                   |
| `ANTHROPIC_WORKSPACE_ID`    | unset                        | The workspace (`wrkspc_…`) Anthropic calls run in; needed with a key not scoped to one. |
| `OPENAI_API_KEY`            | unset                        | OpenAI key for sessions on OpenAI. Or Settings.                                         |
| `TAVILY_API_KEY`            | unset                        | Tavily key for the `web_search` tool, offered only with one. Or Settings.               |
| `DIRECTOR_OLLAMA_URL`       | unset                        | An OpenAI-compatible model server's `/v1` root. Unset: off. Server owner's teams only.  |
| `DIRECTOR_MODEL`            | `anthropic/claude-haiku-5.5` | An account's first chat's model; later ones start with the last chat's. A `:free` model costs nothing. |
| `DIRECTOR_SUMMARY_MODEL`    | Gemma 4 26B A4B, then Nemotron 3.5 Lightning (`:free`) | The free models that label long messages and title new chats, in order: OpenRouter `:free` ids or `ollama:<model>`, comma-separated. `off` stops them. A paid model stops the daemon from starting. |

Other providers' base URLs are fixed. The daemon ignores the SDKs' variables such as
`ANTHROPIC_BASE_URL`: following one would send that provider's key wherever it points.

**What a call costs.** OpenRouter reports each call's cost. Anthropic and OpenAI report only
tokens, so the daemon estimates the cost from OpenRouter's public price list (read at most once an
hour), including prompt-cache and long-prompt prices; the UI marks these costs with `≈`, and the
prices of each model priced this way with ⓘ. A model the list
doesn't have is unpriced, never counted as free. Ollama calls cost nothing.

**Where a key comes from:**

- **Saved in the app.** Settings → Providers, for your personal team or a team of an organization
  you own or administer. A saved key belongs to that team, wins over the environment, and applies
  from the next call without a restart. Removing it makes the environment's key apply again. The
  team's members use it without seeing any of it.
- **The environment.** That includes `./.env`: the daemon loads it from its working directory at
  startup. It never overrides variables that are already set, and it can also hold the other
  variables above. These are the deployment's own keys: only the first account's team uses
  them, and other accounts never see whether they are set.
- **Errors.** A missing key makes the features that need it answer 503, naming both ways to set
  it. A key that is set but empty, or a malformed `.env`, stops startup. OpenRouter's model
  catalog needs no key; Anthropic's and OpenAI's model lists need theirs.

Saved keys are encrypted (AES-256-GCM) in `director.db`, with a master key in `<data
dir>/secret.key`, created at first start. Keep a copy of both, but store them apart, since together
they open every saved key. A copy of `director.db` alone has no usable keys, and without the
original `secret.key` a saved key shows as unreadable and must be entered again. Clients only ever
see where a key comes from and its last four characters.

The daemon computes the UI's Content-Security-Policy from the `index.html` it finds at startup, so
restart it after rebuilding the UI.

## Hosting and machines

[docs/hosting.md](docs/hosting.md) covers reaching the daemon from other computers (the public URL,
a proxy, limits, health and logs), running it as a service on a Linux server, and backups.
[docs/machines.md](docs/machines.md) covers `director-machine`: joining a computer, what it shares
and runs for your chats, its model server, MCP servers, Claude Code and Codex, the lock, and running
it as its own user.

## Check

```bash
pnpm check
```

Runs:

- `cargo fmt --all --check`;
- `cargo clippy --workspace --all-targets -- -D warnings`;
- `cargo test --workspace`, which also regenerates `apps/web/app/bindings` and
  `crates/directord/schema.sql` (in CI, a stale `schema.sql` fails);
- `pnpm --filter @director/web check`: Biome's lint, the TypeScript typecheck, then the web app's
  tests (Vitest: the plain modules' in Node, components and hooks in happy-dom);
- `pnpm --filter @director/web build`.

While working, run only the part you changed:

- `cargo test -p directord <test name>`;
- `cargo test -p director-machine <test name>`;
- `pnpm --filter @director/web typecheck`, or `pnpm --filter @director/web check` to run its tests
  too.

Changing an API type in Rust without updating the UI fails the typecheck.

The theme test fails in two cases:

- **Contrast.** Some palette and accent pair in `apps/web/app/themes.ts` leaves text, controls or
  states below their contrast minimum. The rules are in `theme-check.ts`.
- **Colour use in the stylesheets** (`apps/web/app/styles/`, which `app.css` lists). A file uses a
  colour value, or a variable that isn't a theme token. All colours come from tokens.
