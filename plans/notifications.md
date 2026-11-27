# Notifications: Director tells you when it needs you

Status: done. Approved 2026-11-27 with the four picks as written, built on branch `notifications`,
merged as `d17acb7` and deployed as director-0.1.0-d17acb7a1f the same day. Progress is at the end.

Four plans put this off: the company ("web push on the PWA"), the super-agent and wake timers
("when an agent waits for you"), and the cleanup ("or a report lands with the Director"). The
cleanup built the first half: the Needs you count, and "(2) Director" in the tab's title
(`routes/shell.tsx:91`).

## The problem

Agents work on your machines while you're elsewhere. When they stop for you, nothing reaches
you unless a Director tab is open and you look at it. Three things stop for you:

- **An ask you hold.** A call waits for your OK: a tool whose policy is Ask, a sentinel referral,
  or a protected call. It lands with you three ways: `agents::wait` returns `Holder::User`
  (`agents.rs:198`, from `chat/tool_calls.rs` and `chat/harness_turn.rs`), or a hirer passes it up
  to you (`chat/hiring.rs:876`). `agents::held_asks` (`agents.rs:394`) lists them.
- **A pause.** A chat's tree ran the turns it may run since your last message
  (`Paused::Unattended`, `chat/wake.rs`), or its next call didn't fit its budget
  (`Paused::Budget`, `chat/turn_call.rs`). `Paused::Stopped` is you or an agent stopping it, so it
  isn't news.
- **Finished work.** A chat you started ends a turn and nothing in its tree still works: the
  Director has written up what its team did. Nothing marks this today.

## Goal

1. **When you're away, your phone or computer shows it** within seconds, with the chat's name and
   a few words. Tapping it opens that chat.
2. **When you're using Director, nothing buzzes.** The app's own count already shows it.
3. **Blocked work reminds you once when you leave.** An ask still waiting when you walk away
   reaches you then.
4. **Nothing new to install or run:** no app store app, no third-party service, no new crate.

Not the goal:

- **Notifying other members of a team.** A chat has one owner, `chat_sessions.user_id`, and asks
  go to them. Shared chats are their own plan (`plans/organizations-and-machines.md`, Later).
- **Deciding from the notification.** Allow and Deny on a lock screen would approve a call
  without a passkey or a signed-in page. Later, with its own security section.
- **An inbox, quiet hours, muting a chat, SMS, a native app.** Later, if the basics earn them.

## What's there now

- **Mail.** `mail.rs` sends plain text over SMTP (`Mailer::send`, `mail.rs:91`) with a 10 s limit,
  no queue and no rate limit. Its only caller is `passkeys.rs:758`, which spawns the send and logs
  failures. The live server has `DIRECTOR_SMTP_URL` and `DIRECTOR_MAIL_FROM` set (names checked
  2026-11-27, not values).
- **Live updates.** The app opens server-sent event streams: the session list
  (`sessions-stream.ts`), a team (`team-stream.ts`) and a chat (`conversation.tsx`). State changes
  call `Chat::list_changed` (`chat.rs:334`), one `watch` channel for every account. The server
  counts open streams in total (`Chat.streams`), not per account, and can't tell a tab you're
  looking at from one left open in the background.
- **The web shell.** `public/manifest.webmanifest` has `display: standalone` and scope `/`, so an
  iPhone can add Director to its Home Screen as an app. There is no service worker. The CSP
  (`http.rs`, `security_headers`) has no `worker-src`, so it falls back to `default-src 'self'`:
  a same-origin `/sw.js` is allowed without a change.
- **Secrets.** Provider keys are sealed with AES-256-GCM under `<data dir>/secret.key`
  (`keys.rs`). Snapshots leave `secret.key` out on purpose (`deploy/backup.sh:8`).
- **Crypto and HTTP.** directord already depends on aws-lc-rs 1.19 (ECDH P-256, HKDF and HMAC,
  AES-128-GCM, ECDSA P-256 signing) and reqwest 0.13. `web::public` (`web.rs:88`) and its
  resolver keep `web_fetch` off private and loopback addresses.
- **Logins.** `logins` (`db.rs:75`) holds one row per signed-in browser; signing out deletes it.

## How it works

### 1. Web Push

The browser makes a push subscription: an endpoint at its push service (Apple's, Google's,
Mozilla's, Microsoft's) and two keys. Director stores it. To notify, Director encrypts a small
JSON message to those keys (RFC 8291) and POSTs it to the endpoint, signed with Director's own key
(VAPID, RFC 8292). The push service wakes the browser, and Director's service worker shows the
notification. The push service only sees ciphertext.

Where it works:

| Where | Needs |
| --- | --- |
| Chrome, Edge, Firefox on a computer or Android | Turn on, allow |
| Safari on a Mac | macOS 13 or later; turn on, allow |
| iPhone and iPad | iOS 16.4 or later, and Director added to the Home Screen first; then turn on in that app |

Safari and iOS have no silent pushes: a push that shows nothing loses the site its permission. So
the service worker shows every push it gets, and the server only sends what should be shown.

### 2. Away

The app tells the server you're here. Each tab sends `POST /api/presence` every 30 seconds while
it's visible and you've touched it in the last 5 minutes, and says it's leaving when it's hidden
(a `keepalive` fetch on `visibilitychange`). You're **away** when no tab of yours has said it's
here in the last 90 seconds. The server keeps this in memory; after a restart everyone is away
until their next beat.

Any device counts: using Director on your laptop keeps your phone quiet.

### 3. What sends a notification

- **Blocked work: a sweep.** For each away account, one query finds the asks it holds and its
  Budget or Unattended pauses. Each has a key (`ask:<call id>` or `paused:<kind>`), stored in a
  new `chat_sessions.notified` column once sent, so each is sent once. When the ask is decided or
  the pause lifted, the sweep clears the column, so the next one sends again. It runs on
  `list_changed` (at most every 5 seconds) and on a 30-second tick, which is what catches you
  leaving.

  A sweep over state, not a hook at each place an ask lands, so a fourth way to land an ask
  later is covered without anyone remembering this plan. It survives restarts, since the key is
  stored.
- **Finished work: at the turn's end.** In `run_turn` (`chat/turn.rs`), after the report: when
  the chat has no hirer (you started it), the turn wasn't a compaction, it isn't waiting on an ask
  or paused, nothing it hired still works or waits, and you're away. Sent only at that moment:
  finished work isn't blocked, so it doesn't remind you when you leave.

What each says (title, then body):

| Kind | Title | Body |
| --- | --- | --- |
| Ask | The chat's name | Waits for your OK: `shell_run` |
| Budget pause | The chat's name | Paused: out of budget |
| Unattended pause | The chat's name | Paused: 100 turns on its own (your limit) |
| Finished | The chat's name | The reply's first 80 characters |

A tap opens `/chat/<id>` for that chat (a hire's chat for its ask), in an open Director window
if there is one. The message also carries the account's count of asks and pauses, which the
service worker puts on the app's icon (`setAppBadge`), and the page sets the badge from its own
Needs you count whenever it's open.

### 4. Email

Off by default. On, it sends the same notifications by email, when you're away, at most one per
chat an hour, with a link to the chat. Shown only when mail is set up, like Email me a link.

### 5. Settings → Notifications

A new section after Account:

- **This device:** Turn on (asks the browser, from your tap, as iOS requires), or On with Turn
  off and Send a test. When it can't: "Add to Home Screen first" on iOS Safari, "Blocked in
  browser settings" when refused, "Not supported here" otherwise.
- **Devices:** each device with notifications on (browser and system from its login), when it was
  added, and Remove.
- **Finished work:** on or off (default on).
- **Email me:** on or off (default off), when mail is set up.

## The rules

1. Only the chat's owner is notified, and only when away.
2. A subscription belongs to the login that made it (`ON DELETE CASCADE` from `logins`). Signing
   out, or ending that login from another device, stops that device's notifications.
3. Endpoints must be `https` and resolve to public addresses, checked with `web_fetch`'s guard on
   every send, not only when saved.
4. A push service's 404 or 410 deletes the subscription. A 403 from Apple naming the key
   (`VapidPkHashMismatch`) does too: the device made it under another key. 429 skips that send
   and logs it. Other failures log a warning. Each send has a 10-second limit.
5. Messages stay under the 3,993 bytes RFC 8291 leaves in a 4,096-byte push; text is cut, never
   the JSON.
6. Headers: `TTL` one day; `Urgency: high` for asks, `normal` otherwise; `Topic` per chat, so a
   newer message for a chat replaces one not yet delivered.
7. VAPID: the JWT's `aud` is the endpoint's origin, `exp` 12 hours out (the limit is 24), and
   `sub` is `DIRECTOR_PUBLIC_URL`, not anyone's email. One JWT per push service, renewed after
   11 hours, since Apple asks for no more than one an hour.
8. The service worker opens only URLs on its own origin.

## Security

- **The VAPID key** is generated on first start and stored in a one-row table, sealed under
  `secret.key` like provider keys. Snapshots carry it sealed, and a restore with `secret.key`
  brings it back. If `secret.key` is lost, a new key is made, push services refuse the old
  subscriptions (rule 4), and each device turns notifications on again.
- **What the push service learns:** the endpoint, when and how big, not the text.
- **What the lock screen shows:** the chat's name, the tool's name, and for finished work the
  reply's first 80 characters, as the phone's preview setting allows. Never a call's arguments.
- **The server POSTs to a URL a user gave it.** Rule 3 keeps that off the server's own network,
  as for `web_fetch`. The body is ciphertext the server made, and the answer is read only for its
  status.
- **Presence** is per account and only quiets that account's own notifications.
- **A limited login** (signing in anywhere) may turn notifications on: they change nothing about
  the account's security, and rule 2 ends them with the login.

## Options

| Question | Pick | Lost |
| --- | --- | --- |
| How to reach you | Web Push, with email as a choice | Email only (slow, and every ask an email); ntfy or Pushover (another app, and the text leaves for a third party); a native app |
| Push library | Our own, about 150 lines on aws-lc-rs, checked against RFC 8291's worked example | `web-push` 0.11.0 (2025-02): hyper 0.14 and http 0.2, not reqwest 0.13. `web-push-native` 0.5.0 (2026-07): maintained, but brings RustCrypto's P-256 and AES beside aws-lc-rs |
| Away | Beats from visible, used tabs | An open stream (background tabs hold them); always notify (buzzes while you're looking) |
| Blocked work | A sweep over state | A hook at each place an ask lands or a chat pauses |

## Interfaces

- **Migration 66:**
  - `push_subscriptions` (`id`, `login_id` → `logins` on delete cascade, `endpoint` unique,
    `p256dh`, `auth`, `created_at`, `last_sent_at`).
  - `push_key` (one row: the sealed private key and the public key).
  - `users.notify_finished` (default 1), `users.notify_email` (default 0).
  - `chat_sessions.notified`.
- **HTTP** (all signed in):
  - `GET /api/notifications`: the VAPID public key, this account's devices, and its two settings.
  - `POST /api/notifications/devices`: the browser's subscription; saved for this login, replacing
    any row with the same endpoint.
  - `DELETE /api/notifications/devices/:id`: one of this account's devices.
  - `PATCH /api/notifications`: `finished`, `email`.
  - `POST /api/notifications/test`: a test to this login's devices.
  - `POST /api/presence`: `{ device, here }`.
- **Types** through ts-rs: `Notifications`, `PushDevice`, `NewPushDevice`, `NotificationsPatch`.
- **Web:** `public/sw.js` (plain JavaScript, about 40 lines: `push`, `notificationclick`),
  `notifications-settings.tsx`, `presence.ts`, and the badge beside the title in `shell.tsx`.
- **Docs:** ARCHITECTURE (a Notifications section; Security and access), README (turning them on,
  the iPhone's Home Screen step), hosting (the key is in the database; nothing to set up).

## Steps

Each is one commit of about 200 lines, with its tests in the file it tests.

1. **`push.rs`: encryption and signing.** RFC 8291's `aes128gcm` and the VAPID JWT on aws-lc-rs,
   with no sending. Tests: RFC 8291 Appendix A's worked example, byte for byte, if aws-lc-rs can
   take its fixed keys; else a round trip through a receiver written in the test. A JWT verifies
   with the public key and has the right `aud`, `exp` and `sub`; an oversized message is refused.
2. **The key and the devices.** Migration 66; the sealed key made on first start; the
   notifications routes and types. Tests: a device belongs to its login and goes when the login
   goes; another account can't list or remove it; an `http://` or private endpoint is refused.
3. **Sending.** The POST with its headers, through the guard, and rule 4's answers. Tests against
   a local stand-in push service: the headers, a 410 deleting the device, a 429 keeping it.
4. **Presence and the sweep.** Tests, each wait with a time limit: an ask you hold sends once
   while you're away and nothing while you're here, then sends when you leave; a new ask sends
   again; an ask an agent holds never sends; Budget and Unattended pauses send, Stopped doesn't.
5. **Finished work and email.** Tests: a root chat whose tree is idle sends; a hire's turn, a turn
   while hires work, and a compaction don't; Finished off sends nothing; email goes at most once
   per chat an hour, and not at all when it's off.
6. **The web app.** The service worker, the settings section, presence beats, the badge, and
   opening the chat from a tap. Tests for the pure parts (when a tab counts as here; which
   message a setting's state shows).
7. **Docs,** then `pnpm check`.
8. **Try it.**
   - On a QA daemon (port 7791, its own data folder): the settings section in each state, and a
     message reaching a local stand-in push service. The browser pane can't receive real pushes,
     and Chrome isn't installed on this Mac.
   - **After the deploy, on your devices** (needs you): turn on in Safari on the Mac and in the
     Home Screen app on your iPhone; Send a test; leave an ask waiting and walk away; tap the
     notification.

## Risks, rollback and what you'll see

- **iPhone needs the Home Screen step.** Safari in a tab can't get pushes on iOS. The settings
  section says so.
- **Away can be wrong.** A visible tab on a second screen you've touched in the last 5 minutes
  counts as here. Locking a phone or switching apps hides the tab, so that device stops counting
  at once.
- **Push services can be slow or drop messages.** Apple and Google don't promise delivery; the app's
  Needs you count stays the source of truth.
- **Rollback:** revert the steps. The migration only adds tables and columns, which older code
  ignores. Devices stop getting anything; turning notifications off in the browser clears them
  there.
- **What you'll see:** Settings → Notifications; on your phone, "Waits for your OK: shell_run" under
  a chat's name when an agent needs you; a number on the app's icon; and, if Finished work is on,
  the Director's first words when its team is done.

## Open questions (my pick first)

1. **Email too?** *Pick:* yes, off by default, at most one per chat an hour. *Else:* Web Push only.
2. **Finished work on by default?** *Pick:* yes, for chats you started, only when you're away.
   *Else:* off, so only blocked work sends.
3. **Remind on leaving?** An ask you saw but left undecided reaches your phone when you walk away.
   *Pick:* yes, once. *Else:* only what happens while you're away.
4. **The reply's first words on the lock screen?** *Pick:* yes, 80 characters, as the phone's
   preview setting allows. *Else:* the chat's name and "Finished" only.

## Sources

- [RFC 8030](https://www.rfc-editor.org/rfc/rfc8030.txt) (TTL, Urgency, Topic, status codes),
  [RFC 8291](https://www.rfc-editor.org/rfc/rfc8291.txt) (encryption, the worked example),
  [RFC 8292](https://www.rfc-editor.org/rfc/rfc8292.txt) (VAPID).
- Apple, [Sending web push notifications](https://developer.apple.com/documentation/usernotifications/sending-web-push-notifications-in-web-apps-and-browsers)
  (`sub`, `exp`, JWT renewal, `VapidPkHashMismatch`, no silent pushes);
  WebKit, [Web Push for web apps on iOS and iPadOS](https://webkit.org/blog/13878/web-push-for-web-apps-on-ios-and-ipados/).
- MDN: [Push API](https://developer.mozilla.org/en-US/docs/Web/API/Push_API),
  [worker-src](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Content-Security-Policy/worker-src),
  [Clients.openWindow](https://developer.mozilla.org/en-US/docs/Web/API/Clients/openWindow).
- [aws-lc-rs 1.19.0](https://docs.rs/aws-lc-rs/1.19.0/aws_lc_rs/) (`agreement`, `hkdf`, `hmac`,
  `aead`, `signature`).
- crates.io: [web-push](https://crates.io/crates/web-push),
  [web-push-native](https://crates.io/crates/web-push-native).

## Progress

- 2026-11-27: drafted from the code (the hook points, mail, the streams, the CSP, the keys) and
  the sources above.
- 2026-11-27: approved with the four picks as written (email off by default, at most one per chat
  an hour; finished work on, only when away; remind once on leaving; the reply's first 80
  characters).
- 2026-11-27: steps 1 to 7 built on branch `notifications`:
  - `cab51af` step 1: `push.rs`. The RFC 8291 worked example comes out byte for byte
    (`agreement::PrivateKey::from_private_key` takes its fixed key).
  - `1fe8b62` step 2: migration 66, the key, the device routes.
  - `6d428f8` step 3: sending, tested against a stand-in push service on loopback.
  - `993c26f` step 4: presence and the sweep.
  - `d7693e8` step 5: finished work (`chat/finished.rs`) and email.
  - `5d620ab` step 6: the web app.
  - `714cbde` step 7: the docs.
- Deviations from the plan:
  - `push_key` keeps only the sealed PKCS#8; the public key comes from it.
  - `push_subscriptions.login_id` is unique: a browser has one subscription, and subscribing again
    replaces it.
  - `POST /api/presence` takes `{ tab, here }`: each tab names itself, so hiding one tab doesn't
    end another's in the same browser. A tab that hides counts 30 seconds more, so switching away
    for a moment buzzes nothing; a reminder on leaving comes 30 to 60 seconds after.
  - After a start, the sweep waits 35 seconds, so open tabs say they're here before anything goes.
  - A listed device has a short name (`device::label`, "iPhone · Safari"), as sign-ins do.
- 2026-11-27: an independent review (Opus) found nothing high. Fixed in `f45a2dd`: pushes,
  accounts and finished chats go at once, so a push service that doesn't answer holds up nobody
  else; a push that failed on every device for a passing reason goes again at the next sweep; the
  JWT cache is bounded; without a public URL, `sub` is `mailto:director@localhost` (Apple wants
  https or mailto); a tab shown again says so at once; finished work waits out the start; a
  message queued for a chat means it isn't finished. Kept: another account's login may take over a
  subscription by its endpoint, since that's the same browser signed in there, and endpoints are
  secret.
- Not tried before the deploy: real delivery to Apple's, Google's or Mozilla's push services. The
  browser pane denies notifications, so only the section's Blocked and Off states were seen there,
  on the QA daemon (7791).
- 2026-11-27: merged as `d17acb7` (pull request 15) and deployed as director-0.1.0-d17acb7a1f. The
  server made its push key on start. Settings' test push then arrived on the user's Mac and on
  their iPhone, from the Home Screen app. Not seen yet in real use: an ask, a pause or finished
  work arriving while away, and the email.
