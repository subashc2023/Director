# Organizations, teams, and your machines

Status: **approved 2026-11-13** with the pick for every open question below. Progress is kept
under "Steps".

## Goal

In your words (2026-11-13):

1. "Make this a full multi-tenant website type thing. So new users sign in, and they can create
   an organization, and/or get invited to an organization. If they are in an organization, they
   can create a team(?) and each team has keys scoped to it."
2. "A user with 4 or 5 computers will install some sort of daemon on each machine, and it will
   allow the server (which can be on a VPS, or managed by me for a price) to choose directories
   in each of the clients and agents created in chats in a folder to be able to send shell
   commands and whatnot to that folder."
3. "The sentinel though, should be on the server itself, along with the chat history and stuff
   [...] The clients are browsers, or PWAs or tailscale phone website or phone app or whatever,
   but they all connect to this server, and they can create a chat on any folder on any of their
   machines, and start working."

So three roles, where today one process does everything:

| | Runs | Holds |
|---|---|---|
| **Server** (`directord`, today's daemon) | On a VPS, a managed host, or your own computer | Accounts, orgs, teams, team keys, chats, model calls, the sentinel |
| **Machine daemon** (new, `director-machine`) | On each computer whose folders you work in | Nothing but its join token and which folders it shares; it runs file and shell tools when the server asks |
| **Clients** | Browsers, the PWA, phones (over Tailscale or the public URL), the desktop app | Nothing; the web UI as today |

Model API keys never reach a machine: the server makes every model call. Tool calls go the
other way: the server sends them to the chat's machine, which runs them and sends back the
result.

**Not in this plan:** billing for a managed offering, email delivery, SSO/OAuth sign-in, chats
shared within a team, and an OS sandbox for the shell. Each is noted under "Later".

## Assumptions

- A machine belongs to one account, and only that account's chats can use it. Org admins can't
  use their members' machines.
- A chat belongs to its account and is private to it, as today. It runs in one team (whose keys
  pay for it) and on at most one machine.
- One server process with SQLite, as today. That holds a few thousand accounts and machines on
  one VPS; Postgres and several servers are a later plan if ever needed.
- The server keeps refusing to serve plain HTTP beyond loopback. On the internet it sits behind a
  TLS proxy (Caddy, as the old VPS deployment did) or `tailscale serve`, and is told its public
  URL.
- Projects (the left-sidebar page and the Director's project tools) belong to a team, like keys.
  Today they belong to nobody, which is fine with one account and wrong with two.

## Open questions (my pick first)

1. **Accounts outside any org.** *Pick:* every account gets a personal org at sign-up, with one
   team, so "keys belong to a team" holds everywhere and a person working alone never sees the
   word "org". Creating an org makes a second one; an invite adds you to someone else's.
   GitHub's personal accounts work this way. *Else:* an account outside every org can only chat
   with free models (Ollama) until it creates or joins one.
2. **Who owns keys.** *Pick:* a team, as you said; org admins add and remove them, and members
   of the team use them without ever seeing them. A key for the whole org goes on a team
   everyone is in (each org starts with one, "Everyone"). The earlier tenancy proposal
   (`providers-and-tool-policy.md`) had org keys granted to teams instead; that is the same
   thing with one more table, and nothing needs it yet.
3. **How a machine reaches the server.** *Pick:* HTTPS long-polling: the machine asks the server
   for work and the request waits up to 25 seconds for some; results go back in a POST. No new
   dependency (`reqwest` and `axum` are already built), it passes any proxy or firewall that
   allows HTTPS, and GitHub's self-hosted runners use the same model (50-second polls). The web
   app's `/live` already works this way. *Else:* a WebSocket the machine keeps open, which
   needs axum's `ws` feature and `tokio-tungstenite` on the machine (versions and evidence would
   come back for approval). It would matter for streaming a shell's output live, which long
   polling can also do by posting chunks.
4. **What a machine shares.** *Pick:* the machine daemon serves only folders under the roots its
   owner shares on that machine (`director-machine share C:\dev`); at join it shares the home
   folder. A chat's folders are checked against them on the machine, so a compromised or
   mistaken server can't reach the rest of the disk. *Else:* the server may pick any folder the
   machine's OS user can read, as `GET /api/folders` does today on the server's own disk.
5. **Machines per chat.** *Pick:* one: a chat's folders are all on one machine, and the shell
   runs there. *Else:* folders from several machines in one chat, with every tool call naming
   its machine; more power, more ways for a model to get it wrong.
6. **Order.** *Pick:* machines first, then orgs and teams, then the hosting settings. Machines
   are the newer, riskier piece, they let the shell (the folders plan's next step) be built
   once in the right place, and they are useful to you alone across your own computers. *Else:*
   orgs and teams first.
7. **Invites.** *Pick:* an invite is a link you copy and send yourself. Email delivery needs a
   provider (SMTP or an API such as Postmark), which is its own decision with its own costs.
8. **"This computer".** *Pick:* a server on loopback with no public URL (your setup today) keeps
   running tools on its own disk for its first account, as a built-in machine named "This
   computer", so nothing changes for you until you install the daemon elsewhere. A server with a
   public URL never offers its own disk to anyone.
9. **Names.** *Pick:* "Machines" in the UI and API, and the program `director-machine`. You
   called the browsers and phones "clients", so "client" stays theirs.

## What others do

From a search on 2026-11-13; *(third-party)* marks claims from articles, not the vendor's docs.

| | Where tools run | How it connects | Joining |
|---|---|---|---|
| **Claude Code Remote Control** | On your machine; phone and browser are windows onto it | The local process registers with Anthropic's API over outbound HTTPS and waits; the cloud relays messages *(third-party)* | Run `claude remote-control`, get a URL and QR code |
| **GitHub self-hosted runners** | On your machine | Outbound HTTPS long poll, 50 s, then a new poll; no inbound ports | `config.sh --url … --token …` with a registration token |
| **Coder workspaces** | In the workspace | The workspace needs no inbound ports; its only outbound connection is to the control plane, over a Tailnet (DERP relay or direct) | An agent token per workspace |
| **Hermes Agent** | Local, Docker, SSH, Singularity, Modal or Daytona "terminal backends" | SSH keeps a ControlMaster connection to the remote host, so the server needs inbound SSH access to it | SSH host, user and port in config |
| **Pi 1.0** | Where Pi runs; no remote backend (isolation is left to Docker or a VM) | n/a | n/a |

The pick follows Remote Control, runners and Coder: the machine dials out, so it needs no open
port, no SSH server and no VPN, and the server never needs credentials for the machine. Hermes's
SSH backend is the alternative we don't take: the server would hold SSH keys to every machine.

## Decisions

### The machine daemon

A new workspace crate, `crates/director-machine`: a library and a small binary.

- **The library** holds what touches a machine's disk, moved out of `directord` unchanged:
  `fs_scope`, `file_tools`, the folder checks and listing from `folders.rs`, and (later) the
  shell. One function serves a request: `serve(op, &Shared) -> Reply`. The server calls it in
  process for "This computer"; the binary calls it for requests from the server. Same code, same
  tests.
- **The binary** joins a server once, then polls for work:
  - `director-machine join https://director.example.com <code>`: the code comes from the web
    app's Machines page, is single-use and expires after 10 minutes (the runner's registration
    token). The server answers with the machine's id and a 256-bit token, stored in
    `%APPDATA%\Director\machine.json` (Windows) or `~/.config/director/machine.json`, readable
    only by the user.
  - `director-machine share <folder>` / `unshare` / `status`.
  - `director-machine run`: the poll loop. At first you start it yourself or from a startup
    item; installing it as a service (Task Scheduler, launchd, systemd user unit) is step 4's
    last part. The desktop app could later run the loop itself, so installing the app is
    installing the daemon.
- **It holds no secrets of the server's**, and its own environment never reaches tools (the
  shell's scrubbed environment, as planned).

### The protocol

JSON over HTTPS. The machine authenticates every request with `Authorization: Bearer <token>`;
the server keeps only the token's SHA-256, as it does for logins.

```rust
// director-machine::protocol, shared by both sides. Each side parses what the other sends.
pub struct Request { pub id: u64, pub op: Op }

#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// The folder menu: a folder's subfolders (`FolderListing`); none: the home folder.
    ListFolder { path: Option<String> },
    /// Before a chat's folders are saved: each resolved, or why not (today's `folders::check`,
    /// plus "is under a shared root").
    CheckFolders { folders: Vec<String> },
    /// A file tool (later the shell) as the model wrote it, in the chat's folders. Unless
    /// `approved`, it answers `NeedsApproval` instead of running when `ask` (the server's policy
    /// for the tool) or when its path is protected. The path is checked first, so a call that
    /// can't run is refused without asking anyone (today's order).
    Run { folders: Vec<String>, tool: String, arguments: String, ask: bool, approved: bool },
}

pub struct Reply { pub id: u64, pub result: Answer }
pub enum Answer {
    Folders(Result<FolderListing, String>),
    Checked(Result<Vec<String>, String>),
    Ran(Outcome),
    NeedsApproval,
    /// Not run: a path that isn't allowed, a call the machine can't parse (an unknown tool from
    /// a newer server), and later, outside the shared roots.
    Refused(String),
}
```

*Built in step 2:* `Op`, `Answer` and `serve(op, data_dir) -> Answer`. The machine parses the
call again with the same code the server uses (`FileTool::parse`), rather than trusting a parsed
form. `ask` was added once it was clear the server can't decide alone: only the machine knows
whether a path is protected. `Request`, `Reply` and their JSON come with the relay in step 3, and
the shared roots (a `Shared` argument to `serve`) with the binary in step 4.

Routes, all next to their permission check:

```
POST   /api/machines/join-codes          login     -> { code, expires_at }
POST   /api/machines/join                code      -> { machine_id, token }
GET    /api/machines                     login     -> Machine[] (id, name, os, online,
                                                      last_seen_at, shared_roots)
PATCH  /api/machines/:id                 login     rename
DELETE /api/machines/:id                 login     revoke: its token stops working at once
GET    /api/machines/:id/folders?path=   login     the folder menu, relayed (ListFolder)
GET    /api/machine/requests             token     long poll: queued requests, waiting up to 25 s
POST   /api/machine/replies              token     a request's answer
```

A machine's token works only on the two `/api/machine/` routes, and a login cookie never does;
both are exempt from the browser Origin check (a daemon sends none) and from nothing else.

### The relay: delivered or not decides "not run" or "outcome unknown"

The server's side is a `Relay`: per machine, a bounded queue of requests and the waiters for
their answers.

```rust
impl Relay {
    /// Queues `op` for `machine` and waits for its answer, up to `timeout`.
    pub async fn call(&self, machine: MachineId, op: Op, timeout: Duration)
        -> Result<Answer, RelayError>;
}
pub enum RelayError {
    /// Not polled for 40 s: the request was never handed over. Not run.
    Offline,
    /// 64 requests already waiting. Not run.
    Busy,
    /// Handed to the machine, then no answer in time or the machine was revoked: it may have
    /// run. For a writing tool, "outcome unknown".
    NoAnswer,
}
```

This extends the crash rule from step 5 of the folders plan across the network (ENGINEERING.md:
"a timeout or network error means the outcome is unknown"). Nothing is retried: a write that may
have happened is reported, not repeated. An answer that arrives after its waiter gave up is
logged and dropped.

Timeouts: 10 s for `ListFolder` and `CheckFolders`, 60 s for file tools, and the shell's own
timeout plus 10 s once it exists. A machine counts as online while it has polled in the last
40 s.

### Chats and the folder menu

- `chat_sessions.machine_id` (nullable). `Session.machine: { id, name, online } | null`.
  `POST /api/sessions` and `PATCH` gain `machine_id`; changing it empties the folders.
- Folders are checked on the machine (`CheckFolders`) before they are saved; offline means the
  change is refused with that reason.
- The folder menu gains a first row, the machine: "On: Laptop ▾", listing your machines with an
  offline dot. Browsing and Recent work as now, per machine. `GET /api/folders` becomes
  `GET /api/machines/:id/folders`.
- A tool call on an offline machine gets the error "Laptop is offline; start director-machine
  there, or pick another machine", so the model can tell you.

### Organizations, teams, members

Tables (one migration, with the backfill below):

```sql
CREATE TABLE orgs (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL,
    -- The account whose personal org this is (open question 1); NULL for an org made on purpose.
    personal_of INTEGER UNIQUE REFERENCES users(id) ON DELETE CASCADE,
    created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
CREATE TABLE org_members (
    org_id  INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role    TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'member')),
    PRIMARY KEY (org_id, user_id)
) STRICT;
CREATE TABLE teams (
    id     INTEGER PRIMARY KEY,
    org_id INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    name   TEXT NOT NULL,
    UNIQUE (org_id, name)
) STRICT;
CREATE TABLE team_members (
    team_id INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (team_id, user_id)
) STRICT;
CREATE TABLE invites (
    id          INTEGER PRIMARY KEY,
    org_id      INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    role        TEXT NOT NULL CHECK (role IN ('admin', 'member')),
    team_ids    TEXT NOT NULL CHECK (json_valid(team_ids)),  -- teams joined on accepting
    token_hash  BLOB NOT NULL UNIQUE,
    created_by  INTEGER NOT NULL REFERENCES users(id),
    expires_at  TEXT NOT NULL,
    accepted_by INTEGER REFERENCES users(id),
    accepted_at TEXT
) STRICT;
-- Keys, projects and chats get a team; machines get an owner.
-- provider_keys: (team_id, name) becomes the key.
-- chat_sessions.team_id, projects.team_id; machines(id, user_id, name, os, token_hash, ...).
```

- **Roles.** Owner: deletes the org, makes and removes owners; an org always keeps one. Admin:
  members, invites, teams, team keys. Member: uses the teams they are in.
- **Every query that reads an owned row filters by the caller's membership**, through one
  module per table, as `sessions.rs` does with `user_id` today. Someone else's row is a 404,
  never a 403, as today.
- **Choosing a team.** A chat runs in one of your teams (new chats: the last one you used). The
  model menu lists what that team's keys reach. A chat's spend counts toward its team.
- **Invites.** An admin makes a link (`/invite/<token>`, 7 days, single use) with a role and
  teams. Opening it signed in joins; signed out, it offers sign-in or sign-up, and a valid
  invite allows sign-up even where sign-up is closed.
- **The deployment's own keys** (environment and `.env`) are used only by the first account's
  personal team. On a managed host they are the operator's and no customer team ever uses them.

**Backfill**, for your database:

- each account gets a personal org, owner role, and a team ("Personal");
- every chat goes to its account's team;
- saved keys and projects go to the first account's team (they belonged to the only account);
- the built-in "This computer" machine row goes to the first account, and chats with folders
  point at it.

### Hosting on the internet

- `DIRECTOR_PUBLIC_URL=https://director.example.com` tells the server its public origin: the
  Origin and Host checks (today loopback only, against DNS rebinding) accept it, cookies gain
  `Secure`, and "This computer" is off. It still binds loopback; a proxy terminates TLS.
- `DIRECTOR_SIGNUP=closed` (today's rule: closed after the first account, invites still work) or
  `open` (anyone can make an account; for a managed host).
- **For phones:** a web app manifest and icons, so "Add to Home Screen" gives an app window. No
  service worker until something needs to work offline.
- **Docs:** running behind Caddy, and privately with `tailscale serve`, which needs no public
  exposure at all.

### The shell and the sentinel, after this

- The shell (folders plan step 6) is built in the machine library and runs on the chat's
  machine. Stop sends a `Cancel { id }` op that kills the process tree there.
- The sentinel (step 7) runs on the server, between a call's policy check and its relay, as you
  said. It reviews with the chat team's OpenRouter key; without one, a call it would review asks
  the user, as planned.

## Tests

- **Relay** (tokio's paused clock, so no real waiting): an undelivered request is `Offline` and
  "not run"; a delivered one without an answer is `NoAnswer` and "outcome unknown" for a write;
  a late answer is dropped; the queue cap; revoking a machine mid-poll ends its poll and fails
  its waiters; answers for another machine's requests are refused.
- **Machine library:** the existing `fs_scope` and `file_tools` tests move with the code;
  shared roots refuse folders outside them, `..`, and links out; each `Op` round-trips through
  serde; an unknown op from a newer server is `Refused`, not a crash.
- **Auth:** a machine token works only on the machine routes; a revoked or wrong token is 401;
  a login cookie is 401 there; a join code works once and not after 10 minutes; your machines
  are a 404 to other accounts.
- **Tenancy:** a table test with two orgs, where account B gets 404 on every route that names one
  of A's sessions, teams, keys, projects, invites or machines; roles (a member can't add keys or
  invite; the last owner can't leave); an invite is single-use and expires; the backfill on a
  copy of a version-18 database with several accounts, chats, keys and projects.
- **End to end, free** (QA server on port 7787, a scripted fake model, no keys):
  - join a `director-machine` process with a code from the Machines page;
  - pick a folder on it from the folder menu; the model lists, searches, writes and edits there;
  - kill the machine daemon during a write: "outcome unknown"; stop it: the menu shows it
    offline and a tool call says so;
  - two accounts: make an org, invite the second account by link, add a team and a (fake) key,
    and check the second account sees the team but never the key.

## Steps

Each leaves `pnpm check` green; the structural ones change no behavior.

1. **Structural:** `crates/director-machine` as a library; move `fs_scope`, `file_tools` and the
   folder checks into it; `directord` depends on it. Tests move unchanged. *Done:* `Outcome`
   moved too, since the file tools return it; the `/api/folders` route stays in `directord`.
2. **Structural:** the protocol types and `serve`; `directord`'s file tools and folder routes
   call `serve` in process. *Done.* One change in a crash's window: a writing call is marked
   running before the machine checks its path, so a crash during that check reports "outcome
   unknown" where it said "not run". A machine elsewhere needs that order, and it errs safe.
3. **Machines on the server:** the migration (`machines`, join codes, `chat_sessions.machine_id`,
   "This computer"), the relay, the routes, machine tokens, revoking. *Done*, with these
   decisions:
   - "This computer" is no row: a session's `machine_id` NULL. Only its first account can use
     it once there can be two (step 7); today sign-up closes after the first account.
   - `GET /api/folders` stays as this computer's folder menu, beside
     `GET /api/machines/:id/folders`. `Session` carries `machine_id`, not a machine object; the
     web app reads names and online from `GET /api/machines`.
   - A session's folders and machine are stored together (`sessions::Folders`): folders are
     checked on the machine they're stored with, and moving a chat to another machine without
     folders leaves it none.
   - Machine ids are never reused (`AUTOINCREMENT`): a poll that passed its token check just
     before its machine was removed can still be waiting under that id.
   - Removing a machine takes its chats off it (no folders) in the same transaction, then ends
     its poll and fails its waiting calls.
   - Ctrl+C closes the relay, so the server isn't kept waiting on 25 s polls.
   - Known limit: Stop doesn't interrupt a call waiting on a machine (up to 60 s); `Cancel`
     comes with the shell (step 6).
   - Not yet: a machine's shared roots in `GET /api/machines` (step 4 or 5).
4. **The `director-machine` binary:** join, share, the poll loop, then service installation per
   OS. End-to-end check above. *Done*, except service installation:
   - Shared roots (`folders::Roots`) are enforced in `serve`: listing, folder checks, and every
     `Run`, whose folders come from the server.
   - The program refuses plain http except to the same computer, so a token never crosses a
     network unencrypted.
   - A request it can't parse (an op from a newer server) is answered `Refused`. A request whose
     serving panicked gets no answer, so the server reports "outcome unknown".
   - Polls back off exponentially with jitter, up to 30 s. A reply is retried, since the server
     takes only its first.
   - Installation as a service isn't built. The README gives each OS's own way: it can't be
     tested here for macOS and Linux, and registering one on this PC would change your
     system. It's a follow-up.
   - End to end (free, scratchpad `e2e-machines.mjs`): a QA daemon, the fake Ollama and a real
     `director-machine` join with a code, share one folder, and list, write, search, edit, read
     and (after Allow) write in `.git` there. Stopped, its calls say it's offline and nothing
     runs; removed while running, it exits saying so and the chat loses its folders. Not
     covered end to end: killing it mid-write (a write takes milliseconds), which the relay's
     tests cover.
5. **Web:** the Machines page (join command, rename, revoke, online), the machine row in the
   folder menu, the machine in the chat bar. *Done:*
   - **Machines tab:** a Settings tab lists machines (online, or offline with when last seen),
     with rename and remove. It makes a join code shown as the whole command, and reloads every
     5 s while open.
   - **Folder menu:** a native select chooses the machine, shown only once there is one or the
     chat is on one. Listing, Open folder… and Recent follow it, and a note says when it's
     offline. The menu's arrow keys leave the select's own keys alone.
   - **Folder button:** reads "Studio PC: project" off this computer.
   - **Checked in the browser** with a QA daemon, the fake model and a real machine. Joined
     with the tab's command, then chose the machine and its shared folder for a new chat; the
     tools ran there. Stopped, it showed offline; removed from the tab, the chat lost its
     folders. Part of this used element clicks, because the pane was hidden.
   - **Known gap:** a chat page that's already open keeps showing a removed machine until it
     reloads.
6. **The shell**, on machines (folders plan step 6, with `Cancel`). *Done* (`director_machine::shell`):
   - **Running:** PowerShell 7 (else 5.1) on Windows, `/bin/sh` elsewhere. It gets an
     allowlisted environment, so a test shows none of the process's own variables reach the
     command. At most 4 run per machine.
   - **Stopping:** a Job Object on Windows, a process group elsewhere, killed on timeout, on
     Stop (`Op::Cancel`, which a `Cancel` arriving before its `Run` also covers), and when the
     command ends, so nothing it started outlives it.
   - **Policy and crashes:** the shell asks by default (`tools::default_policy`, so a chosen
     "allow" is stored), and counts as a write, so a crash or a lost answer is "outcome
     unknown".
   - **Checked end to end** (scratchpad `e2e-shell.mjs`, free) on a real `director-machine`.
     The command ran in the folder there without the machine's API key, and Stop killed it and
     its child in about 0.1 s.
   - **Untested here:** the Unix process group and `/bin/sh`.
7. **Tenancy schema and backfill**, every query scoped. No UI change for a single account. *Done*
   (migration 20, `teams.rs`), with these decisions:
   - **Tables:** `orgs`, `org_members`, `teams` and `team_members` as above, and a team on chats,
     projects and saved keys (`provider_keys` is keyed by team and slot). The backfill is as
     planned. `invites` comes in step 8 with its routes: until something reads or writes it,
     its shape would be a guess.
   - **The operator** is a stored mark on the first account's personal org (`orgs.operator`), not
     "the lowest user id". Otherwise removing that account would hand the deployment's keys and
     This computer to the next one. Its teams use the environment's keys, and only its account
     may use This computer. That is checked in three places:
     - the folder listing (`/api/folders` is 403 to anyone else);
     - storing folders (400);
     - each tool run, however the folders were stored.
   - **The caller's team** is found with the login on every request (`teams::personal`), and a
     route takes it as an argument (the `Team` extractor). A chat uses its own team
     (`sessions::team`), and only while its account is in that team.
   - **Keys:** the store holds saved keys by team. The environment applies only to the
     operator's teams; any other team sees `missing` and never learns whether the environment
     has a key. The sealed value's associated data stays the slot name: whoever can write the
     database can also change who is in a team.
   - **Projects** are listed for every team the caller is in, and created in the caller's team.
     The Director's project tools see the chat's team. The Usage page and `get_budget` use the
     team's keys.
   - **Nothing owned:** with no account at migration time, keys, projects and the pre-accounts chat
     stay unclaimed until the first sign-up adopts them, and the key store reads them again.
   - **Integrity:**
     - A chat with an account always has a team. Two triggers enforce it: SQLite can't add a
       NOT NULL reference column, nor a CHECK that existing rows would fail.
     - Team ids are never reused, since the key store keys teams by id in memory.
     - Making a personal org at sign-up completes one left behind by an account row deleted by
       hand (the README's lost-password step), rather than failing on it.
   - **Checked:**
     - A two-account test through the whole HTTP app. The other account gets 404 on every
       route naming the operator's chat or machine, and sees none of the operator's chats,
       projects, machines or keys, not even as "in the environment". It can't spend the
       deployment's keys, and is refused This computer. What it saves and makes leaves the
       operator's alone.
     - Migration 20 on version-19 databases, with and without accounts.
     - On a snapshot of the real database (schema 17, one account, 5 chats, 1 project, no
       saved keys), migrations 18 to 20 made the account the operator, with all 5 chats and the
       project in its team. There were no foreign-key or integrity problems, and the API showed
       it all to that account.
     - The machines and shell end-to-end checks (steps 4 and 6) pass on the new build.
     - 14 mutants, one per rule above.
   - **API:** no request or response type changed; there is a team behind each route, not a new
     field.
8. **Orgs, teams, invites:** routes and a Settings section; the team on chats; team keys; spend
   per team. *Done* (`orgs.rs`, migrations 21 and 22), as designed below, with these notes:
   - **Built in four commits:** the org routes, then their web tab and the invite page, then the
     team on chats with team keys and spend, then their web side.
   - **A chat stays private:** its team pays for it and counts its spend, but no one else in the
     team sees it. Team chats are still under "Later".
   - **Message left as it was:** a missing key's message still names the environment variable,
     which helps only the operator's team. Saying who can add the key needs the team in three
     error types; it is a follow-up.
   - **Not tested:** the race where an account leaves a team between a new chat's check and its
     insert; the insert's transaction checks again, but no test can stage the gap.
   - **Checked:**
     - Route tests through the whole HTTP app: an invite brings a second account in once; roles
       decide every change, and an org keeps an owner; an outsider gets 404 on every org route;
       deleting a team or org moves its chats home and drops its keys; a member chats in a team
       it may use and never sees or changes its keys; a team's spend is what it paid for.
     - Migration 22 on a version-19 database, and the period starts on fixed days.
     - 32 mutants, one per rule, all caught (17 for the org routes, 15 for the team on chats).
     - In the browser, on a QA server with a fake Ollama: made an org, a team and an invite
       link; joined with it as a new account; changed a role and a team from the tab. As a
       member, saw only the personal team's keys, picked the org's team in the model menu,
       chatted there, and moved the chat home. The org's team still showed the call on Usage.

   Designed as follows:
   - **Who may use a team:** an account in it, or an owner or admin of its org. Admins can add
     themselves to any team anyway, so this grants nothing new, and it lets them manage a
     team's keys without being in it. **Managing** (keys, members, teams, invites, the team's
     spend) is for the org's owners and admins. `Team` gains `admin: bool`.
   - **Personal orgs stay fixed:** one team, the owner alone, no invites or new teams, and they
     can't be renamed, left or deleted. Someone working with others makes an org.
   - **A new org** has its maker as owner and a team "Everyone" with them in it.
   - **Routes** (`orgs.rs`, each next to its check). Changes answer 204 and the web app reloads
     the list, except where noted:
     ```
     GET    /api/orgs                               login   Org[]: yours, personal first, with
                                                            members and teams
     POST   /api/orgs                {name}          login   201 Org
     PATCH  /api/orgs/:id            {name}          admin
     DELETE /api/orgs/:id                            owner   chats in its teams move to their
                                                            accounts' personal teams; its keys
                                                            and projects go
     PATCH  /api/orgs/:id/members/:user {role}       admin   owner changes need an owner; the
                                                            last owner stays
     DELETE /api/orgs/:id/members/:user              admin   or yourself (leaving); an owner only
                                                            by an owner, never the last; also
                                                            leaves the org's teams
     POST   /api/orgs/:id/teams      {name}          admin
     PATCH  /api/teams/:id           {name}          admin
     DELETE /api/teams/:id                           admin   chats move as above
     PUT    /api/teams/:id/members/:user             admin   the account must be in the org
     DELETE /api/teams/:id/members/:user             admin   or yourself
     GET    /api/teams/:id/spend                     admin   TeamSpend
     POST   /api/orgs/:id/invites    {role, team_ids} admin  201 CreatedInvite (the token, once)
     GET    /api/orgs/:id/invites                    admin   Invite[]: unused and unexpired
     DELETE /api/orgs/:id/invites/:id                admin
     POST   /api/invites/lookup      {token}         public  InvitePreview
     POST   /api/invites/accept      {token}         login   Org
     POST   /api/auth/signup         {…, invite}     public  with a valid invite, also when
                                                            sign-up is closed
     ```
   - **Invites:** the link is `/invite#<token>`, so the token stays in the fragment, which
     browsers never send, rather than in server and proxy logs as `/invite/<token>` would; the
     web app posts it in a body. A token is 256 bits, stored as its SHA-256. An invite lasts 7
     days, is deleted when used (that is what makes it single-use), and names its teams in
     `invite_teams`, whose foreign keys drop a deleted team, rather than the JSON list sketched
     above. At most 100 unused per org. Accepting while already in the org is refused, and the
     invite stays usable. Signing up with one makes a non-operator account and joins it in the
     same transaction; an email that's taken is a 409.
   - **Chats:** `Session.team_id`; `NewSession.team_id` (left out: the personal team) and
     `SessionUpdate.team_id` take a team you may use, else 400, as `machine_id` does. A chat
     whose team you leave stays in it and stops with the step-7 message until you pick another;
     a deleted team's chats move to their accounts' personal teams, since a chat needs a team.
     The web app starts a new chat in the team of your most recently used one, derived from the
     chat list, so nothing new is stored.
   - **The team routes take `?team=<id>`:** providers and their models, key saves, the Usage
     page's OpenRouter routes, and new projects. `authenticate` resolves it (404 for a team you
     may not use) and the personal team is the default. Saving or removing a key, and the
     OpenRouter usage routes, are 403 for non-admins; members see a key's source but not its
     last four characters.
   - **Spend per team:** each model call records the team that paid
     (`chat_entries.team_id`, backfilled from its chat), so a chat that moves keeps its past
     spend where it was paid. `TeamSpend` reuses `PeriodSpend` (UTC today, ISO week, month, all
     time) and counts unpriced calls.
   - **Web:** an Organizations tab in Settings; the `/invite` page (join, or sign in or sign up
     first); a team select in the model menu when you may use more than one team; a team select
     on the Providers tab and the Usage page for the teams you manage, with the team's recorded
     spend on Usage.
9. **Hosting:** the public URL, `Secure` cookies, the sign-up setting, the manifest, the docs.
   *Done*, with these notes:
   - **Built in three commits:** `DIRECTOR_PUBLIC_URL`, then `DIRECTOR_SIGNUP`, then the
     manifest and icons. The README's Hosting section covers Caddy, `tailscale serve`, making
     the owner account before the proxy runs, and backups.
   - **The public URL** must be `https://` with nothing after the host and port; startup stops
     otherwise, without repeating the value. The Host and Origin checks accept it exactly, as
     well as loopback.
   - **"This computer" is off** on a server with a public URL, the operator included.
     `Machines` holds it as an `Option`, and anything asked of it without one is refused, so
     listing, storing folders and running a tool all stop in that one place. The folder menu
     offers it only where it is allowed (`GET /api/machines` says so in `this_computer`);
     elsewhere a chat on no machine shows "Pick a machine", or a link to Settings → Machines
     when there is none. That was a follow-up commit, which covers non-operators too.
   - **Open sign-up** makes an account with its personal org alone, never the operator. Every
     sign-up now checks the email first (a 409). `AuthState.sign_up_open` tells the sign-in page
     to link to `/setup`, which makes either the owner's account or, where open, anyone's.
   - **The manifest** opens a standalone window, coloured like the icon. Its icons are made from
     the desktop app's: transparent-cornered at 192 and 512 px, and opaque at 512 px (maskable)
     and 180 px (Apple).
   - **Left for later:** a limit per client address on sign-ins and sign-ups (the per-email
     throttle and the hashing limit are what there is), email verification, the `__Host-`
     cookie prefix, and running the first sign-up only from loopback.
   - **Checked:**
     - Route tests: a server with a public URL answers to it and loopback only, takes writes
       from its own origin only, sets Secure cookies (and clears them as Secure), and serves its
       operator no folders, listed or stored; this computer refuses even a write when off; the
       public URL's parsing; open sign-up makes accounts that aren't the operator.
     - 21 mutants, all caught (13 for the public URL, 8 for sign-up).
     - End to end on a QA server, with the Host and Origin a proxy passes on (no real proxy or
       TLS ran): the public host and loopback answered and another host didn't; sign-up from
       another site was refused and from the public origin made the owner, with a Secure
       cookie; the owner got no folders; sign-up stayed closed; the manifest and the four icons
       were served, and the page links the manifest; sign-out cleared the cookie as Secure.
       With open sign-up: a second account made without an invite wasn't the operator and had
       its personal org alone, and its email couldn't be used again.
     - In the browser, with open sign-up: the sign-in page linked to "Create one", that page
       made an account and opened the chat, and the page's manifest loaded with no console
       errors.
10. **The sentinel**, verdicts in the web app, and the paid eval (folders plan steps 7 to 9).
    **Done** (see the folders plan, steps 7 to 9): the sentinel runs on the server, as above,
    with the chat team's OpenRouter key. The eval picked Jev as the cheap first stage, at 0.3.

## Risks, rollback, observable changes

- **A compromised server can run code on every connected machine** once the shell exists: that
  is what the feature is. What limits it: shared roots enforced on the machine, the sentinel's
  review of each shell call (or a policy of ask), the scrubbed environment, revoking a machine from the
  web app, and stopping the daemon on the machine itself. On a managed host your customers trust
  the operator with this, and the docs must say so plainly. A later option: a machine setting
  that asks on the machine itself before any shell command.
- **One tenant seeing another's data** is the biggest risk of step 7. The two-org table test
  covers every route; a route added later without a scoped query is what it would miss, so
  scoped queries live in one module per table.
- **A lost machine token** gives its holder that machine's role (answering the server's
  requests), not the account. Revoking it ends that.
- **Long polling at scale:** each online machine holds one waiting request. A thousand machines
  is a thousand idle connections, which tokio handles; past that, the WebSocket alternative.
- **Rollback:** each step reverts on its own until its migration has run. Migrations are
  one-way, as always: copy `director.db` and its `-wal` file first.
- **Observable changes:** a Machines page; `GET /api/folders` moves to
  `/api/machines/:id/folders`; `machine` and `team` on sessions; new org, team, invite and
  machine routes; keys and projects per team; a new binary; `DIRECTOR_PUBLIC_URL` and
  `DIRECTOR_SIGNUP`.

## New dependencies

None with the picks. The machine crate uses what `directord` already builds (`tokio`,
`reqwest`, `serde`, `serde_json`, `ignore`, `regex`, `dunce`, `getrandom`, `windows-sys`,
`tracing`), from the same lockfile. The WebSocket alternative (question 3) and email delivery
(question 7) would each come back with their crates, evidence and pinned versions.

## Later

- **Billing** for a managed host (Stripe or similar), with per-team budgets enforced from
  recorded costs, as the tenancy proposal sketched.
- **Email** for invites and password resets.
- **Sign-in with GitHub or Google.**
- **Team chats** others in the team can read.
- **An OS sandbox** for the shell on each machine (the folders plan's Risks).

Sources for "What others do":
[Claude Code Remote Control (DataCamp)](https://www.datacamp.com/tutorial/claude-code-remote-control),
[DevOps.com](https://devops.com/claude-code-remote-control-keeps-your-agent-local-and-puts-it-in-your-pocket/),
[GitHub: communicating with self-hosted runners](https://docs.github.com/en/enterprise-server@3.13/actions/concepts/runners/communicating-with-self-hosted-runners),
[Coder Agents architecture](https://coder.com/docs/ai-coder/agents/architecture),
[Hermes Agent terminal backends](https://www.mintlify.com/NousResearch/hermes-agent/user-guide/features/terminal-backends).
