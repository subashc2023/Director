# Signing in anywhere

Status: approved 2026-11-26 with every pick as written, all four parts; being built on branch
`sign-in-anywhere`. It replaces two drafts that were never committed, a code made on a signed-in
device and then authenticator and recovery codes. Both needed you to plan ahead, and the second
needed typing.

## The problem

An account with passkeys signs in with its password and then a passkey (`plans/machine-trust.md`,
piece 4). That's strong, but a device that can't reach one of the account's passkeys can't sign in
at all, and nothing says why or what to do. It happens three ways:

- **The passkey is in a manager this device doesn't ask.** A Bitwarden passkey on a phone where
  Bitwarden isn't turned on as the passkey provider. The owner hit this first.
- **The passkey never left the device that made it.** Windows Hello, a Chrome profile without
  sync, a security key left at home.
- **A phone can't borrow a computer's passkey.** The browser's "use a phone" (hybrid) flow lets a
  computer use a phone's passkey, never the other way round.

A passkey in a synced keychain reaches the phone by itself. The owner saw this when a device
passkey made on the laptop worked on the phone with no setup. But today you only learn which kind
you have when you're away from home and it fails.

The only ways round a missing passkey go through the owner: the reset link (for other accounts)
and `directord passkeys-off` on the server.

## How others do it

| Service | After the password | Approve on a device you have | Needs no setup |
|---|---|---|---|
| Google | Passkey, phone prompt, authenticator, SMS | Tap Yes on a signed-in phone, matching a number | Recovery email or phone |
| Microsoft | Passkey, Authenticator approval, codes | Authenticator approval, matching a number | Recovery email |
| GitHub | Passkey, authenticator, SMS, GitHub Mobile | GitHub Mobile, matching a number | None: recovery codes saved at setup |
| Apple | A code on your other Apple devices, SMS | The code on a trusted device | Account recovery, after a wait |
| Slack, Notion | An email link | None | Email |

What they share:

1. **Passkeys that sync.** Most people never see the problem, because their passkey is in the
   phone's keychain too.
2. **Approve on a device you already have,** by tapping and matching a number, not typing a code.
3. **Email is the channel that needs no setup.** It's tied to the account from the start, so it
   works when you planned nothing.
4. **After any other way in, the site offers a passkey on this device,** so the other way is used
   once per device.
5. **What a recovery sign-in can change is held back** for a while, or flagged on your other
   devices.

## Goal

1. **No dead end.** Any device with a browser and the password gets in by tapping, never typing a
   code, as long as you have a passkey somewhere, a signed-in device or your email.
2. **You rarely need the way round.** Director shows which passkeys reach your phone, and gets the
   phone ready while you're still at your computer.
3. **When a passkey can't be used, the page says why and how to fix it.** For a Bitwarden passkey:
   turn Bitwarden on for this phone, then Try again.
4. **The password alone still opens nothing.** A way in without a passkey on this device can't
   change security settings or lock you out.

Not the goal:

- **Unlocking machines.** That stays a passkey the machine pinned, checked on the machine. "Next"
  below sketches how new passkeys could reach locked machines, as its own plan.
- **Signing in with a passkey alone, without the password.** It would make phone sign-in one tap.
  It's a separate plan, and so is the browsers' quiet "conditional create" upgrade, which needs
  credentials registered without user verification; webauthn-rs's passkey API refuses those.
- **Typed codes:** authenticator apps, recovery codes, SMS.
- **Password reset by email.** Email here only approves a sign-in that already has the password.

## How it works

Five pieces. The first three add no way in. The last two do, and give a limited login.

### 1. See where your passkeys are

Settings → Account → Passkeys shows, for each passkey:

- **The provider,** when the browser names it: iCloud Keychain, Google Password Manager,
  Bitwarden, 1Password, Windows Hello. It comes from the AAGUID the browser reports at
  registration, looked up in a small table copied from the community list
  (passkeydeveloper/passkey-authenticator-aaguids). An unknown or all-zero AAGUID shows as
  "Passkey". It's only a label, and a browser that lies mislabels its own passkey.
- **Syncs** or **This device only:** the credential's backup flag. webauthn-rs verifies it and
  keeps it in the stored credential, where registration reads it, and each sign-in's result
  refreshes it (`AuthenticationResult::backup_state`).
- **Where it was last used:** "iPhone · Safari, 2 days ago", a short label from the User-Agent,
  which logins already store.

The provider table is about ten entries. A provider missing from it shows as "Passkey", and piece
2 then gives its help for every common provider.

### 2. Help where it fails

The passkey step names the account's providers: "Your passkeys: Bitwarden, iCloud Keychain". When
the browser's passkey sheet fails or is cancelled, the page shows **Can't use your passkey?** with:

- **The fix for each provider on this kind of device,** for example:
  - Bitwarden or 1Password on an iPhone: Settings → General → AutoFill & Passwords, and turn it on
    (iOS 17: Settings → Passwords → Password Options). On Android 14 and later: make it the
    passkey provider.
  - iCloud Keychain on an iPhone or iPad: there already, if it's signed in to the same Apple
    Account. Anywhere else: choose a phone in the passkey sheet and use the iPhone.
  - A security key: hold it to the phone, or plug it in.
- **Try again.**
- **The other ways in,** pieces 4 and 5.

A trip to the phone's Settings takes time, and Safari may drop the tab meanwhile. So the sign-in
attempt lasts 10 minutes instead of 5, and the page keeps it in `sessionStorage`. Try again, even
after a reload, reuses it. Only once it has expired does the page ask for the password again.

The exact steps are checked on a real iPhone and Android phone at that step.

### 3. Get the phone ready first

- **Add a phone,** in Passkeys, asks the browser for its phone sheet straight away (WebAuthn
  `hints: ["hybrid"]`; a browser that ignores hints still offers a phone in its usual sheet). Scan
  the code, Face ID, done: the phone keeps its own passkey. When the phone already has one of the
  account's passkeys, a synced one, the browser refuses it as already registered, and the page
  says **Your phone is ready.**
- **A nudge:** on a computer, under an empty draft, while none of the account's passkeys has been
  made or used on a phone, a line says **Phone not set up · Add a phone · Not now**. Not now hides
  it on that computer. A passkey counts as made on a phone when the browser says a cross-platform
  authenticator made it over hybrid.
- **Add a passkey here:** after any sign-in that didn't use a passkey on this device (pieces 4 and
  5), the page offers it first. From that limited login, within 10 minutes of signing in, it
  doesn't ask for the password again; the passkey then waits. A full login always gives the
  password, since its passkey would be trusted at once.

### 4. Approve on another device

On the stuck device, after the password: **Approve on another device**. It shows a number: "Pick
42 on your other device."

Every open Director tab of a login that may approve (The rules) shows **Sign in on iPhone · Safari,
from 203.0.113.4?**, three numbers, **My number isn't here** and **Deny**. Picking the right number
asks that device for one of the account's trusted passkeys, Touch ID or Face ID, and the stuck
device is in.

- It's offered when the account has a login that may approve, used in the last 30 days.
- Requests reach open tabs on a new stream, `/api/me/events`, owned by the sign-in code. It checks
  the login on each event and ends when the login is signed out or loses the right to approve.
  The chat list's stream can't do this: it knows only the account, not the login. A tab opened
  later lists the pending requests. There's no push notification: Director has no service worker.
- The stuck page waits by long polling, up to 25 seconds a request. The wait route is public but
  outside the per-address limit, because a request id is 256 random bits, with nothing to guess.
- The wrong number, My number isn't here, or Deny ends the request and counts as a failed sign-in.
  The stuck page says "Denied. If that wasn't you, someone has your password."
- Like the attempt, the stuck page keeps the request in `sessionStorage`, so a reload carries on
  waiting.

### 5. Approve by email

On a server with mail set up, after the password: **Email me a link**. The page shows a number. The
email says "Sign in on iPhone · Safari?" with **Review**.

- **Opened in the browser that's waiting,** Review signs it in, with no number.
- **Opened anywhere else** (a mail app's own browser, another device), it shows the device, the
  address, three numbers and My number isn't here. The right one signs the waiting browser in.
  That includes Director added to an iPhone's home screen: it keeps its own cookies, so a link
  that opens in Safari always takes this path.
- The email also says: if you didn't just try to sign in, someone has your password; change it.
- Each account can turn it off: Settings → Account → **Sign in by email**.

Mail is SMTP, set on the server with `DIRECTOR_SMTP_URL` and `DIRECTOR_MAIL_FROM`, and checked with
`directord mail-test <address>`. The link also needs `DIRECTOR_PUBLIC_URL`. A server without them
doesn't offer email. Once set, the same mail carries the security notices in The rules.

## The rules

**Full and limited logins.**

- A login made with a trusted passkey on this device is **full**, as today: its own passkey, a
  synced one, or a phone's through the browser's sheet.
- A login made by approval or email is **limited,** and ends after 1 day. Today `identify` pushes
  every login out to 30 days each hour, with a fixed 30-day cookie, so each login gets its own end
  (`ends_at`): renewal never passes it, and the cookie's Max-Age follows it.
- A login made with a waiting passkey (below) is limited too, for as long as the passkey waits.
- A limited login can do everything except the **security settings:**
  - change the password, remove a passkey, sign out other logins, delete the account;
  - turn email sign-in on or off, approve other sign-ins, keep a waiting passkey;
  - in orgs: invites, roles, removing members, deleting an org or team. An invite makes an
    account even when sign-up is closed, which would give an intruder a lasting account of their
    own;
  - the owner's reset links, and whatever today needs a passkey on a public server (adding a
    machine).
- Logins from before this change stay full. Accounts without passkeys sign in as today.

**Adding a passkey from a limited login.**

- It's allowed; it's the point. The passkey signs in at once, and the current login switches to
  it.
- **The new passkey waits,** and its logins stay limited, until one of these:
  - **Keep,** from a full login, with a tap of a trusted passkey;
  - **7 days pass with no full login of the account used.** That's the case of losing every other
    device. While any full login is in use, the wait never ends by itself, so an intruder can't
    outwait someone who uses Director.
- Every full login shows **New passkey on iPhone · Keep · Remove**, with where, when and how it was
  added: "iPhone · Safari, from 203.0.113.4, 3 minutes ago, after an email sign-in". The account's
  email gets the same notice.
- **Remove** deletes it and signs out every login it made.
- **Changing the password removes every waiting passkey,** as well as signing out other logins as
  it does today. "Someone has your password; change it" then clears an intruder out completely.
- **Machines never get a waiting passkey.** `/api/machine/passkeys` (what `lock on` and joining
  pin) leaves them out, and so does the passkey tap for approving or keeping. Passkeys reminds you
  to run `lock on` only once a passkey is trusted.

**Removing any passkey signs out the logins made with it.** Today they stay signed in.

**Limits.**

- Each waiting browser has its own request, and an account has at most 3 pending. A fourth is
  refused rather than replacing yours: "Too many sign-in requests. Someone may have your
  password."
- A request and its email link last 15 minutes. The link works once.
- At most 5 emails per account per hour.
- The number has 2 digits, and the approver picks from three.
- Requests and email tokens live in memory, like sign-in attempts, so a restart drops them.
- The new public routes go in `is_public` (`http.rs`). All but the wait go in `is_limited` too.

## Security

| Way in | What it takes | A live fake site | Login |
|---|---|---|---|
| A passkey on this device | The password, the passkey, Face ID or a PIN | Can't relay it | Full |
| A phone's passkey through the browser's sheet | The password, the phone, Bluetooth range | Can't relay it | Full |
| Approve on another device | The password, a full login's tap of a trusted passkey, the number | Can relay the number | Limited |
| Email | The password, the inbox, the number or the same browser | Can relay the number | Limited |
| The owner's reset link, `passkeys-off` | The owner, or the server | Not applicable | As today |

What each attacker gets:

1. **Only the password:** nothing. A request they start reaches you as an approval or an email you
   didn't ask for, which tells you to change the password.
2. **The password and your inbox:** limited logins. A passkey they add keeps making limited logins
   until you Remove it or change the password, and every device you use shows it, with where it
   came from. It never reaches the security settings while you're using Director elsewhere, and
   machines are never given it.
3. **A live fake site** that relays the password and the number: the same as 2. A passkey can't be
   relayed, which is why only a trusted passkey on this device makes a full login.
4. **Request spam:** every request needs the password first, then at most 3 pending, 5 emails an
   hour and the failure throttle. Someone with the password can still crowd out the requests and
   use up the emails. The ones you didn't start tell you so, and the cure is a new password from a
   full login, or the owner's reset link.

An account that turns email off relies on passkeys and approvals. Losing every device then needs
the owner, as today.

**What changes from today:** an account with passkeys gains two ways in without a passkey on this
device. Both need the password and something else you hold, and both make limited logins. The
machine lock, the boundary for running anything on a machine, doesn't change.

## Options

| | With no planning ahead? | Tap only? | Verdict |
|---|---|---|---|
| **The five pieces** | Yes with email; otherwise with a signed-in device | Yes | **Pick** |
| A code made on a signed-in device (first draft) | No: that device every time | No | No |
| Authenticator and recovery codes (second draft) | No: set up first | No: typing | No |
| Only fixing the phone's provider | Only when a manager on the phone holds the passkey | Yes | Do it (piece 2), not enough alone |
| The password and a wait (signed in after 24 hours unless cancelled) | Yes | Yes | No: the password becomes the only factor for anyone patient |
| A recovery link saved in your password manager | No: save it first | Yes | Later, if servers without mail need one |
| Email links that sign in whichever browser opens them | Yes | Yes | No: a mail app's browser gets the login, not yours |

## Interfaces

| Route | Who | Answer |
|---|---|---|
| `POST /api/auth/signin` | Public | `Passkey` gains `providers`, `approve: bool` and `email: bool` |
| `POST /api/auth/signin/approval` `{attempt, by}` | Public, limited | 201 `{ request, number }`; it uses up the attempt. `by` is `device` or `email` |
| `POST /api/auth/signin/approval/wait` `{request}` | Public, not limited | 200 `User` and the cookie; 202 still waiting, after up to 25 s; 410 denied or expired |
| `POST /api/auth/approve/look` `{token}` | Public, limited | 200 `{ device, address, numbers, same_browser }` |
| `POST /api/auth/approve` `{token, number?}` | Public, limited | 200, and signs this browser in when it's the one waiting |
| `POST /api/me/passkey-check` | Full login | 200 `{ check, options }`, for a passkey tap |
| `GET /api/me/signin-requests` | Full login | 200, the pending requests |
| `POST /api/me/signin-requests/{id}/approve` `{number, check, credential}` | Full login | 204; 400 wrong number, which ends the request |
| `POST /api/me/signin-requests/{id}/deny` | Full login | 204 |
| `POST /api/me/passkeys/{id}/keep` `{check, credential}` | Full login | 204 |
| `PUT /api/me/email-sign-in` `{on}` | Full login | 204 |
| `GET /api/me/events` | Any login | A stream of `signin_request` and `security` events; it checks the login on each one |

`GET /api/me` and `GET /api/me/logins` say how each login was made and whether it's limited.
`POST /api/me/passkeys/finish` also takes the AAGUID the browser reports.
`GET /api/machine/passkeys` leaves out waiting passkeys.

**Schema (migrations 63 to 65, one for each of the first three parts):**

- 63, `passkeys`: `aaguid`, `synced`, `added_user_agent` and `used_user_agent` (labelled when
  read, so a better label reaches old rows), and `phone_used_at`.
- 64, `passkeys`: `waiting_since` (empty once trusted) and `added_how` (the device, address and
  sign-in shown next to Keep). `logins`: `method` (`password`, `passkey`, `device` or `email`;
  older rows stay full), `passkey_id` and `ends_at` (a limited login's fixed end).
- 65, `users`: `email_sign_in`, on by default.

**Dependency:** `lettre`, for SMTP over rustls without OpenSSL, pinned with `=` at step 9. Mail
services (Postmark, Resend, SES, Fastmail, Gmail) all speak SMTP, so Director ties itself to none.

## Steps

Each leaves `pnpm check` green and is about 200 lines. Each part is its own pull request.

**Part A: see and fix; no new way in.**

1. Migration 63, the device label from the User-Agent, and recording the provider, sync flag and
   devices when a passkey is added or used. Tests: the labels, the AAGUID table, the flags
   refreshed at sign-in.
2. Web: the Passkeys list, Add a phone with the hybrid hint, Your phone is ready.
3. Sign-in help: `providers` in the answer, Can't use your passkey?, Try again, the 10-minute
   attempt kept in `sessionStorage`. Checked on a real iPhone and Android phone.
4. The phone nudge, and the 10-minute password rule. Tests for the rule. (Add a passkey here
   comes with step 8, the first sign-in that needs it.)

**Part B: the rules, then approval.**

5. Login methods and `ends_at`, renewal that stops at it, and the security settings check,
   including org admin. Removing a passkey signs out its logins. A test for each setting and for
   the 1-day end.
6. Waiting passkeys: Keep, the 7-day rule, the passkey check over trusted passkeys only, a password
   change removing them, and `/api/machine/passkeys` leaving them out. Tests for each, including
   that a full login in use holds the wait open. (`/api/me/events` comes with step 7, which
   needs it first.)
7. Sign-in requests: the routes, the number, the long poll, the passkey on the approver, the
   `signin_request` event. Tests: the wrong number and My number isn't here end it, another
   account's request fails, a limited login can't approve, a request uses its attempt once, a
   fourth pending request is refused, the routes are public and limited as listed, and every wait
   has a time limit.
8. Web: Approve on another device at both ends, and Add a passkey here after it, tried on another
   port with its own data folder.

**Part C: email.**

9. Mail: `lettre`, the variables, `directord mail-test`, and sending with a 10-second limit. Tests
   with lettre's stub transport.
10. Email approval: the token, the same-browser shortcut, the look and approve routes, 5 an hour,
    and Sign in by email. Tests.
11. Web: Email me a link, the Review page and the toggle; notices by email when a passkey is added
    or removed.

**Part D: docs.**

12. README (Passkeys), ARCHITECTURE (Security and access), hosting (mail), machines (new passkeys
    and the lock), and this plan's Progress.

## Next: new passkeys and locked machines

A passkey added after `director-machine lock on` doesn't unlock that machine until `lock on` runs
there again (`docs/machines.md`, The lock). A synced passkey is the same credential everywhere, so
it already works; a phone's new passkey doesn't.

A later plan could let a passkey the machines already pinned sign a new, trusted one, and have
machines check that signature against their pins, so a stolen server still can't add a key. The
machine would need its own challenge and check (webauthn-rs only makes random challenges) and a
new protocol op. That changes the machine-trust boundary, so it gets its own plan. Until then,
Passkeys reminds you to run `lock on` on locked machines once a new passkey is trusted.

## Risks, rollback and what you'll see

- **Risk:** two new ways in without a passkey on this device. Both need the password, both make
  limited logins, and a passkey added through them waits, in view of every device, until you keep
  it.
- **Risk:** someone with the password can crowd out requests and emails (Security, 4).
- **Risk:** mail lands in spam. hosting.md says to use a mail service with the domain's SPF and
  DKIM set up.
- **Risk:** approvals only reach open tabs. Email covers the laptop that's shut at home.
- **Rollback:** revert the parts. The new columns are added, not changed, and the old code ignores
  them. Unsetting the mail variables hides email.
- **What you'll see:** the provider and Syncs in Passkeys, Add a phone, a banner on computers until
  a phone is set up, Can't use your passkey? at sign-in, Approve on another device, and Email me a
  link.

## Open questions (my pick first)

1. **All four parts, in order?** Yes. Part A alone fixes the owner's case.
2. **Email sign-in on by default where mail is set up?** Yes. Off by default brings back the dead
   end for anyone who never found the setting.
3. **A limited login lasts 1 day?** Yes, long enough to add a passkey here or finish a task.
4. **A passkey added from a limited login waits for Keep, or for 7 days with no full login used?**
   Yes. A fixed wait, such as 3 days, would let an intruder outwait someone who just didn't open
   Settings. With 7 days, someone who lost every other device gets everything back within a week.
5. **Approving asks the approver for a passkey?** Yes. It keeps an unlocked laptop left open from
   approving by itself, and costs one tap.
6. **Limited logins may use machines that are unlocked or never locked?** Yes. The lock is the
   boundary for machines, and a phone that can't run agents is of little use. No would block every
   machine tool until the passkey is kept.
7. **SMTP through lettre, rather than one mail service's API?** Yes.

## Progress

All four parts are built on branch `sign-in-anywhere`, not merged or deployed. Part A ends at
`sign-in-anywhere-a`, Part B at `-b` and Part C at `-c` (local branches), for one pull request
each if wanted.

- **Part A (steps 1 to 4).** As planned, with these changes:
  - The provider table has the 11 AAGUIDs two sources agreed on. Proton Pass, KeePassXC and the
    rest show as "Passkey", and get the help for any password manager.
  - A passkey counts as made on a phone when the browser says a cross-platform authenticator made
    it over hybrid (`FinishPasskey.on_phone`).
  - Not now hides the nudge on that computer (`localStorage`), not for the account.
  - Add a passkey here moved to step 8, with the first sign-in that needs it.
- **Part B (steps 5 to 8).** As planned. `/api/me/events` came with step 7. Trying it in a
  browser showed the right number always came first among the three; it's at a random place now.
- **Part C (steps 9 to 11).** As planned. On the link's page, My number isn't here sends a
  number not among the three, which ends the request as a wrong one does.
- **After a security review** of the branch:
  - A password change or reset now ends the account's sign-ins in progress (passkey attempts and
    taps, and requests waiting), and turning email off ends those by email. Before, an attempt
    begun with the old password could still be approved.
  - The 10-minute rule applies to limited logins alone; a full login gives the password to add a
    passkey, so a stolen new cookie can't make a trusted one. The phone nudge opens Settings.
  - The browser that asked by email is marked by a `__Host-` cookie over https, so another
    subdomain can't plant it, and approving in that browser collects the login in the same step.
  - Approvers name a request by an id of its own; the secret that collects the login goes only
    to the waiting browser.
  - Adding and removing team members take a full login, and a failed email's reason stays in the
    log.
- **Step 12.** README (Passkeys and the mail variables), ARCHITECTURE (Security and access),
  hosting (Mail) and machines (The lock).

**Tried** on port 7791 with its own data folder: the Passkeys list, the sign-in help at desktop
and phone widths and across a reload, the phone nudge, the approval dialog and Deny reaching the
waiting page, a limited login's Add a passkey here and locked note, and a waiting passkey's Keep
in Settings.

**Not tried:** a real passkey ceremony in a browser, since the test browser has no authenticator
(the Rust tests sign with a software passkey); real email, which needs a public URL and an SMTP
service; and the help's Settings paths on a real iPhone and Android phone.
