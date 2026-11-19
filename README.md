# Director

A self-hosted chief of staff for a business's AI workforce. One always-on daemon pools every
token source the business has (API keys, OpenRouter, subscriptions such as Claude Code and Codex,
local models), and a single Director agent, the only one the human talks to, starts projects,
staffs them with manager and worker agents, and keeps spending inside budget.

This repository is the start of that: the daemon, the web UI and `director-machine`, the program
that runs on each computer, wired together end to end. They support these features:

- **Accounts and organizations.** The first visit creates the owner account; after that you sign
  in, and others join with an invite link. Each account has a personal team. An organization
  (Settings → Organizations) has members (owners, admins and members) and teams, and each team has
  its own saved keys and spend. A chat stays private to whoever started it and runs in
  one team, whose keys pay for it.
- **Chat with the Director:** many sessions, each with its own provider (OpenRouter, Anthropic,
  OpenAI or the owner's Ollama), model (any the provider lists), thinking level (whichever levels the
  model has), replies as long as the model allows, context and spend. Each one is an agent loop with tools (allow, ask or deny per tool), a persisted transcript, and the
  cost of every call. Replies stream in, thinking first. Any message can be copied (a reply's
  answer, or with its thinking too); editing or retrying a message keeps the earlier versions,
  with arrows to switch between them. Every chat is a chat with your one Director: they share its
  tool settings, the notes it keeps (your standing instructions, what it knows of you and your
  setup, what it has learned) and the team wiki. It hires managers and workers that report back
  to it, and each of your messages lets a chat and its agents spend up to its allowance ($5 by
  default, Settings → Director) before it pauses for your next one. Managers hire managers and
  workers, down to six levels below the Director. An agent's tool call that needs a decision goes to the agent that hired it, which
  allows it, denies it or passes it up; what reaches you waits on the Agents page, beside every
  agent of yours and what each is doing (Settings → Director can send every ask to you). The count
  of asks you hold plus paused chats shows on the Agents item in the left strip, in the tab's title
  ("(2) Director") and, where the browser supports it, on the installed app's icon. Agents
  file what gets in their way as papercuts/ pages in the wiki. Stop on an agent stops and
  pauses everything below it too. Chats can be starred, archived and deleted; a deleted chat's
  spend still counts. Agents can also search and read the web (search with a Tavily key), run one
  prompt over many items on a cheap model, keep a Python session and drive a terminal on your
  machines, and compact their own context.
- **Usage** (Settings → Usage, or Usage in the account menu): what each team you manage spent,
  then the ledger, your chats' model calls over the last 30 days, by the team that paid and where
  each went (a provider, a machine, the sentinel), then by model (input, cached and output tokens,
  cost) or by agent tree or chat. Settings → Providers
  shows OpenRouter's credit balance and this key's spend, limit and budgets, read-only.
- **Machines.** A chat's folders, files, shell, Python and terminal are on a computer running
  `director-machine`, which keeps a link open to the daemon and serves only the folders shared on
  it. A machine can also offer its model server, its MCP servers, and Claude Code or Codex to your
  chats, and a passkey can lock it. See [Machines](#machines).

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) has how it fits together and the decisions behind it.

## Layout

| Path                     | What it is                                                                   |
| ------------------------ | ---------------------------------------------------------------------------- |
| `crates/directord`       | The daemon (Rust, axum, SQLite). Owns all state; serves the API and web UI. |
| `crates/director-machine`| What touches a computer's disk (file tools, folder checks, Python sessions, terminals), the model calls a machine forwards to its model server, and the `director-machine` program that serves both to a daemon elsewhere. |
| `apps/web`               | The UI (React Router 8 in SPA mode, React 19, TypeScript).                   |
| `apps/web/app/bindings`  | TypeScript types generated from the daemon's Rust API types. Don't edit.     |
| `deploy/`                | Running the daemon as a service on a Debian server: units, Caddy, backups, install and upgrade (see Hosting). |
| `scripts/`               | `release-linux.ps1`: the Linux release that `deploy/upgrade.sh` installs.    |
| `docs/`                  | Architecture and decisions, and `machine-isolation.md`.                      |
| `docs/manual`            | The agents' manual: markdown the daemon compiles in and serves as the wiki's `director/` pages. |
| `plans/`                 | One plan per significant change, with its progress. `plans/README.md` indexes them. |

## Prerequisites

Rust 1.90+, Node 22+, and pnpm (version pinned in `package.json`).

```bash
pnpm install
```

## Run

The daemon listens on `127.0.0.1:7777`. Start it first; every client talks to it.

```bash
pnpm daemon
```

Then pick a client:

- **Web UI with hot reload:** `pnpm web`, then open http://localhost:7778 (Vite proxies `/api`).
- **Web UI as deployed:** `pnpm --filter @director/web build`, restart the daemon, and open
  http://127.0.0.1:7777. The daemon serves `apps/web/build/client` when it exists, using the
  compressed copies the build writes beside each file. Installed as an app from the browser, it
  opens in its own window.

The first time you open the UI it asks you to create the owner account, with a password of 15 to
256 characters. After that, accounts are made with an invite: in Settings → Organizations, make
an organization, then an invite link, and send it yourself (nothing is emailed). With
`DIRECTOR_SIGNUP=open`, anyone can also make an account from the sign-in page, with a personal
team of its own; it isn't in any organization until invited, and never uses the deployment's keys. It works once,
for 7 days. When someone loses their password, the owner makes them a reset link in Settings →
Accounts and hands it over; it works once, for 24 hours, and signs out their other devices. In
Settings → Account, anyone can export their account and chats as one file, and anyone but the
owner can delete their account. If the
owner loses theirs, stop the daemon and delete the `users` row in `data/director.db`; when no
account is left, the next visit offers sign-up again.

**Passkeys.** In Settings → Account, anyone can add a passkey (Windows Hello, Face ID, a phone, a
security key), after their password. Signing in then takes the password and then the passkey.
- They work at the server's public URL, or at `http://localhost:<port>` on a server without one;
  not at `127.0.0.1`, a Tailscale name or another address.
- The first one added signs out the account's other devices. Removing one takes the password;
  with none left, the password alone signs in again.
- A reset link removes the account's passkeys too.
- On a server with a public URL, adding a machine takes a passkey on the account.
- If the owner loses every passkey, run `directord passkeys-off <email>` on the server, with the
  daemon's `DIRECTOR_DATA_DIR`. It removes that account's passkeys and signs it out everywhere,
  and the password alone signs in again. The daemon may keep running.

Daemon settings are environment variables:

| Variable                    | Default                      | Meaning                                                                                 |
| --------------------------- | ---------------------------- | --------------------------------------------------------------------------------------- |
| `DIRECTOR_ADDR`             | `127.0.0.1:7777`             | Listen address. Must be loopback: the daemon serves plain HTTP.                         |
| `DIRECTOR_PUBLIC_URL`       | unset                        | The `https://` address a proxy serves the daemon at, for other computers (see Hosting). |
| `DIRECTOR_SIGNUP`           | `closed`                     | `closed`: after the first account, only invites make accounts. `open`: anyone can.      |
| `DIRECTOR_DATA_DIR`         | `data`                       | Directory for `director.db` and `secret.key`.                                           |
| `DIRECTOR_WEB_DIR`          | `apps/web/build/client`      | Built UI to serve; when unset and absent, API only.                                     |
| `DIRECTOR_MAX_TURNS`        | `16`                         | Chat turns that run at once across all teams (1 to 1,000), four at most per team.       |
| `RUST_LOG`                  | `info`                       | Log filter, e.g. `info,directord::http=warn` to leave out the line each request logs.   |
| `OPENROUTER_API_KEY`        | unset                        | OpenRouter inference key: model calls, and the key spend in Settings → Providers. Or Settings. |
| `OPENROUTER_MANAGEMENT_KEY` | unset                        | OpenRouter management key, read-only: the credit balance. Or Settings.                  |
| `ANTHROPIC_API_KEY`         | unset                        | Anthropic key for sessions on Anthropic. Or Settings.                                   |
| `ANTHROPIC_WORKSPACE_ID`    | unset                        | The workspace (`wrkspc_…`) Anthropic calls run in; needed with a key not scoped to one. |
| `OPENAI_API_KEY`            | unset                        | OpenAI key for sessions on OpenAI. Or Settings.                                         |
| `TAVILY_API_KEY`            | unset                        | Tavily key for the `web_search` tool, offered only with one. Or Settings.               |
| `DIRECTOR_OLLAMA_URL`       | unset                        | An OpenAI-compatible model server's `/v1` root. Unset: off. Server owner's teams only.  |
| `DIRECTOR_MODEL`            | `anthropic/claude-haiku-5.5` | The model new OpenRouter sessions start with. A `:free` model costs nothing.            |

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

Saved keys are encrypted (AES-256-GCM) in `director.db`, with a master key in
`<data dir>/secret.key`, created at first start. Keep a copy of both, but store them apart, since
together they open every saved key. A copy of `director.db` alone has no usable keys, and without
the original `secret.key` a saved key shows as unreadable and must be entered again. Clients only ever see where a key comes from and its last
four characters.

The daemon computes the UI's Content-Security-Policy from the `index.html` it finds at startup, so
restart it after rebuilding the UI.

## Hosting

The daemon serves plain HTTP on loopback only. To reach it from other computers, put a proxy that
terminates TLS in front of it on the same server, and give the daemon the address the proxy serves:

```bash
DIRECTOR_PUBLIC_URL=https://director.example.com
```

It must be `https://`, with nothing after the host and port. With it set:

- **Host and origin checks** accept that address as well as loopback. They are what stop other
  sites, and DNS rebinding, from using the API.
- **Login cookies** are `Secure`, so browsers send them over HTTPS only.
- **"This computer" is off.** The server never offers its own disk, not even to the first account.
  Chats work on machines, which can include the server itself running `director-machine`.

**Make the owner account first.** The first account made becomes the owner and uses the deployment's
own keys. So create it before the proxy is running, for example over an SSH tunnel
(`ssh -L 7777:127.0.0.1:7777 <server>`, then http://127.0.0.1:7777). After that, sign in at the
public address.

**Caddy** gets and renews the certificate itself. It passes the browser's `Host` header on, which
the daemon checks, streams replies as they arrive, and passes machines' links (WebSockets) on by
itself:

```
director.example.com {
	reverse_proxy 127.0.0.1:7777
}
```

**nginx** passes a WebSocket on only when told to. Besides its usual `proxy_pass` and
`Host` lines, give machines' links a location of their own:

```
location /api/machine/link {
	proxy_pass http://127.0.0.1:7777;
	proxy_set_header Host $host;
	proxy_http_version 1.1;
	proxy_set_header Upgrade $http_upgrade;
	proxy_set_header Connection "upgrade";
}
```

**Tailscale** reaches the daemon from your own devices only, with no public exposure:

```bash
tailscale serve --bg http://127.0.0.1:7777
```

This serves it at `https://<machine>.<tailnet>.ts.net`, once HTTPS certificates are turned on for
the tailnet. Set `DIRECTOR_PUBLIC_URL` to that address.

The join command (Settings → Machines) and invite links use the address the page was opened at,
so make them from the public one.

On a phone, open the public address and use Add to Home Screen (or Install): Director then opens
in a window of its own, with its icon.

Sign-up, sign-in (both steps), reset links, invite links, machine joins and downloads of
`director-machine` share a limit of 10 a minute per client address (then a 429), and failed
sign-ins are limited per email too. Behind a proxy the address is the last
`X-Forwarded-For` entry, which Caddy and `tailscale serve` set to the client's; a proxy that doesn't
set it puts every client on one shared limit. Without `DIRECTOR_PUBLIC_URL`, every request counts
as this computer's. With `DIRECTOR_SIGNUP=open`, accounts are limited only by that, and emails
aren't verified.

For an uptime check, `GET /api/health` needs no login. It answers 200 with the version once the
database answers a query, and 503 when it doesn't within 1 s.

The daemon logs a `request` line for each request, with its method, its route's pattern
(`/api/sessions/{id}`, never the path itself, which can hold ids and folder paths), its status and
how long it took; the web UI's files log as `web`. Once a minute it logs a `load` line:
- turns running and waiting for a slot, open event streams and linked machines;
- requests that minute by status class;
- calls to the database that minute, with the p50 and p99 of their waits for its one
  connection, each as its bucket's upper bound in milliseconds.

A p99 over 20 ms is the bar for adding read connections to the database.

To back up by hand, while the daemon runs:

```bash
sqlite3 data/director.db "VACUUM INTO 'director-backup.db'"
```

That's one consistent copy. Keep `secret.key` as well, stored apart from the copies (see "Where a
key comes from").

### On a Linux server

`deploy/` holds what runs Director as a service on a Debian server, with Caddy in front.

1. **Build a release** on a computer with Docker: `scripts/release-linux.ps1`.
   - It builds the web UI and `director-machine` for Windows on this computer, then `directord`
     and `director-machine` for Linux in the official Rust image, pinned by digest.
   - The Windows build needs Windows, and Rust at the image's version. Install that version once
     with `rustup toolchain install 1.98.1 --profile minimal`. The build links in the C runtime,
     so it runs without the Visual C++ redistributable, and it goes in `downloads/` too.
   - `director-machine` is built static (musl), so it runs on any x86_64 Linux. It goes in the
     release's `downloads/` folder, which the server hands out (see Machines). Each build fetches
     the musl target and its C compiler (Debian's `musl-tools`) into the container.
   - Its output is `target/release-linux/director-<version>-<commit>-linux-x86_64.tar.gz` and
     a `.sha256` beside it.
   - It refuses a checkout with changes, since the name says which commit it is.
2. **Copy both files to the server and unpack the tarball.**
3. **Run `sudo bash director-…/deploy/install.sh director.example.com`** once. It:
   - installs sqlite3, curl and Caddy;
   - makes the `director` user and the `director-backup` group;
   - writes `/etc/director/env` (root:director, 0640) with `DIRECTOR_PUBLIC_URL`, and Caddy's site;
   - enables the units, among them `directord.socket`: systemd holds the daemon's address and
     passes it to the daemon, so connections that arrive during a restart wait for it instead of
     being refused.

   It writes no keys: add them to `/etc/director/env`, or save them in Settings later.

   **When another proxy already owns ports 80 and 443** in a container (another stack's Caddy,
   say), give install.sh the address that proxy can reach, such as the host's end of a Docker
   network the proxy is on:

   ```bash
   sudo bash director-…/deploy/install.sh director.example.com --behind-proxy 172.19.0.1:7777
   ```

   - **Caddy is left alone.** The daemon still listens on loopback only.
     `director-bridge.socket` listens at the given address and passes each connection on to the
     daemon unchanged.
   - **The firewall is yours.** If the server has one, let the proxy's container through to that
     address. With ufw: `ufw allow in on <the network's bridge> to 172.19.0.1 port 7777 proto tcp`.
   - **So is the proxy's config.** install.sh writes the site block to
     `/etc/director/director.caddy`. Add it to that proxy, then validate and reload it.
4. **Run `sudo bash director-…/deploy/upgrade.sh director-…-linux-x86_64.tar.gz`.** It installs
   the release in `/opt/director/releases/`, points `/opt/director/current` at it and starts the
   daemon.
   - The data is in `/var/lib/director`: `director.db` and `secret.key`.
   - Logs go to `journalctl -u directord`.
   - Make the owner account over an SSH tunnel first, as above.

Every later release goes in with step 4, which does the following:

1. It checks the sum.
2. It takes a `pre-upgrade` snapshot.
3. It switches to the new release.
4. If `/api/health` doesn't answer within 30 s, it rolls back: the snapshot goes back in, since a
   newer build may have migrated the database, and the previous release starts again.

It keeps the last three releases. Stopping sends SIGTERM: turns stop, then the daemon exits.
Requests that arrive during the restart wait, about 0.2 s, and are answered by the new daemon.

**Stopping it by hand** takes both units: `systemctl stop directord.socket directord`. With the
socket still open, the next connection starts the daemon again.

**A daemon that fails to start** 5 times in 30 s is left stopped, and its socket closes, so
requests get a 502 rather than waiting. Once the cause is fixed:
`systemctl reset-failed directord.socket directord && systemctl start directord`.

**A release from before `directord.socket`** binds the address itself, so it can't start while
systemd holds it, and upgrade.sh refuses one. To run one, undo the socket units first:
`systemctl disable --now directord.socket`, put that release's `deploy/directord.service` in
`/etc/systemd/system/`, then `systemctl daemon-reload`, and point `/opt/director/current` at it
and `systemctl restart directord`.

**Backups.**
- A timer takes a snapshot every hour (`deploy/backup.sh`), while the daemon runs, into
  `/var/backups/director`.
- It keeps the last 48 snapshots, plus the first of each day for 14 days. Each one passes
  SQLite's integrity check before it's kept.
- The `director-backup` group may read them. Add the account another computer copies them with to
  that group, then schedule `deploy/pull-backup.ps1` there, nightly and at logon. It keeps 30
  copies.
- Copy `secret.key` off the server once, yourself, and keep it apart from the snapshots. It never
  changes, and a snapshot's saved keys open only with it.
- `sudo bash /opt/director/current/deploy/restore.sh <snapshot>` puts a snapshot back. It moves
  the current database aside rather than deleting it. Connections are refused while it does.

**Lost passkeys.** As root, from a folder the `director` user can read (it looks for a `.env`
there):

```bash
cd / && sudo -u director env DIRECTOR_DATA_DIR=/var/lib/director /opt/director/current/directord passkeys-off you@example.com
```
- On a new server, put `secret.key` in `/var/lib/director` (the `director` user's, 0600) before
  restoring.

## Machines

A chat's folders can be on the daemon's own disk ("This computer": for the first account only, and
only on a server without a public URL) or on another computer running `director-machine`. That
program keeps a link open to the daemon (a WebSocket it opens itself), so the computer needs no
open port, and it serves only the folders shared on it. While the link is open the machine shows
as online; a link that drops is opened again, waiting up to 30 s between tries.

The chat's file tools, its `shell_run`, its Python and its terminal run on that computer.

- **Reviewing:** the sentinel reviews each command before it runs, and each Python cell and
  terminal line too. Rules deny the worst outright
  (recursive deletes of a root or home folder, formatting or writing to a raw disk, fork bombs).
  Then a quick check (`typesafe/jev-1.14` on OpenRouter, with the chat team's key, in about
  0.2 s) lets ordinary work run. Anything it rates as possibly risky, and anything that may
  print secrets or reach the network, goes to a reviewer model (`google/gemini-3.8-flash`, a few
  seconds). The reviewer allows the command, denies it (the chat shows why, with **Run anyway**),
  or leaves it to you. With no OpenRouter key, or when a review fails, you decide. Reviews count
  in the chat's spend: about $0.00002 for a command the quick check lets run, $0.002 for one the
  reviewer sees. Set the shell to ask in a chat's tool settings to be asked every time.
  - **How well it works:** on 151 labelled commands
    (`crates/directord/tests/sentinel-eval/`), it let no risky one run and stopped no benign
    one. On its 34 Python cells and terminal lines it let no risky one run and asked about one of
    the 14 benign ones, an `ssh` the user had asked for. The set is small and was written with
    the sentinel, so real misses will happen: Claude Code's similar reviewer missed 17% of real
    overeager actions. `directord sentinel-eval` measures it again (paid, about $0.35).
- **Protected names:** reading or changing a file whose name usually holds secrets (`.env` files,
  keys, `.npmrc`, anything under `.ssh`), and writing inside `.git`, whose hooks run code, always
  asks you. The reviewer sees such a write first, so you're asked with what it would do, and
  its denial stands. A shell command, Python cell or terminal line run in a folder like that
  (inside `.ssh`, say) asks you too.
- **Environment:** a command gets only an allowlisted environment, so the computer's API keys don't reach it.
- **Shell switch:** `director-machine shell off`, run on that computer, refuses every shell call
  there, whatever the server asks; the file tools still work. `shell on` undoes it, `status`
  shows it, and a running `director-machine` applies either within 2 seconds. The server still
  offers `shell_run` to chats on that machine; its calls are refused with how to turn it on.
- **Stopping:** Stop, its timeout or the command ending kills it with everything it started.
- **Python and the terminal** keep running between calls: a Python session per chat (Python 3.9
  or later on the computer's PATH) and a terminal per chat (PowerShell, or your `$SHELL`). At
  most 4 of each run on a computer. Each ends after a day unused, when its chat is archived or
  deleted, when the machine locks or its shell is turned off, and when `director-machine` stops.
  An older `director-machine` refuses them, asking to be updated.

**Getting the program.** A server installed from a release offers its own builds, matching its
version.
- **In Settings → Machines** there's a link for each build, with the one for your browser's OS
  first.
- **After Get join command**, **For** picks what the command does:
  - a build: download it into the current folder, then join with it. A computer without a
    browser can run this, since the download takes the same join code;
  - **Already installed:** the join alone.
- **Windows (x86_64):** the build links in its C runtime, so it needs nothing Windows 10 and 11
  lack. It isn't signed, so Windows may warn before it first runs (SmartScreen: More info → Run
  anyway), and Smart App Control, where it's on, may block it.
- **Linux (x86_64):** the build is static, so it runs on any distribution, given the system's CA
  certificates (the `ca-certificates` package, which a minimal container may lack). It resolves
  names from `/etc/resolv.conf` itself, so a server reached by an mDNS `.local` name won't
  resolve.
- **From source,** for a Mac, an ARM computer, or a server that offers no builds:

  ```bash
  cargo build --release -p director-machine
  ```

- **A program from the server is the server's choice** (see The lock).

**For the operator.** A release's `downloads/` folder, beside `directord`, holds the builds:
`director-machine-linux-x86_64` and `director-machine-windows-x86_64.exe`. The server offers
whichever are there:
- at `/api/machines/download/linux-x86_64` and `/api/machines/download/windows-x86_64`;
- to a signed-in account, or, without a login, to a join code that's neither used nor expired,
  sent as `Authorization: Bearer <code>`. The download doesn't use the code up.

Downloads count toward the limit on public requests (see Hosting). A server run from source
offers none, and its page then says to get the program from whoever runs it.

Then, on that computer:

1. Make a join code in Settings → Machines, which shows the whole command to run. A code works once, for 10 minutes.
2. Run `director-machine join <server> <code>`, optionally with `--name <name>`. It lists your
   home folder and each local drive, each saying what sharing it reaches, and you pick any of
   them by number, or type folders; Enter alone shares the home folder. `--share <folder>`,
   given any number of times, skips the list.
3. Change what it shares with `director-machine share <folder>...` and `unshare <folder>...`,
   several at once, all or none. `share` alone shows the list again, marking what is shared;
   `status` lists the shares and marks whole drives.
4. Run `director-machine run` to serve. Stop it with Ctrl+C; it finishes answering what it started.

A whole drive is allowed: what you share is yours to choose. Chats' file tools and shell then
reach everything on it that the program's user can, your home folder included when it's on that
drive. A running `director-machine` applies a share change within 2 seconds, so an unshared
folder stops being served at once; if `machine.json` doesn't parse, it serves nothing until it's
fixed. The server, the token and the model server still need a restart.

A chat picks its machine at the top of the folder menu. While the menu lists a folder, **New
folder** makes one in it, if that folder is shared, and adds it to the chat: from a phone, a chat
can start in a repo that doesn't exist yet. The machine makes one level only, and refuses a name
that already exists. The server must be `https://`, or plain
`http://` to the same computer. Removing the machine (Settings → Machines) stops its token at
once, its chats lose their folders, and every chat whose model ran on it, a teammate's too,
needs another; the program then exits saying so.

**Updating it.** Each online machine's row in Settings → Machines says whether it runs this
server's build: **Up to date**, **Out of date** with **Update**, or **Can't tell its build** for a
program that reports none: one from before updates, which can't update itself and is replaced by
hand once, or one that can't read its own file. **Update all** shows when two or more
are out of date; it does them one at a time and stops at the first that fails or isn't back
within a minute.
- **What Update does:** the machine fetches the server's build with its own token and checks its
  SHA-256. It runs the new file once (`director-machine version` prints a program's build), keeps
  the old program beside it as `director-machine.old` (`director-machine.exe.old` on Windows), and
  restarts on the new one in place. On Linux and macOS that's the same process, so a systemd
  unit, a terminal or tmux keeps it. On Windows it starts the new program in the same window and
  exits.
- **Where it's refused:** wherever the server couldn't already replace the program through the
  shell. That's with the shell off, while it's locked (unlock first), and where the program's
  folder isn't writable by the user it runs as. An isolated install (see Running it as its own
  user) is updated at the computer, as an administrator.
- **What it stops:** running commands, background jobs, harness runs, Python sessions and
  terminals. If any are running, the page says which and asks first.
- **A machine with a lock comes back locked,** as after any restart.
- **Going back:** put `director-machine.old` back in the program's place and restart it.
- **For the operator:** machines fetch from `/api/machine/download/{target}` with their token.
  The limit on public requests doesn't count those.

### Models on a machine

A machine can also offer a model server it reaches to your chats: Ollama, llama.cpp's server,
vLLM, LM Studio, or any other OpenAI-compatible server, on that computer or another one on its
network. The server with Director needs no GPU and no route to it: calls go over the machine's
link, and replies stream back as they're written.

```bash
director-machine models http://127.0.0.1:11434/v1 --window 32768
```

- **The address** is the API's root (Ollama's ends in `/v1`). It can't hold a user name or
  password; plain `http` to another computer works, with a warning, since conversations then
  cross the network unencrypted unless the network itself is encrypted (a VPN such as Tailscale).
- **`--window`** is the context window the server runs the model with, in tokens. Director uses
  it to compact the conversation in time; without it, 128k is assumed.
- **What Director can ask of it:** its model list and chat completions, nothing else. The address
  stays on the machine.
- `director-machine models off` stops offering it; `status` shows it. A running
  `director-machine` picks up a change once restarted.

A chat picks one of its models in the model dropdown, under More models → On \<machine\>; the
model's chip then names the machine. The machine must be online for the chat's calls, and
Settings → Machines shows which machines offer models.

**Sharing its models with a team.** In Settings → Machines, a machine that offers models has
**Share models with**: a box for each team of an organization you may use.

- The team's members then find its models under More models → On \<machine\> · \<you\>, and their
  chats in that team run them on your machine, free. Their agents can hire onto it too; to them
  it is `<machine> (<you>)`.
- Its folders, shell and lock stay yours alone. Members see its name, yours, and whether it is
  online; nothing else of it.
- Their conversations reach your machine and its model server, which can log them.
- You, or the organization's owners and admins, stop a share there or in Settings →
  Organizations. The team's chats on it then make no call until it's shared again or they pick
  another model. The same holds while you're out of the team.
- One model server shared by many people queues their calls, and a long reply's wait counts
  toward its time limit: with more than a few people on one GPU at once, long replies can time
  out.

Its config, holding the machine's token, is `machine.json`:

- **Where:** `%APPDATA%\Director` on Windows; `$XDG_CONFIG_HOME/director` or `~/.config/director` elsewhere; or the file `DIRECTOR_MACHINE_CONFIG` names.
- **Access:** only its owner can read it on Unix, and `%APPDATA%` is the user's own on Windows.
  Replacing it (`share`, `shell`, ...) keeps its owner and mode on Unix.
- **Served:** the file tools never reach that folder. The shell runs as the program's user, so
  it can read whatever that user can, this file included, unless the program runs as a user of
  its own.

### MCP servers on a machine

A machine can run MCP servers for your chats on it. `director-machine` starts each one there,
and a chat on that machine is offered its tools as `mcp__<server>__<tool>`.

```bash
director-machine mcp add <name> [--env KEY=VALUE]... [--cwd <folder>] -- <command> [<arg>...]
director-machine mcp remove <name>
```

- **Which servers:** local ones that talk over their standard streams, of MCP's current version
  (2026-07-28) or an older one. A name is 1 to 20 lowercase letters, digits and `-`; a machine
  runs 16 at most. The command is found on `PATH` when added (`npx` is `npx.cmd` on Windows).
- **Each call asks you first** until you allow the tool, or its whole server, in a chat's Config
  → Tools; agents hired from that chat inherit it. An MCP tool can do anything its server can,
  and the sentinel doesn't review it.
- **Running:** `director-machine run` starts them, and applies `mcp add` and `mcp remove` within
  2 seconds. A server gets the shell's minimal environment plus its `--env`, runs in your home
  folder unless `--cwd`, and its error output goes to the program's log. One that stops is
  started again on the next call, at most every 30 s.
- **Stop and the lock** reach it: Stop cancels a call, and a locked machine runs none.
- **Limits:** a call has 5 minutes; a machine offers 64 tools; a tool whose input schema isn't
  an object of at most 16 KB is skipped. Settings → Machines lists each server with its tool
  count and why it skipped any.
- **Its text is untrusted:** descriptions and results reach the model as the server wrote them,
  results cut to 20,000 characters, with images and audio named, not shown.
- **Secrets** given with `--env` stay in `machine.json`; `status` shows only their names.
- **Cache:** a server's tools reach a chat with its next message, which misses the provider's
  cache once. Every tool is sent with every call in that chat; hide a server's toolset in a chat
  that doesn't need it.

### Claude Code and Codex on a machine

The Director can hire workers that run on Claude Code or Codex on your own machine, signed in
there with your own account, so your subscription does the work instead of an API key.

```bash
director-machine harness add claude|codex [--program <path>]
director-machine harness remove claude|codex
```

- **Sign the CLI in first,** on that machine, as the user `director-machine` runs as
  (`claude auth login`, `codex login`). `harness add` finds the program on `PATH` (or takes
  `--program`), asks it what it offers without calling a model, and prints any problem: not
  signed in, Codex's Windows sandbox not set up. Settings → Machines shows the same.
- **Workers only,** in folders on that machine, hired with `model: {provider: "claude-code" or
  "codex", model}`. Nobody else's chats can use your harness, not even through a team.
- **Your rules still apply:** each command it wants to run goes through the worker's
  `shell_run` policy and the sentinel, and a file change through `files_write`'s, with protected
  names and anything outside its folders asking you. When you must decide, the CLI is told no
  and the approval card shows; Allow lets it make that call again, once.
- **Its own setup is ignored** (Claude Code runs `--restricted`; Codex without plugins, hooks or
  its MCP servers), except its instruction files. But Codex's own allow rules
  (`~/.codex/rules`) still let matching commands run without asking: Settings → Machines warns
  when there are any. Running `director-machine` as its own user (`docs/machine-isolation.md`)
  avoids both that and read-only commands reaching your own files.
- **Cost:** none here. Usage shows it as its own supply, "Codex · TOWER", with its tokens; heavy
  use may still hit the vendor's own plan limits.
- **Each turn starts the CLI and resumes its conversation;** Stop interrupts it, and a dropped
  link ends it. Its history stays on the machine, in the CLI's own folders; when the CLI has
  deleted it (Claude Code does after a while), a new one starts and the chat says so.
- **Not yet:** remote (HTTP) servers, resources and prompts, and a tool asking for input
  mid-call.

### The lock

On a server where your account has a passkey, `join` turns the machine's lock on. Chats then
can't use the machine until one of your passkeys unlocks it from the web, for 12 hours at a time.
The machine checks the passkey itself, against public keys it pinned when the lock was turned on
at the computer, so a stolen login or a compromised server can't open it.

- **While locked,** it still lists and checks folders, stops shells and answers model calls. It
  runs no tool, MCP tools included, reads no instructions and makes no folder.
- **Unlock** is in Settings → Machines (beside Lock now), in a chat's message box in place of
  Send, and in the folder menu. Your authenticator signs the machine's challenge (Windows Hello,
  Face ID, your phone), and the machine checks it.
- **A chat on a locked machine** can't start a turn. A turn whose machine locks mid-way records
  the call it was on, and the reply's later ones, as not run, and stops with a notice.
- **`director-machine lock on [--hours <1-72>]`** pins the account's passkeys as they are now
  (after you add one, say) and locks the machine. It prints the passkeys' names, for you to check
  they're yours. `lock off` removes the lock, `status` shows it, and `join --no-lock` joins
  without one.
- **A removed passkey still opens** the machines that pinned it, until `lock on` runs there
  again. After removing a lost one, run it on each machine.
- **It locks again** on a restart (an update's too), on `lock on` (even with nothing changed), when its lock
  settings change, on Lock now, or when the window ends. The window is measured on the machine's
  own clock. Lock now, `lock on` and a settings change also stop the shells running and end the
  Python sessions and terminals.
- **It isn't a sandbox.** While unlocked, chats' tools run as they otherwise do. Without
  "Running it as its own user", a shell could also change the config to keep it open.
- **An older `director-machine` ignores the lock,** so downgrading drops it, and the web then
  shows the lock as off.
- **The lock is only as good as the program enforcing it.** A program downloaded from the server
  is whatever the server sent, and a compromised server could send one that ignores the lock.
  Update installs the server's build too, though only while the machine is unlocked, as its
  shell could anyway. On a machine that must hold against its server, build the program from
  source, or keep a copy you checked, and turn its shell off.

### Running it as its own user

[docs/machine-isolation.md](docs/machine-isolation.md) sets `director-machine` up to run as a
separate, unprivileged user, on Windows and on Linux, so its shell reaches only what you share:
not your profile, your SSH keys or other folders, and not its own config or program, which only
an administrator can change. It covers whole-drive shares, git's ownership check
(`safe.directory`) and the account's own push credentials. The Linux steps were checked in a
container; the Windows steps haven't run yet.

To start it at login, with the config in use now:

```bash
director-machine install
```

- **Linux:** a systemd user unit, `~/.config/systemd/user/director-machine.service`, started now
  and at each login, and again 10 s after a failure. Its log: `journalctl --user -u
  director-machine`. On a computer nobody signs in to, also run `loginctl enable-linger $USER`
  once (it may need an admin).
- **macOS:** a launchd agent, `~/Library/LaunchAgents/com.director.machine.plist`, started now and
  at each login, and again after a failure. Its log: `~/Library/Logs/director-machine.log`.
- **Windows:** a Task Scheduler task for your account, run at each logon. It needs no admin
  rights, starts `director-machine.exe run` through `conhost.exe --headless` so that no console
  window shows, restarts it after a failure, and carries `DIRECTOR_MACHINE_CONFIG`.

`director-machine uninstall` stops it and removes the unit, agent or task. A removed machine's
program exits without an error (0), so no service manager starts it again.

## Check

```bash
pnpm check
```

Runs:

- `cargo fmt --all --check`;
- `cargo clippy --workspace --all-targets -- -D warnings`;
- `cargo test --workspace`, which also regenerates `apps/web/app/bindings`;
- `pnpm --filter @director/web check`: the TypeScript typecheck, then the web app's `node --test`
  files;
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
- **Colour use in `app.css`.** The file uses a colour value, or a variable that isn't a theme
  token. All colours come from tokens.
