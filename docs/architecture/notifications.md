# Notifications

When a user is away, Director tells their phone or computer that work waits for them, or is done.
This page covers the push itself, how the server knows they're away, and what it sends. Part of
the [architecture map](../ARCHITECTURE.md). The push URL's guard is in
[security](security.md#what-the-server-fetches).

Code: `notifications.rs` and `notifications/` (`send.rs`, `presence.rs`, `sweep.rs`,
`deliver.rs`), `push.rs`, `chat/engine/finished.rs`; the web app's `public/sw.js`.

## Web Push, with no third party

- **Subscribing.** A browser subscribes through `public/sw.js` with the server's key (VAPID, RFC
  8292), and Settings → Notifications saves the subscription for its login
  (`push_subscriptions`): one per login, gone with it.
- **A message** is JSON (a title, a body, the chat's path and the Needs you count) encrypted to the
  browser's keys (RFC 8291, `aes128gcm`, checked byte for byte against the RFC's worked example, on
  aws-lc-rs).
- **Sending.** It is POSTed to the browser's push service with `TTL` a day, `Urgency` (high for an
  ask), a `Topic` per chat, and a JWT for the service's origin, made again after 11 hours, whose
  `sub` is this server.
- **Answers.** 404, 410 and Apple's `VapidPkHashMismatch` remove the device; 429 and other
  refusals are logged.
- **The service worker** shows every push (Safari takes the permission from a site whose pushes
  show nothing), sets the app's badge, and on a tap opens the chat in an open window.
- **What shows:** a chat's name, a tool's name or a reply's first 80 characters, never a call's
  arguments.
- *Rejected:* the `web-push` crate (hyper 0.14); `web-push-native` (a second crypto stack beside
  aws-lc-rs); ntfy or Pushover (another app, and the text leaves for a third party).

## Away

- Each tab sends `POST /api/presence` every 30 seconds while it's visible and was touched in the
  last 5 minutes, and says it's leaving when hidden (it counts 30 seconds more).
- An account whose tabs are all quiet is away.
- Presence is kept in memory: after a start, the sweep waits 35 seconds for tabs to say they're
  here.

## Blocked work: a sweep

`Notifier::sweep` runs every 30 seconds, and at most every 5 after a session's `running` or
`paused` changes.

- **What it reads,** for each account with a device (or email on): its held asks
  (`agents::held_asks`) and its agents paused for money ("Waiting for money in the team's
  pool"), or for their turns before the pool: agents the board lists, so a schedule's or a
  ticket's run that hired no one too. A Stopped pause isn't sent.
- **Once each.** Each is sent once while the account is away, keyed in `chat_sessions.notified`
  (`ask:<call id>`, `paused:<kind>`), which the sweep clears once it's decided or lifted. So an ask
  still waiting when the user walks away reaches them then.
- **Schedules.** A schedule's run that couldn't start is sent once too (`schedules.notified`),
  linking to the Agents page.
- *Rejected:* a hook at each place an ask lands (there are three).

## Finished work

- When a root chat's turn ends (not a compaction asked for by hand) and nothing in its tree runs,
  waits on an ask, a timer or a job, or is paused for money,
  `Chat::tell_if_finished` tells the notifier (`Chat::watch_finished`).
- It sends the reply's first 80 characters while the owner is away and has Finished work on
  (`users.notify_finished`, on by default).
- It is sent only then: it waits for nobody, so it isn't swept.

## Email

Off by default (`users.notify_email`), on a server that sends mail: the same notifications, at
most one per chat or schedule an hour, with a link.

## The key

Made on first start and kept in `push_key`, sealed under `secret.key` like a saved provider key,
so snapshots carry it sealed. If it doesn't open, a new one replaces it and every device is
removed; each turns notifications on again.

Plans: `plans/notifications.md`, `plans/scheduled-agents.md`.
