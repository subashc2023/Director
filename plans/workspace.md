# Slice: the workspace (accounts, chat sessions, the new UI shell)

Status: **built and merged** (accounts f17970b, chat sessions 2c2bdba, UI 3788405, 2026-11-13). On 2026-11-13 the user specified the layout and asked to build it, plus
sign-up, sign-in and security, "using subagents as needed". As with `plans/director-chat.md`, the
work started without a separate approval round. Nothing merges without the user.
Branch: `workspace`, off `director-chat` (`76bb7cb`).

## Goal

- **Accounts.** Director gets accounts. On first run you create the owner account; after that you
  sign in. Every API route except a few public ones needs a signed-in user.
- **Chat sessions.** You can have many conversations with the Director. Each has its own model,
  tool switches, context and spend.
- **The UI shell from the user's spec:**
  - 3rem bars on all four sides, with a 3rem × 3rem square in each corner;
  - two sidebars that expand, which turns their corners into rectangles;
  - a floating composer that docks to the bottom bar after the first message;
  - a settings page.

Managers and workers come next, in their own plan. Managers facilitate and workers code, so no
agent has to do both jobs at once.

## Assumptions and open questions

- **Signup is for the first account only.** It creates the owner. Later accounts need invites,
  which are a follow-up. With no user-management UI, a second person can't join yet.
- **Sign-in is by email and password.** Nothing is emailed, so the email is just a unique
  identifier, chosen so invites can use it later.
- **Projects and Usage are business-wide.** Chat sessions belong to the user who created them.
- **What already exists:**
  - The current transcript moves into one session called "Earlier conversation".
  - That session has no owner until the first account adopts it at sign-up.
- **Settings are per device** (theme, chat width, which sidebars are open), stored in
  `localStorage`. The user called them "non-user/profile settings".
- **The 4th tab on each sidebar is TBD,** so nothing is drawn for it.
- **Open question for the user:** where the right sidebar's tabs go when it is expanded. The spec
  says only that the top-right corner "can say the name of the current tab". I put the tabs in
  the top corner on both sides. Collapsed, a tab is just its icon; expanded, the active tab also
  shows its name. That way the top-right says the current tab's name, and the two sidebars
  behave the same.

## Decisions

**1. How a signed-in browser proves who it is.**

- **A. Opaque session token in an HttpOnly cookie.** The token is random, and only its hash is
  stored in SQLite.
- **B. Bearer token kept in `localStorage`.**
- **C. Signed JWT.**

*Pick A.*

- Script can't read an HttpOnly cookie, so an XSS bug can't steal the session.
- A server-side row makes sign-out and "sign out that device" immediate.
- C can't be revoked before it expires, and needs a signing key to manage.
- B is still how a future TUI or channel client will authenticate; it's not needed yet.
- **Cookie:** `director_login=<64 hex>; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000`.
- **The token** is 32 bytes from the OS RNG (`getrandom`). The `logins` table stores its SHA-256
  (`sha2`), so a copy of the database can't be replayed as cookies.
- **Expiry:** a login lasts 30 days from when it was last used. `last_seen_at` is written at most
  once an hour.

**2. Passwords.**

- Hashed with Argon2id (`argon2` crate defaults, which are OWASP's: 19 MiB, t=2, p=1), on a
  blocking thread.
- Length 15 to 256 characters. 15 is NIST SP 800-63B-4's minimum when a password is the only
  factor; the maximum caps hashing work.
- An unknown email is verified against a fixed dummy hash, so response time doesn't reveal which
  emails exist. The error is always "wrong email or password".
- Five failures for one email within 15 minutes block that email for 15 minutes (429). The count
  is kept in memory and resets on restart. That is enough while the daemon is loopback-only.
- Changing the password signs out every other login.

**3. Cross-site requests and response headers.**

- `SameSite=Strict` keeps the cookie off cross-site requests.
- **Origin check.** A non-GET request with an `Origin` header that isn't a loopback origin gets
  403. The JSON content-type requirement stays.
- **The Host guard (DNS rebinding) stays.**
- **CORS for the Tauri origins goes** (see decision 4).
- **Every response:** `X-Content-Type-Options: nosniff` and `Referrer-Policy: no-referrer`.
- **`/api` responses:** `Cache-Control: no-store`.
- **The served UI** gets a Content-Security-Policy:
  `default-src 'self'; script-src 'self' <hashes>; style-src 'self'; img-src 'self' data:; connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'`.
  - React Router's SPA build puts four inline scripts in `index.html`. Their SHA-256 hashes are
    computed when the daemon starts, from the `index.html` it serves.

**4. How the packaged desktop app reaches the daemon.** This revisits ARCHITECTURE decision 5.

- **A. The window shows the daemon's own origin** (`http://127.0.0.1:7777`).
  - The bundle holds only a small "connecting" page. It polls `/api/health`, then navigates the
    window to the daemon.
  - Same origin, so the cookie just works.
  - The UI can no longer drift out of version with the daemon.
- **B. Keep the bundled UI and call the daemon cross-origin.** The cookie would need
  `SameSite=None; Secure`, and webviews block or partition third-party cookies (WKWebView always
  does).
- **C. A bearer token only for the desktop app.** That is a second authentication path to
  secure and test.

*Pick A.* What it costs:

- **Before the daemon answers,** the window shows the bundled "connecting…" page, not the app.
- **If the daemon stops while the app is open,** the UI shows its existing "can't reach directord"
  error with Retry.
- **Development is unchanged:** `pnpm desktop` loads Vite at `localhost:7778`, which proxies
  `/api`, so it is also same-origin.

**5. Chat sessions in the daemon.**

- **Storage.**
  - A `chat_sessions` table.
  - `chat_entries.session_id`, `NOT NULL`, with a foreign key. The table is rebuilt with SQLite's
    usual copy-and-rename, since `ADD COLUMN` can't add `NOT NULL` without a default.
- **Each session has:**
  - a title: the first line of its first message, cut to 80 characters;
  - a model, defaulting to `DIRECTOR_MODEL`;
  - `disabled_tools`, a JSON array of names, default empty.
- **Turns.**
  - One turn at a time per session, and at most 4 running across all sessions; more gets 429.
    The cap bounds spend from many tabs.
  - Repair, history and limits work exactly as today, scoped to the session.
- **A disabled tool** isn't offered to the model and isn't listed in the system prompt. If the
  model calls it anyway, it gets an error result.
- **A model change** applies from the session's next model call.
- *Rejected:* a single conversation with "topics". The spec makes the right sidebar session-scoped:
  its config, context and tools.

**6. Context accounting.** `GET /api/sessions/:id/context`.

- **Total.** After a model call, the session's context total is the tokens the provider reported:
  that call's prompt tokens plus its completion tokens.
- **Split.**
  - System prompt and tool definitions are estimated as characters ÷ 4.
  - Messages are the total minus those two estimates.
  - Before any call, everything is estimated.
- **Free space.** The UI takes the model's context length from the catalog it already loads for
  the model picker. It shows `free = context_length − total − output reserve`.
- **History window.** The UI also shows the window's budget (200,000 characters ≈ 50,000
  tokens), since older turns drop out of what the model sees.
- *Rejected:* a tokenizer per model, which means a dependency per vendor for an estimate.

**7. UI state.**

- **Routes decide the left sidebar's tab:** `/chat…`, `/usage…`, `/projects`.
- **The right tab, which sidebars are open, the theme and the chat width** are per-device
  preferences in `localStorage`. Every read and write is wrapped in try/catch, with defaults if
  storage is blocked.
- **Theme:** `html[data-theme="light"|"dark"]` overrides the `prefers-color-scheme` default.
- **The user menu** uses the native Popover API.
- **Icons** come from `lucide-react`, pinned:
  - ISC licence, tree-shaken, and it's the real package (lucide-icons/lucide on GitHub).
  - Drawing a dozen consistent icons by hand means more code to maintain than the dependency.

## Interfaces

### Schema

Migration 3, landed in the base commit:

```sql
CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    email         TEXT NOT NULL UNIQUE,  -- trimmed and lowercased by the daemon
    name          TEXT NOT NULL,
    password_hash TEXT NOT NULL,         -- Argon2id PHC string
    created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
CREATE TABLE logins (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash   TEXT NOT NULL UNIQUE,   -- hex SHA-256 of the cookie's token
    user_agent   TEXT,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_seen_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    expires_at   TEXT NOT NULL
) STRICT;
CREATE INDEX logins_by_user ON logins(user_id);
```

Migration 4 (sessions):

- `chat_sessions(id, user_id NULL REFERENCES users ON DELETE CASCADE, title, model, disabled_tools, created_at, updated_at)`.
  - A `NULL` `user_id` means the session predates accounts. The first account adopts it.
- `chat_entries` is rebuilt with `session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE`,
  keeping every CHECK.
- Index `chat_entries(session_id, id)`.
- Existing rows go to one session, "Earlier conversation", whose model is the newest assistant
  entry's model, or `anthropic/claude-haiku-5.5` if there is none.

### Routes

Public:

| Route | Body | Answers |
| --- | --- | --- |
| `GET /api/health` | none | `Health`, unchanged. |
| `GET /api/auth` | none | `AuthState`. |
| `POST /api/auth/signup` | `SignUp` | 201 `User` and sets the cookie. 409 if any account exists, 400 if invalid. |
| `POST /api/auth/signin` | `SignIn` | 200 `User` and sets the cookie. 401 "wrong email or password". 429 when throttled. |
| `POST /api/auth/signout` | `{}` | 204. Deletes this login if there is one and clears the cookie. |

Signed in. Every other `/api` route answers 401 `{ "error": "sign in first" }` without a valid
login.

| Route | Body | Answers |
| --- | --- | --- |
| `GET /api/me` | none | `User`. |
| `PATCH /api/me` | `UpdateProfile` | `User`. |
| `POST /api/me/password` | `ChangePassword` | 204. Other logins are deleted. 400 if the current password is wrong or the new one is invalid. |
| `GET /api/me/logins` | none | `Login[]`, newest first. |
| `DELETE /api/me/logins/:id` | none | 204, or 404 if the login isn't yours. Deleting the current login signs out. |
| `GET /api/sessions` | none | `Session[]`, yours, most recently updated first. |
| `GET /api/sessions/defaults` | none | `SessionDefaults { model }`: what a draft's first message creates the session with. Added after the live check. |
| `POST /api/sessions` | `NewSession` | 202 `NewSessionReply`. Creates the session and starts its first turn. 400, 429, 503 as for messages. |
| `GET /api/sessions/:id?after=N` | none | `SessionState`. Entries are paged exactly like today's `GET /api/chat`. 404 if not yours. |
| `PATCH /api/sessions/:id` | `SessionUpdate` | `Session`. 400 for an invalid model id or an unknown tool name. |
| `POST /api/sessions/:id/messages` | `NewChatMessage` | 202 `ChatEntry`. 409 if this session's turn is running, 429 if 4 turns are running. |
| `POST /api/sessions/:id/stop` | `{}` | 204. |
| `GET /api/sessions/:id/context` | none | `SessionContext`. |
| `GET /api/tools` | none | `ToolInfo[]`. |
| `/api/projects`, `/api/openrouter/*` | | Unchanged, but now need a login. |

`GET/POST /api/chat` and `POST /api/chat/stop` are removed. `ChatState` goes with them.

### API types (ts-rs, `#[ts(export)]`)

```rust
// auth.rs
pub struct AuthState { pub needs_setup: bool, pub user: Option<User> }
pub struct User { pub id: i64, pub email: String, pub name: String, pub created_at: String }
pub struct SignUp { pub name: String, pub email: String, pub password: String }
pub struct SignIn { pub email: String, pub password: String }
pub struct UpdateProfile { pub name: String }
pub struct ChangePassword { pub current_password: String, pub new_password: String }
pub struct Login {
    pub id: i64,
    pub user_agent: Option<String>,
    pub created_at: String,
    pub last_seen_at: String,
    /// The login this request was made with.
    pub current: bool,
}
/// Put in request extensions by the auth middleware; handlers take `Extension<UserId>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserId(pub i64); // not exported to TS

// sessions
pub struct Session {
    pub id: i64,
    pub title: String,
    pub model: String,
    pub disabled_tools: Vec<String>,
    pub running: bool,
    pub created_at: String,
    pub updated_at: String,
}
pub struct SessionState { pub session: Session, pub entries: Vec<ChatEntry> }
pub struct NewSession { pub text: String, pub model: Option<String>, pub disabled_tools: Vec<String> }
pub struct NewSessionReply { pub session: Session, pub entry: ChatEntry }
pub struct SessionUpdate { pub model: Option<String>, pub disabled_tools: Option<Vec<String>> }
pub struct NewChatMessage { pub text: String } // unchanged
pub struct ToolInfo { pub name: String, pub description: String, /// Changes state when it runs.
                      pub writes: bool }
pub struct SessionContext {
    pub model: String,
    /// Estimates (characters / 4) of what the next model call sends.
    pub system_prompt_tokens: u32,
    pub tool_tokens: u32,
    /// The conversation inside the history window. After a model call: that call's reported
    /// prompt + completion tokens minus the two estimates above (never below 0). Before one: an
    /// estimate.
    pub message_tokens: u32,
    /// Most conversation the history window keeps (its character budget / 4).
    pub message_budget_tokens: u32,
    /// Output tokens each call may use (`max_completion_tokens`).
    pub output_reserve_tokens: u32,
    /// The newest model call's reported tokens, if it reported them.
    pub last_call: Option<CallTokens>,
    pub spend: SessionSpend,
}
pub struct CallTokens { pub prompt_tokens: u32, pub completion_tokens: u32 }
pub struct SessionSpend {
    /// Sum of the calls that reported a cost, BYOK charges included.
    pub total: UsdNanos,
    pub model_calls: u32,
    pub unpriced_calls: u32,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
}
// openrouter.rs, added to ModelSummary
pub supports_tools: bool, // "tools" is in the model's supported_parameters
```

### UI

**Routes.**

| Route | Page |
| --- | --- |
| `/setup` | Outside the shell. First-run account creation. |
| `/signin` | Outside the shell. |
| `/` | Redirects to `/chat`. |
| `/chat` | A new chat (a draft). |
| `/chat/:id` | A session. |
| `/usage` | Was `/supply`. |
| `/usage/models`, `/usage/models/:author/:slug` | Were under `/supply`. |
| `/projects` | Projects. |
| `/settings` | Device settings. |
| `/account` | Profile, password and sign-ins. |

- **Removed:** the Overview page.
- **Redirects:**
  - A 401 from any call goes to `/signin`.
  - `/signin` and the shell go to `/setup` while `needs_setup` is true.

**Grid.**

```
columns: L 1fr R   rows: 3rem 1fr 3rem   (L, R = 3rem collapsed; 18rem / 22rem expanded)
 ┌────┬──────────────── top bar ────────────────┬────┐
 │ TL │ page title                               │ TR │
 ├────┼──────────────────────────────────────────┼────┤
 │left│                 main                     │right│
 ├────┼──────────────────────────────────────────┼────┤
 │ BL │ bottom bar (the chat's config line)      │ BR │
 └────┴──────────────────────────────────────────┴────┘
```

- The page is exactly the viewport (`100dvh`), and only the panels scroll.
- 1px lines separate the bars.
- Under 720px both sidebars start collapsed, and an expanded one overlays the main area.

**Left sidebar** (the user's scope).

- **TL.**
  - Collapsed: the expand button.
  - Expanded: the tabs in a row, each an icon plus its label, and a collapse button.
- **Body.**
  - Collapsed: the tabs as a column of icons (links with tooltips).
  - Expanded, by tab:
    - **Chat:** a "New chat" button and your sessions (title, when last updated, a dot while
      running).
    - **Usage:** "Spend and keys" and "Models".
    - **Projects:** the project list.
- **BL.**
  - Collapsed: a circle with your initials.
  - Expanded: the circle with your name and email.
  - Clicking it opens a menu with Account and Sign out.

**Right sidebar** (the open session's scope).

- **TR.**
  - Collapsed: the expand button.
  - Expanded: the tabs in a row, where the active one shows its name, plus a collapse button.
- **Body, collapsed:** the tabs as a column of icons. Clicking one expands the sidebar to that
  tab.
- **Config tab:**
  - The model, chosen with a native `<input list>` of models that support tools.
  - The model's name, context length, and input and output price per million tokens.
  - The session's title and creation time.
- **Context tab:**
  - "N% used" and a bar segmented by part.
  - Tokens used out of the context length.
  - One row per part: system prompt, tool definitions, messages, output reserve, free space.
  - A spend block: session total, model calls (with any unpriced ones), and tokens in and out.
  - A note on what is estimated and on the history window.
  - It refetches on open and whenever a turn ends.
- **Tools tab:** each tool with a switch, its name, its description, and a "reads" or "writes"
  tag.
- **On a draft (`/chat`):** Config and Tools edit the draft, which is sent with the first message.
  Context says it starts after the first message.
- **On pages that aren't chat:** "Open a chat to see its config, context and tools."
- **BR:** a gear linking to `/settings`, with the label "Settings" when expanded.

**Composer.**

- **Before the first message** it's a card floating in the middle of the main area, as wide as the
  chat width. It holds the textarea with the config line attached below it.
- **After the first message** the config line becomes the content of the bottom bar. The textarea
  sits directly on top of the bottom bar. Both are the chat width, centred, like the transcript.
- **The config line:**
  - a model chip, which opens Config;
  - a tools chip "N tools", which opens Tools;
  - a context chip "≈N% · $x", which opens Context;
  - Send, or Stop while a turn runs, at its right end.
- Enter sends; Shift+Enter adds a line, as today.

**Settings page (`/settings`).**

- Theme: System, Light or Dark.
- Chat width: a range of 36 to 96rem in steps of 4, default 48. It applies to the transcript and
  the composer.

**Account page (`/account`).**

- Name: editable. Email: read-only.
- Change password: current, new and confirm.
- Sign-ins: device (user agent), created, last seen, "this device", and a Sign out button per
  row.

## Tests

- **Accounts (Rust).**
  - Hash and verify.
  - Signup works once, then 409.
  - Signin: a wrong password or an unknown email gives the same 401.
  - Throttling: 429 on the 6th try.
  - The cookie's attributes.
  - Protected routes give 401 and the public ones work.
  - A cross-origin POST gives 403; same-origin and no-Origin POSTs pass.
  - An expired login is rejected.
  - A password change deletes the other logins.
  - Revoking a login, and signing out.
  - CSP hashes match a test `index.html`'s inline scripts.
  - `nosniff` and `no-store` headers are present.
- **Sessions (Rust).**
  - Migration 4 keeps existing entries, in one session.
  - Two sessions' histories are isolated.
  - Another user's session gives 404.
  - Turns run in two sessions at once; a second turn in one session gives 409; a fifth running
    turn gives 429.
  - A disabled tool is missing from the request the fake model receives, and calling it gets an
    error result.
  - A session's model is the one in the request.
  - PATCH validation.
  - Context numbers before and after a call.
  - Spend sums.
  - `GET /api/tools`.
  - `supports_tools` is parsed.
  - The first account adopts orphaned sessions.
- **UI.** `pnpm check`'s typecheck and build, then a browser walk-through. There's no UI test
  runner, and adding one is out of scope.

## End-to-end check

Free model only: `DIRECTOR_MODEL=nvidia/nemotron-3.5-lightning:free`.

1. `pnpm check` exits 0.
2. A fresh data dir redirects to `/setup`. Create the account, which lands on `/chat`.
3. Sign out, then sign in. A wrong password shows the generic error.
4. With the old database: the "Earlier conversation" session is there, owned by the new account.
5. A new chat starts with the composer floating. After the first message it is docked. A second
   session is independent.
6. Turn off `create_project` and ask for a project. The model can't do it, and the turn says so.
7. Change the model in Config. The next reply's meta line shows the new model.
8. The Context tab shows real totals after a reply. Its spend matches the turn totals.
9. Settings: theme and chat width apply at once and survive a reload.
10. Expand and collapse both sidebars. The corners change between squares and rectangles.
11. `curl` with no cookie gets 401 on `/api/projects`. A POST with `Origin: http://evil.example`
    gets 403.
12. `pnpm desktop`: sign in and chat. A packaged build loads the daemon's origin after the
    connecting page.

## Steps

1. **Base commit.** This plan and migration 3. It's structural, and the existing tests pass.
2. **In parallel, in worktrees:**
   - **Accounts and security.** `auth.rs`, the middleware, the headers, the CSP, removing CORS,
     and the desktop connecting page.
   - **Chat sessions.** Migration 4, a multi-session `Chat`, tool switches, context, `/api/tools`
     and `supports_tools`.
   - **UI.** The shell, the pages, settings, auth pages and the sessions UI, built against the
     types above. Its binding files are written by hand, and `cargo test` regenerates them at the
     merge, which turns any drift into a typecheck error.
3. **Merge.**
   - The first account adopts orphaned sessions, in the sign-up transaction.
   - The real `auth.rs` replaces the sessions branch's stand-in for `UserId`.
   - Fix any drift between the bindings.
4. **Docs and checks.**
   - README: the run steps, first-run sign-up and the Usage rename.
   - ARCHITECTURE: decisions 4 and 5 rewritten, and sessions in "Today".
   - Then the end-to-end check.

## Risks and rollback

- **Lockout.** A forgotten password has no reset yet. The follow-up is a `directord` command that
  sets one. Until then, delete the user's row in `data/director.db`.
- **Packaged desktop.** It now needs the daemon reachable to show the app. The connecting page
  says so.
- **Spend.** Several sessions can run at once, but at most 4 turns run across all of them. Each
  turn is still capped at 10 calls.
- **Rollback.** Revert the branch. Migrations 3 and 4 make the database unreadable to older
  builds, so restore a copy of `data/director.db`, which should be taken before the first run.

## Not in this slice

- Invites and more accounts.
- Password reset.
- TOTP or passkeys.
- Remote access over Tailscale.
- Renaming or deleting sessions.
- Markdown rendering.
- Streaming.
- Managers and workers (next plan).
- The 4th tabs.

## Progress

- 2026-11-13: plan written; base commit `79fbf9f` (this plan and migration 3).
- 2026-11-13: three worktree agents built the parts in parallel. They were merged in this order:
  - accounts (`0d8f07f`, `b471eda`, `eaf2d99`);
  - sessions (`a3302f5`, `7c14acf`);
  - UI (`c4de3e3`, `c959a2f`, `68269c6`).
- **Merge wiring.**
  - The first account's sign-up transaction calls `sessions::adopt_orphan_sessions`. A test fails
    without that call (checked by removing it).
  - `auth.rs` from the accounts branch replaced the sessions branch's stand-in.
  - The bindings were regenerated, and the UI typechecked against them unchanged.
- **Live check** on a copy of `data/director.db` in a scratch data dir, with the free model:
  - First-run setup.
  - Migration 4 and adoption: the earlier conversation, with its real costs, belonged to the new
    account.
  - The draft composer floated, then docked after the first message.
  - A disabled `create_project` was refused by the model.
  - Re-enabling it took effect, and so did a model change, by the next reply.
  - Context totals matched the reported tokens and the turn costs.
  - Theme and chat width survived a reload.
  - Both sidebars expanded and collapsed, at desktop and phone widths.
  - Sign-out, a wrong password (the generic error), then sign-in.
  - A 401 without a cookie, a 403 for a cross-origin POST, and the CSP header. No CSP violations
    in the console.
  - Sign-in through Vite's proxy, which is what `pnpm desktop` uses.
- **Fixes from the live check:**
  - `c40ae52`: the shell reloads on every navigation, so the project list stays current.
  - `d0cd2a0`: Send stays visible on a narrow bottom bar.
  - `5e85487`: `GET /api/sessions/defaults`, so a new chat names its model.
- **Not run:**
  - the packaged desktop app's hand-off from the connecting page (no installer was built);
  - the desktop dev window itself;
  - any paid model.

### Deviations from the plan

- **Accounts.**
  - A `Caller` extension carries the current login to public handlers.
  - Unknown `/api` paths answer 401 when signed out, because the auth check covers everything that
    isn't explicitly public.
  - The cookie is re-issued whenever a login's expiry is extended.
  - A semaphore caps concurrent Argon2 hashes at 4.
  - The password throttle also covers "current password" on a password change.
  - `router()` returns `io::Result`, because a missing `index.html` is now an error.
  - Argon2 and blake2 build at `opt-level = 3` in dev, since an unoptimized hash takes seconds.
- **Sessions.**
  - The session code lives in a new `sessions.rs`.
  - The system prompt's tool list is built from the enabled tools' full descriptions.
  - Request bodies reject unknown fields (422).
  - An empty database gets no "Earlier conversation".
  - A title cut at 80 characters gets "…", so it can be 81 characters long.
- **UI.**
  - The top bar is the page's `<h1>`.
  - Each sidebar's collapse button sits at the outer screen edge.
  - The left sidebar is open by default on desktop; the right is closed.
  - Sign-up has a confirm-password field.
