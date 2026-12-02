# Security

How a request is let in, how people sign in, what is rate limited, how an id from outside is
checked, and what the server serves and fetches. Part of the [architecture map](../ARCHITECTURE.md)
(principles 6 and 7). Accounts and teams are in [accounts](accounts.md); the sentinel, which
reviews what agents run, in [sentinel](sentinel.md); a machine's own lock in
[machines](machines.md#the-lock).

## Request layers

`directord` binds only loopback addresses, because it serves plain HTTP. Other computers reach it
through a proxy on the same server that terminates TLS (Caddy, or `tailscale serve` for a
tailnet), at the `https://` address `DIRECTOR_PUBLIC_URL` names. Every request passes these
layers, in order (`http.rs`):

1. **The `Host` check** (`require_known_host`). A `Host` that is neither a loopback name
   (`localhost`, `127.0.0.1`, `[::1]`) nor the public URL's host is a 403. This blocks DNS
   rebinding: a page pointing its own name at 127.0.0.1 would otherwise be the daemon's origin.
2. **The `Origin` check** (`require_known_origin`). A request other than GET or HEAD whose
   `Origin` is neither the daemon's own loopback origin (its port, or the dev server's in
   `DIRECTOR_DEV_ORIGIN`) nor the public URL is a 403. Cookies aren't held to a port, so a page
   another program serves on another local port is a stranger here. A request with no `Origin`,
   such as curl's, passes; a browser always sends one on a cross-site POST.
3. **The login check** (`authenticate`). Every `/api` route needs a login except those
   `is_public` lists: health and the auth state (GET); sign-up, sign-in and its passkey step,
   asking for and waiting on an approval, the emailed link's look and approve, sign-out and a
   reset (POST); a machine's join and an invite's lookup (POST); and downloads of
   `director-machine`, which take a login or a join code. A machine's own routes
   (`/api/machine/...`, its link among them) check its token instead. A path that matches no
   route needs a login too. The UI's own files are public.

A server with a public URL also sends `Strict-Transport-Security: max-age=31536000` on every
response, without `includeSubDomains`.

## Logins

- **The cookie.** A login is a random token (32 bytes) in an HttpOnly, `SameSite=Strict` cookie,
  `director_login`. On a server with a public URL it is also `Secure` and named
  `__Host-director_login`, so a page on another subdomain can't plant a login of its own. Only
  the token's SHA-256 is stored, so a copy of the database can't be replayed as cookies.
- **Expiry** (`logins.ends_at`). A login ends 30 days after it was last used. One made by
  approval ends a day after it was made, however it's used.
- **Passwords** are hashed with Argon2id and are 15 to 256 characters. At most four hashes run at
  once and 32 wait; past that, a 503.
- **Failed sign-ins** are throttled per email: five per 15 minutes from one client address (or
  one login, for a password asked again), and 30 from all of them. A stranger who knows an email
  can't keep its owner out from their own address, and a guesser spread over many addresses is
  still held.
- **Reset links.** The server's owner sees every account (Settings → All accounts,
  `GET /api/accounts`) and makes a reset link for any but their own
  (`POST /api/accounts/:id/reset-link`). Nothing is emailed: the owner hands it over.
  - It is `/reset#<token>`; the fragment never reaches a server log.
  - It is stored as its SHA-256 in `password_resets`, one per account, replaced by the next.
  - `POST /api/auth/reset` takes it once, within 24 hours: it sets the password, ends every login
    of the account and signs this browser in. A token that doesn't work is a 404 before any hash.

## Signing in anywhere

Each login records how it was made (`logins.method`): `password`, `passkey` (with `passkey_id`, so
removing the passkey signs it out), `device` or `email`. A login made by approval, or with a
passkey that still waits, is **limited** (`auth::LOGIN_LIMITED`). `Caller::require_full` refuses a
limited login the password, passkeys, other logins, deleting the account, org admin, reset links,
the email setting, approving and keeping, and adding a machine.

- **Approval** (`approval.rs`). A sign-in whose password checked out trades its passkey attempt
  for a request (`POST /api/auth/signin/approval`), shows a 2-digit number and long-polls
  (`/wait`, public but outside the per-address limit; its id is 256 random bits).
  - A full login hears of it on `GET /api/me/events`, a stream that rechecks its login. It picks
    the number among three and taps a trusted passkey (`POST /api/me/passkey-check`).
  - At most 3 requests wait per account, for 15 minutes each, in memory. The wrong number or Deny
    counts as a failed sign-in.
- **By email** (`mail.rs`, lettre over rustls), on a server with `DIRECTOR_SMTP_URL`.
  - The link is `/approve#<token>`, used once.
  - The browser that asked carries a `director_wait` cookie (`__Host-director_wait` over https,
    so no other subdomain can plant it). Opened there, the link needs no number, and approving
    collects its login in the same step.
  - Five emails an hour per account; `users.email_sign_in` turns it off. Adding or removing a
    passkey emails a notice.
- **Request ids.** A request has a public id, for approvers, and a separate secret that collects
  its login, which only the waiting browser holds. A password change or reset ends the account's
  sign-ins in progress (`Auth::forget_sign_ins`); turning email off ends those by email.
- **Waiting passkeys.** A passkey added from a limited login waits (`passkeys.waiting_since`, with
  `added_how`), and its logins are limited, until a full login keeps it with a tap, or until 7
  days pass with no full login used (`passkeys::settle_waiting`, checked hourly per login). A
  password change removes waiting passkeys, and `GET /api/machine/passkeys` leaves them out, so a
  machine's lock never pins one.
- **Labels.** A passkey's provider comes from the AAGUID its browser reports (a small table in
  `passkeys.rs`), its sync from the backup flag, and devices from the User-Agent (`device.rs`).

## Rate limits on public requests

`public_limit.rs` limits the public requests that cost a password hash or test a secret: sign-up,
sign-in and its passkey step, asking for an approval, the emailed link's look and approve, a reset,
an invite's lookup, a machine's join, and downloads of `director-machine` (which can test a join
code and each send megabytes).

- **The limit:** 10 a minute per client address, one more every 6 s, then a 429. It is checked
  before the body is read.
- **Closing.** That refusal, like any answer given before its request's body is read to the end
  (a 401, a body the route doesn't take), says `Connection: close` and ends the connection, so no
  client or proxy sends its next request on one being dropped (`close_unless_body_read`).
- **The address.** With a public URL, the last `X-Forwarded-For` entry (the one the proxy saw),
  with an IPv6 client counted by its /64. Without one, every request is this computer's.
- **Memory.** At most 10,000 addresses are tracked. Those back to 10 are forgotten first; when
  none is, a new address is refused.
- **Not counted:** waiting for an approval (it would use up the limit while it waits, and its id
  leaves nothing to guess), and a machine's own routes, which carry its token, checked by a
  SHA-256 alone.

## An id from outside

An id from a URL, or one a model names in a tool call, is checked once, and the code past the
check holds a value only the check makes:

- A chat route takes a `Mine` (`chat/owned.rs`): the account's chat, or a 404 "no such session",
  the same as for a chat that doesn't exist. Every `Chat` method a route calls takes it, not an
  id. A test reads the routes under `/sessions/{id}` from the source and checks each answers
  another account with that 404.
- The routes that only read a chat (the chat, its events, its files, its team view and stream,
  its export) take a `Readable` instead: the account's chat, or one shared with a team it may use
  ([chat](chat.md#sharing)). A `Mine` becomes a `Readable`, never the other way, so a route that
  writes can't be reached through sharing; a test calls every other route as a member of that team
  and expects the 404.
- The history tools take an `agents::Readable`, and a brief an `agents::Hire`.
- A machine route acts on the `OwnMachine` that `machines::find` returns (`machines/own.rs`). An
  `OnMachine` isn't proof: a shared machine's models make one.
- A team route acts on the `TeamPlace` that `orgs::require_team` returns.

Inside, the engine's ids stay plain: they came from the turn, never from a request.

## What the server serves

- **The UI's policy.** The served UI gets a strict Content-Security-Policy. The hashes of React
  Router's inline scripts are computed from `index.html` at startup, so the daemon is restarted
  after the UI is rebuilt.
- **The UI's files are compressed once, at build time.** `apps/web/scripts/compress.mjs` writes a
  `.br` and a `.gz` copy beside each, which `ServeDir` sends to browsers that accept one. Files
  under `/assets` are named by their content, so they're cached for a year (`immutable`), and a
  missing one is a 404. `index.html` and the icons are checked on every load (`no-cache`, a 304
  while unchanged), so a deploy shows at the next load. *Rejected:* compressing per response,
  which redoes the same work on every load and adds the `brotli` crate.
- **Files attached to chats** come from the UI's origin (`GET /api/sessions/:id/files/:file`, 404
  for a file that isn't that chat's or a chat that isn't the account's), so nothing in one may
  run there.
  - Its kind comes from its bytes; SVG is refused.
  - It is served as its kind's type with `nosniff` and
    `Content-Security-Policy: default-src 'none'; sandbox`: an image inline, which the UI shows
    only through `<img>`, and a PDF or text file as a download.
  - A file's id is never reused and its bytes never change, so it is the one API response a
    browser keeps (`private`, a year).

## What the server fetches

- **Provider base URLs are fixed.** The daemon ignores the SDKs' variables such as
  `ANTHROPIC_BASE_URL`: following one would send that provider's key wherever it points. The one
  model server an operator names is Ollama's (`DIRECTOR_OLLAMA_URL`, [providers](providers.md)).
- **`web_fetch`** (`web.rs`) connects only to public addresses, checked as each connection is
  made (a resolver that drops private addresses, redirects followed by hand), so DNS rebinding
  and redirects can't reach the server's own network. Which URLs run without asking is in
  [tools](tools.md#toolsets).
- **A push goes to a URL a user gave the server.** Each push goes out through `web_fetch`'s guard
  (`web::guarded_client`, `web::check_url`): https only, no redirects, and only to public
  addresses, checked at every send rather than once when saved. The body is ciphertext the server
  made; the answer is read only for its status and a few kilobytes of why. The lock screen shows a
  chat's name, a tool's name or a reply's first 80 characters, never a call's arguments
  ([notifications](notifications.md)).

## Rejected

- **A bearer token in `localStorage`.** Script can read it, so an XSS bug could steal it.
- **JWTs.** They can't be revoked before they expire.
- **TLS in the daemon, for now.** It would mean certificates and their renewal in the daemon too.
- **Bundling the UI and calling the daemon cross-origin.** The login cookie would have to be
  third-party, which webviews block or partition.

Plans: `plans/sign-in-anywhere.md`, `plans/ownership-by-type.md`, `plans/security-gaps.md`,
`plans/host-load-and-tenancy.md`, `plans/chat-attachments.md`, `plans/notifications.md`.
