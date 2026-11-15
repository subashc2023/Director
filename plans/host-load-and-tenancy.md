# Phase B: host load and tenancy

Status: **approved 2026-11-14 with the five picks, and step 5 changed: a server has no Ollama
unless its owner points one at it** (see "Decisions after approval"). **Built 2026-11-15** and
pushed, not deployed; progress at the end. Parent plan: `plans/v1-roadmap.md`, phase B. Follows phase A (`plans/harness-core.md`) and
append-only requests (`plans/append-only-requests.md`), both built and pushed, not deployed.

## Goal

The floor a managed, multi-tenant server needs, without changing what the agent does:

- **Light on the host.** One open chat with a running turn costs one long-lived response, not 21
  requests a second. The UI is sent compressed, and once only.
- **Fair between tenants.** One team can't take every turn slot. A server has no keyless model
  server unless its owner configures one, and then only the owner's teams use it.
- **Hard to abuse.** Public routes are limited per client address before any password hash.
- **Nothing lost to a crash.** A turn cut off by a crash or restart is repaired at startup, and
  messages queued for it survive.
- **Accounts can be recovered, deleted and taken away.** A reset link from the server owner,
  account deletion, and a data export.

Baseline: `cargo test --workspace` passes 570 tests (510 in directord), run today.

## What changed since the roadmap

Re-checked in the code today. Two roadmap claims were wrong, and they change the work:

- **T3 "no body-size limit" is wrong.** axum 0.8's `Json` and `Bytes` extractors refuse bodies
  over 2 MB unless a route disables it (`axum-core-0.5.6/src/extract/default_body_limit.rs`),
  and none does. So this phase adds no body limits.
- **T6's "row with a heartbeat" isn't needed.** One process runs every turn, so the process is the
  heartbeat: a marker set while a turn runs, and repaired at startup when the process died with
  it set, covers every case. A heartbeat only matters once a second process could own a turn.
- **Sign-in already has some limits:** five failures per email per 15 minutes, and at most four
  Argon2 hashes at once (`auth.rs:44-47`). What's missing is a per-address limit and a bound on
  requests waiting for a hash, which today wait without limit.
- **L2 (one connection behind one mutex) has no measurement behind it.** Each `/live` request
  costs two database reads (the login, then the session's owner), so L1's churn is most of what
  queues on the lock today. Fixing L1 first may remove the need. See question 4.

## Assumptions and open questions (my pick first)

1. **Turn slots per team and server-wide, not per account.** A team is the tenant: it holds the
   keys (so the provider's rate limits) and pays. An account's personal team already bounds one
   person. Four turns per team (today's server-wide number, so one user sees no change) and 16
   server-wide, the latter set by `DIRECTOR_MAX_TURNS`. A turn beyond either waits its turn
   instead of failing with 429.
   - *Else:* per account as well, a third limit.
2. **Deleting an account deletes its chats everywhere,** including chats in other orgs' teams.
   Chats are private to their account, so nobody else could read them anyway. Their model calls
   then drop out of those teams' spend totals.
   - *Else:* keep its chats in shared teams, ownerless, so the spend stays. That needs an
     "ownerless chat" state that nothing else has.
3. **The server owner's account can't be deleted in the app.** Its org marks which teams use the
   deployment's keys, and only it may use "This computer". Removing the server is how that
   account ends.
4. **The read pool waits for a measurement.** After steps 1 to 4, a free load test (16 streaming
   turns, a tab on each) records p50 and p99 of a cheap database-backed request. Under 20 ms at
   p99, the pool isn't built and the roadmap's L2 closes. Over it, I amend this plan with the pool
   and ask you again.
   - *Else:* build the pool now, as the roadmap listed.
5. **`/live` is removed in the same phase.** A tab left open across the deploy keeps its old code:
   its live view retries once a second until reloaded, and its entries still update.

Assumed, not asked:

- **The proxy appends the client's address to `X-Forwarded-For`.** Caddy sets it, and Go's
  reverse proxy (behind `tailscale serve`) appends it. I'll check both in step 6.
- **A reset link lasts 24 hours and works once.** The owner hands it over by hand, as with
  invites, so there's no email.
- **No paid calls.** Every check below runs against a fake Ollama.

## Options

**Streaming (L1).**
1. **One SSE response per turn (pick).** `GET /api/sessions/:id/events` streams the call in
   flight and the entries as they're stored, and ends with the turn. `EventSource` is native in
   browsers, sends the cookie, and reconnects by itself with `Last-Event-ID`. The client already
   polls only while a turn runs, so an idle tab still makes no requests.
2. **One SSE response per open chat, even when idle.** Turns started from another device would
   show up without a reload. Rejected for now: it holds a connection per idle tab, and nothing
   needs it before phase D.
3. **WebSockets.** Two-way isn't needed here, and SSE goes through any HTTP proxy unchanged.
   Rejected.

**How the stream learns of new entries.**
1. **The call in flight wakes it at once, and a one-second check covers the rest (pick).** It
   reads the entries the moment a reply is stored or the next call starts. A tool result or a
   notice shows within a second, as today. The check is one indexed read a second per open stream,
   with no HTTP request and no login check, against about 42 database reads a second today.
2. **Every write in a turn signals the stream.** That would be about 15 write sites in `chat.rs`
   to keep in step. Missing one leaves an entry unseen until the next call. It's the upgrade path
   if one read a second per stream ever shows up in a profile.

**Static files (L3).**
1. **Compress at build time, serve the precompressed files (pick).** A small Node script, using
   the built-in `zlib`, writes `.br` and `.gz` beside each asset. `tower-http`'s `ServeDir` already
   serves them (`precompressed_br`, `precompressed_gzip`), in the `fs` feature we have. There's no
   CPU cost per request and no new dependency.
2. **Compress per response** (`tower-http`'s `compression-br` feature). That adds the
   `async-compression` and `brotli` crates, and redoes the same work on every load. Rejected.

**Turn slots (T1).** Tokio's `Semaphore` is FIFO, so waiting turns start in the order they asked.
There's one semaphore per team, made when first used, and one for the server, always taken in that
order. The wait happens in the turn's own task, so a request never blocks on it.

**Durable turn state and the queue (T6).**
1. **The queue moves to a table, and a marker on the session says a turn is running (pick).**
   Pushing, taking and closing are each one transaction on the single writer connection, so
   phase A's guarantee ("no message is queued for a turn that won't take it") holds without the
   in-memory lock.
2. **Keep the in-memory queue and write through to a table.** That's a dual write: a push checked
   against memory and stored after could land just as the turn closes its line. Rejected.

## Interfaces

```rust
// chat.rs: GET /api/sessions/{id}/events?after=<entry id> (and Last-Event-ID on a reconnect).
// `text/event-stream`, 15 s keepalive comments. Ownership checked once, at the start. Events:
//   event: state  id: <newest entry id sent>  data: SessionState (entries after the last sent)
//   event: live   data: LiveUpdate
// It ends after a `state` whose `session.running` is false. Without a running turn, that's the
// first and only event.

/// The call in flight, as far as it has streamed since the last `live` event.
pub struct LiveUpdate {
    pub call: u64,
    /// `thinking` and `text` are the call's whole: a new call, or the first event of a stream.
    pub reset: bool,
    pub thinking: String,
    pub text: String,
    /// The call's reply entry, once stored.
    pub entry: Option<i64>,
    /// The turn is waiting for a free slot (its team's or the server's); no call is made yet.
    pub waiting: bool,
}
// Gone: `running`, `thinking_end` and `text_end` (the server tracks what each stream has sent),
// the `/live` route and `LiveQuery`.

const MAX_TEAM_TURNS: usize = 4;
// main.rs: DIRECTOR_MAX_TURNS, default 16, at least 1. SessionError::TooManyTurns is removed.

// sessions.rs: migration 25 adds `chat_sessions.turn TEXT CHECK (turn IN ('messages',
// 'compaction'))`; NULL: no turn. Set in the transaction that starts a turn.
pub enum TurnKind {
    /// Takes the messages sent while it runs (steering).
    Messages,
    /// A compaction asked for by hand: takes none.
    Compaction,
}

// chat_store.rs: migration 25 adds `chat_queue (id, session_id → chat_sessions ON DELETE
// CASCADE, text, created_at)`. Each is one transaction.
/// Queues `text` when the session's turn takes messages; `None` when no turn does.
pub fn queue(conn: &Connection, session: i64, text: &str) -> rusqlite::Result<Option<QueuedMessage>>;
/// Stores what is queued as user messages, oldest first, and empties the queue.
pub fn deliver_queued(conn: &Connection, session: i64) -> rusqlite::Result<usize>;
/// The turn would end with an answer: delivers what is queued (true), or ends the turn's line
/// (false). Replaces `Queue::take_or_close` and `restore`.
pub fn deliver_or_end(conn: &Connection, session: i64) -> rusqlite::Result<bool>;
pub fn end_turn(conn: &Connection, session: i64) -> rusqlite::Result<()>;
/// At startup, before serving: repairs every session whose `turn` is set (`repair`), and clears it.
pub fn repair_interrupted(conn: &Connection) -> rusqlite::Result<usize>;
// `QueuedMessage::id` becomes the row's id.

// http.rs / auth.rs: per-address limits on the public routes, checked before the body is
// parsed. The address is the rightmost `X-Forwarded-For` entry when DIRECTOR_PUBLIC_URL is set,
// else "this computer" (every request then comes from loopback).
/// sign-up, sign-in, reset, invite lookup, machine join: 10 a minute per address, refilled one
/// every 6 s. At most 10,000 addresses are tracked; idle ones are dropped first, and when every
/// tracked one is busy, an untracked address is refused (fails closed).
const PUBLIC_PER_MINUTE: u32 = 10;
/// Requests waiting for an Argon2 hash beyond the 4 running; past it, 503.
const MAX_WAITING_HASHES: usize = 32;

// providers.rs / main.rs: Ollama's `base_url` default goes. Without DIRECTOR_OLLAMA_URL the
// provider is off: left out of GET /api/providers, and a session can't pick it ("Ollama isn't
// set up on this server").
// inference.rs: when it's set, it is the server owner's supply (a provider with no key slot).
// `Inference::ready` and `endpoint` refuse it for a team without `deployment_keys`:
//   "Ollama on this server is for the server owner's teams."
// GET /api/providers leaves it out for those teams.

// auth.rs: account lifecycle. Migration 26 adds `password_resets (user_id PRIMARY KEY →
// users ON DELETE CASCADE, token_hash UNIQUE, created_by → users ON DELETE CASCADE, expires_at)`.
// GET    /api/accounts                    server owner only: id, name, email, created_at
// POST   /api/accounts/{id}/reset-link    server owner only, not their own account (they use
//                                         /me/password). { token, expires_at }; replaces any
//                                         earlier link. The link is /reset#<token>.
// POST   /api/auth/reset                  public. { token, password }: sets the password, ends
//                                         every login of the account, signs this browser in.
// DELETE /api/me                          { password }. 204 and the cookie cleared. 403 for the
//                                         server owner; 409 while one of its turns runs, or when
//                                         it is the only owner of an org with other members
//                                         (named). Orgs where it's the only member go with it.
// GET    /api/me/export                   JSONL download: the account, its orgs and teams, then
//                                         each chat as /sessions/:id/export writes it. No password
//                                         hash, login, key or token.
```

UI:
- **The chat** follows one `EventSource` instead of its two loops, and shows "Waiting for a free
  slot" while a turn waits.
- **Settings → Account** gains "Export my data" and "Delete account" (asks for the password).
- **Settings → Accounts**, for the server owner only, lists the accounts, each with "Reset link",
  which shows the link to copy, as invites do.
- **A `/reset` page** sets a new password and signs in.

## Tests

In the repo, beside their neighbors; each is watched failing with its step reverted (a mutant
script, as in phase A):

- **Static:** with `Accept-Encoding: br`, an asset comes back `Content-Encoding: br` with
  `Cache-Control: public, max-age=31536000, immutable`. `index.html` gets `no-cache`, and `/api`
  keeps `no-store`.
- **Events:**
  - over a streaming fake model, the stream carries the deltas in order, then a `state` with the
    reply, then a final `state` with `running: false`, and ends;
  - `after` and `Last-Event-ID` resume without repeats;
  - a stream opened after the turn ended sends one `state` and ends;
  - someone else's session is a 404.
- **Slots:**
  - a team's fifth turn waits, says `waiting`, and starts when one ends;
  - Stop during the wait ends it with "Stopped." and no model call;
  - another team's turn isn't held up by a full team;
  - the server-wide limit holds across teams.
- **Ollama:**
  - without `DIRECTOR_OLLAMA_URL` it is in no team's provider list, and a session can't pick it;
  - with it, a non-owner team's turn on it gets the message and the fake Ollama receives
    nothing. The provider list leaves it out for that team, and the owner's team works.
- **Abuse:**
  - the 11th sign-in in a minute from one address is a 429, and no hash ran;
  - another address still gets through;
  - the rightmost `X-Forwarded-For` entry is the address used;
  - past 32 waiting hashes, a 503.
- **Durable turn state:**
  - a session left with `turn` set and a call without a result is repaired at startup, with the
    notice;
  - a message queued before a restart (a new `Chat` on the same database) reaches the model with
    the next message;
  - phase A's queue tests pass unchanged.
- **Accounts:**
  - a reset link works once, expires, and only the server owner can make one; using it ends the
    account's other logins;
  - deletion needs the password and is refused for the owner, during a turn, and for an org's
    only owner. Otherwise its chats, machines and saved keys are gone, and the key store
    forgets them;
  - the export holds the account, orgs and chats, and no secret (checked by searching it for each
    stored hash and key).

**End to end, free** (a script in the scratchpad, QA daemon on 7787, the fake Ollama streaming 240
tokens over 6 s as in the roadmap):
- **Requests during one streamed reply:** 141 in 9 s before; after, the send, the stream, and the
  context reads, under 10.
- **The UI:** the entry script's bytes on the wire before and after. A second load fetches no
  `/assets` file, and `index.html` answers 304.
- **The load test** for question 4: 16 streaming turns in 4 teams with a tab each, p50 and p99 of
  `GET /api/auth`.
- **A crash:** killing the daemon mid-turn, then starting it again, shows the repair notice
  without any message sent.

## Steps

Each leaves `cargo test --workspace`, fmt, clippy and `pnpm check` green, and carries its docs
(`docs/ARCHITECTURE.md`, `README.md` for the new variable):

1. **Static files:** the compress script runs after `react-router build`; `ServeDir` serves
   precompressed files; cache headers by path.
2. **The events stream** on the server, beside `/live`.
3. **The web client moves to it;** `/live` and `LiveQuery` are removed.
4. **Turn slots:** per team and server-wide, waiting instead of refusing, `waiting` in the stream
   and the UI.
5. **Ollama** only when `DIRECTOR_OLLAMA_URL` is set, and then for the owner's teams only.
6. **Per-address limits** and the bound on waiting hashes; check what Caddy and `tailscale serve`
   send.
7. **Migration 25, structural:** the queue moves to `chat_queue` with the same behavior; the
   existing queue tests pass unchanged.
8. **Startup repair** of interrupted turns (`repair_interrupted`).
9. **Migration 26: reset links,** with the Accounts list and the `/reset` page.
10. **Account deletion.**
11. **Data export.**
12. **The load test,** with its numbers recorded here, and the read pool decided (question 4).

## Risks, rollback, observable changes

- **Proxies and SSE.** A proxy that buffers would hold the stream back. Caddy and Go's reverse
  proxy flush `text/event-stream` as it arrives. Checking it through your `tailscale serve` waits
  for the deploy, which needs your approval.
- **Browsers allow 6 connections per origin over HTTP/1.1,** which is what loopback
  (`http://127.0.0.1:7777`) uses. Each tab with a running turn holds one, as its long poll does
  today. Over HTTPS through the proxy, HTTP/2 lifts that.
- **A login signed out elsewhere keeps receiving its open stream** until that turn ends, at most
  2 hours. A new stream needs a valid login.
- **`X-Forwarded-For`:** if a proxy doesn't set it, every remote client shares one address and
  one limit. That fails closed: slow, not open.
- **Deletion is irreversible.** It needs the password, and the export comes first in the UI.
- **Migrations 25 and 26 make the database unreadable to older builds,** as every migration does
  (the build refuses a newer schema). Rolling back after a deploy means restoring the backup taken
  before it. Each step is otherwise one `git revert`.
- **Observable changes:**
  - a fifth turn in a team waits instead of a 429;
  - Ollama is off unless `DIRECTOR_OLLAMA_URL` is set (a local Ollama now needs the variable),
    and non-owner teams never see it;
  - public routes answer 429 past 10 a minute per address, and 503 when hashing is backed up;
  - new routes and `DIRECTOR_MAX_TURNS`;
  - TS bindings: `LiveUpdate` changes, `QueuedMessage::id`, and new account types.

## Decisions after approval

- **2026-11-15, step 12: no read pool.** Under 16 streaming turns with an events stream each,
  a database-backed request's p99 was about 3 ms on a release build, against the 20 ms that
  question 4 set. The one connection stays (`db.rs` says when to revisit: lock waits in traces).

- **2026-11-14, step 5: no Ollama by default.** A hosted server has no GPU, so a default of
  `127.0.0.1:11434` only makes a provider that always fails. The owner can still point
  `DIRECTOR_OLLAMA_URL` at a model server on their tailnet, such as a Qwen server: the provider
  calls only `GET {base}/models` and `POST {base}/chat/completions`, which llama.cpp's server,
  vLLM and LM Studio all serve. That needs no daemon, only the server on the same tailnet and the
  model server listening on its tailnet address. The machine relay doesn't carry model calls, and
  nothing needs it to. The label stays "Ollama" and the provider id stays `ollama` (stored in
  chats); renaming the label is a follow-up if you want it.
- **2026-11-14, step 2: `futures-util` as a direct dependency,** pinned `=0.3.34`, for the
  stream's `unfold`. `Sse` takes a `Stream`, and nothing directord depends on directly makes
  one. It is already in the build through axum, tower and hyper-util at that version, so no
  new code is compiled, as with `regex` and `dunce` before it.

## Progress

- [x] 1. Static files. The entry script went from 219,358 bytes on the wire to 59,116 (brotli;
  68,045 gzip), the whole UI from 569 KB to 173 KB. A second load in a browser took all 23
  assets from its cache and revalidated `index.html` (300 bytes). `react-router build` empties
  `build/client`, so no compressed copy outlives its file.
- [x] 2. Events stream, beside `/live`. Eight mutants caught by three new tests and the 404
  test. "Live news after the final state" is caught by timing (the test sees it when the turn
  has ended by the stream's last read), not by construction.
- [x] 3. Client on the stream, `/live` removed. Measured in the browser against the fake
  Ollama (240 tokens over 6 s), from a loaded page: **6 requests for one streamed reply**
  (the send, one events stream held 7.5 s, two context reads at the start, the chat list and
  context at the end), against 141 in 9 s before. Killing the daemon mid-reply shows "Lost
  touch with directord, retrying: the connection dropped", and the page recovers on its own
  when it's back. A stream refused with a 401 (the daemon restarted on an empty data folder)
  sends the page to sign-in.
- [x] 4. Turn slots. Six mutants (a team takes every slot, no server limit, one pool for every
  team, waiting not shown, Stop not ending the wait, a change of waiting not sent) each caught
  by the four new slot tests. The turn reads its team before its first call, so two queue tests
  now queue once that call is under way (sent earlier, a message goes out with the first call,
  as steering always did).
- [x] 5. Ollama only when set, owner's teams only. `providers::Base` (fixed, or set by a
  variable) replaces `base_url` + `base_url_var`; `Inference::base_for` holds the rule for the
  list, readiness and every call, and `NotConfigured` carries the reason (`NotReady`). Starting a
  chat on it is a 503 with the reason, as for a missing key; moving one to it is a 400. Six
  mutants caught. End to end on 7787 (`e2e-ollama.ps1`): unset, no account lists it and both are
  told "isn't set up"; set, the owner lists it and the other account is told it is the owner's.
  Two tests reached "This computer is the operator's" through Ollama because it needed no key:
  one now uses a key the account saved, the other makes Bob a member of the operator's org.
- [x] 6. Per-address limits. `public_limit.rs`: a token bucket per client address (10 at once,
  one every 6 s) in a middleware before the body is read, on sign-up, sign-in, an invite's lookup
  and a machine's join; the rightmost `X-Forwarded-For` entry when there is a public URL (Caddy
  replaces the header with the client's address unless told to trust a proxy before it, and
  `tailscale serve` overwrites it), this computer otherwise; IPv6 by /64; 10,000 addresses, then
  rested ones forgotten and new ones refused. At most 32 hashes wait beyond the 4 running, then a
  503. Nine mutants caught. End to end on 7787 with a public URL (`e2e-limits.ps1`): ten sign-ins
  from one address answered 401, the eleventh 429 with `Retry-After: 6` in 2 ms, another address
  401; 300 at once from 300 addresses (curl's parallel transfers) gave 44 401s and 256 503s. The
  invite test made 13 public requests from this computer, so it lets a minute pass on tokio's
  paused clock (the limiter reads tokio's `Instant` for that reason).
- [x] 7. Migration 25: queue table. `chat_sessions.turn` and `chat_queue`; `TurnKind`,
  `begin_turn` and the queue functions live together in `chat_store` (the plan put `TurnKind` in
  `sessions`). Each of the five turn starts marks its turn in its own transaction. A message is
  queued only while this process runs a turn in the session, so a marker a crash left can't trap
  messages before step 8 clears it at startup. Queued messages now outlive a restart, which a
  stored queue can't avoid; the next message stores them first. The 525 tests passed unchanged;
  four new ones (a message queued before a crash reaches the model after a restart, none queued
  during a compaction by hand, a new chat's first turn and an allowed call's turn take messages,
  taken back only through its own session). Nine mutants caught. Not covered by a test: a run
  anyway turn's marker (same line as the others), and a message sent in the instant between a
  turn's "nothing queued, end" and its task finishing, which is refused as busy as before.
- [x] 8. Startup repair. `chat_store::repair_interrupted`, run in `main` before anything is
  served: each session still marked gets `repair`, then none is marked. One marked and waiting
  for a decision keeps its question (its turn set it just before it died), instead of having it
  answered "not approved". A test of which sessions are repaired, and the compaction-by-hand test
  now checks that a turn ending without "nothing queued, end" stores its end. Four mutants caught
  by the tests, and a fifth (main doesn't call it) by the crash check (`e2e-crash.ps1`, QA daemon
  on 7787, fake Ollama streaming): killed mid-reply with a message queued, the restarted daemon
  logged "repaired ... sessions=1", the chat showed the notice before any message was sent and
  still had the queued message, and the next message sent the model "first, second, third".
- [x] 9. Migration 26: reset links. As planned, plus `AuthState::server_owner` so the UI shows
  Accounts to the owner alone (the two tests that compare `/api/auth`'s whole body now expect
  it). A token is checked before the Argon2 hash and taken by the statement that checks it, so
  it works once; `/api/auth/reset` shares the per-address limit. Nine mutants caught by the new
  test and the per-address one. In the browser (Vite on 7779 against the QA daemon, sign-up open):
  the owner's Settings has Accounts, with "Reset link" on the other account alone; the link opened
  `/reset`, set the password and landed signed in as that account, whose Settings has no Accounts;
  then the link answered 404, the old password 401, the new one signed in.
- [x] 10. Account deletion. `DELETE /api/me` with the password; one transaction (`delete_account`)
  as planned, refusing on the stored turn marker so the check and the delete can't be split. A
  first mutant run left one alive (the running-turn refusal): the test's 409 for it also came from
  the only-owner rule, so the test now checks which refusal it got, and the mutant then failed it.
  In the browser on the QA daemon: a wrong password showed "the password is wrong"; the right one
  deleted the account and landed on sign-in, after which it can't sign in (401); the owner's
  Settings has no Delete section.
- [x] 11. Data export. `Chat::export_account` behind `GET /api/me/export`: the account line, an
  org line per org it is in (its role, the teams it is in), then each chat as `/export` writes
  it; a chat deleted while the export runs is left out rather than failing it. The test searches
  the export for the password hash, every login's token hash, the machine's token hash and the
  saved key, as written and as stored; three mutants caught. End to end on the QA daemon with the
  fake Ollama (`e2e-export.ps1`): one chat, then the download is `application/x-ndjson`, an
  attachment named `director-account-1.jsonl`, with the account, its personal org and the chat's
  three entries, and the words "password" and "token" appear nowhere in it.
- [x] 12. Load test and the read pool decision. `run-load.ps1` + `load-test.mjs` (scratchpad):
  QA daemon built in release, the fake Ollama streaming 240 tokens over 6 s per call, 16 turns
  at once in 4 teams of the operator's org (a personal org takes no teams through the API, so
  the three extra teams were written to the QA database between two runs of the daemon), an
  events stream open on each, and `GET /api/auth` (login, user and operator reads) sampled one
  after another every 20 ms. Two runs:

  | | at rest p50 / p99 | 16 turns streaming p50 / p99 / max |
  |---|---|---|
  | run 1 | 0.76 / 1.48 ms (97) | 0.87 / 2.91 / 2.97 ms (145) |
  | run 2 | 0.72 / 1.44 ms (97) | 0.79 / 3.12 / 4.04 ms (145) |

  All 16 ran at once, all 16 streams ended (121 to 123 events each, open 7.5 to 8.5 s), and all
  16 chats got their reply. A debug build gave 7.19 ms p99 under the same load. **p99 is about 3
  ms against the 20 ms bar, so the read pool isn't built and the roadmap's L2 closes** (question
  4). Not measured: turns heavy in tool calls or compactions (more writes per second), a slower
  disk than this PC's, and a proxy in front.

## Not in this phase

- Spend caps before the call (T4) and ops basics (T7): phases D and E.
- Machines on WebSockets (L4): phase C.
- Email delivery: reset links are handed over by the server owner.
- Per-account turn limits, unless you pick that in question 1.
