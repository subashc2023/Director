# Storage limits

Status: approved 2026-11-20 ("begin on storage limits", with the first pick of each open
question); built and checked end to end, merged into direct-providers (c33f4a8), pushed, and
deployed 2026-11-20 07:42 UTC as director-0.1.0-c33f4a8b45 (schema 53 → 55). Migration 55
(indexes, found while building) kept. Its Usage fixes and deleted pages' purge deployed 08:15 UTC
as director-0.1.0-c413242976. Progress at the end.

## Goal

Bound what one account can make the server store, so the disk an operator needs grows with the
number of accounts they let in, and nobody fills a shared box by accident or on purpose:

- **Chats.** Each account's chats (every entry and review, its hires' included) count against one
  limit. At the limit, nothing new starts until the account deletes something.
- **The wiki.** Each org's wiki (all its teams' pages and their history) counts against one limit.
  At the limit, writes are refused until someone deletes pages with their history.
- **Shape.** An account owns at most a few orgs, and an org has at most a few dozen teams, so the
  wiki limit per org bounds an account's wiki too.
- **Seen before it bites.** Settings → Usage shows what each part holds against its limit and the
  biggest chats, with Delete. From 80% the app says so.

The server's owner (the first account) is measured but never limited: it is their disk.

## What's there now

Checked in the code:

- **Nothing counts bytes.** There is no quota, size column or `dbstat` use anywhere in
  `crates/directord`.
- **Chats only grow.** "Entries are never deleted" (`chat/messages.rs:111`): edits and retries add
  branches, compaction adds a summary and a fresh system entry and removes nothing (recall reads
  the rest), and a chat's entries go only with the chat (`sessions::delete`, `sessions.rs:1032`, by
  `ON DELETE CASCADE`), or with the account (`delete_account`, `auth.rs:1043`).
  - **Compaction since the draft** (cheap compaction, migration 52): still one `compaction` entry
    (the summary, with its file lists) and one fresh `system` entry. Its extra model calls
    (summaries in parts, the fast tier) store nothing; only their cost is counted.
  - **A system entry holds its prompt twice:** `text`, and `context_json` (the instruction
    texts, wiki index, note texts, the account's machines text, the frozen tool specs and, since
    prompt layers, `breaks`). One is written at every chat start, every hire and every
    compaction, so it is the biggest fixed cost per chat. `E(r)` below counts both columns.
- **Each entry is bounded, a turn hardly.**
  - A user message is at most 20,000 characters (`chat.rs:174`). So is a tool result
    (`director-machine/src/lib.rs:47`; `harness.rs:17` for a CLI's; `web.rs:34` for a page), a
    report (`agents.rs:26`) and a brief (`tools.rs:288`).
  - A reply is bounded by the reply limit, and only the stream cap (64 MB,
    `chat_completions.rs:46`) past that.
  - A turn is up to 200 model calls with 64 tool calls each (`chat.rs:134-140`, `:163`). That is
    up to 200 × 64 × 20,000 = 256 million characters of tool results in one turn.
  - Agents start turns without the user up to the account's unattended limit (100 by default,
    10 to 10,000). With a free model (a machine's, Ollama, a subscription harness), nothing else
    stops them.
- **The wiki is bounded per page, not per team.**
  - A page holds at most 64,000 characters and keeps its newest 200 revisions (`wiki.rs:25-29`,
    trimmed at `:309-312`). The page's current text is stored twice: in `wiki_pages.text` and in
    its newest revision.
  - At most 2,000 pages a team, but "deleted ones not counted" (`wiki.rs:26`, the check at
    `:281` counts `text IS NOT NULL`). A deleted page keeps its history. So deleting and writing
    new pages grows a team's wiki without bound.
  - Live pages alone: 2,000 × 200 × 64,000 characters is 25.6 GB of ASCII text per team, and
    four times that in 4-byte characters.
  - The Director's notes are wiki pages under `notes/` in the account's personal team, at most
    6,000 characters each (`notes.rs:22`), written through `wiki::write` (`notes.rs:218`).
  - The Prompt tab (prompt layers) edits notes and agent-type pages, and "Customize" copies a
    built-in type to a team page, all through the same page routes. No new write path.
- **Orgs and teams are free to make.** `create_org` (`orgs.rs:262`) and `create_team`
  (`orgs.rs:405`) check names only. The one count cap in `orgs.rs` is 100 unused invites per org
  (`orgs.rs:32`). An invite can't make an owner (`create_invite`), only `set_role` can
  (`orgs.rs:340`).
- **Sign-up is invite-only by default** (`DIRECTOR_SIGNUP=closed`), so the operator already
  controls how many accounts exist. What's missing is a bound per account.
- **Precedents to follow:**
  - Triggers keep derived state in the schema already: `chat_entries_become_head` moves a
    chat's head on every insert (`db.rs`, migration 24).
  - Limits from the environment are parsed in `main.rs` (`DIRECTOR_MAX_TURNS`, `max_turns`,
    `main.rs:607-624`) and listed in README.md's table and `deploy/env.example`.
  - A budget that runs short ends the turn at the next model call with a notice
    (`turn_call.rs`, `reserve`), between steps, where nothing is marked running.
  - Count caps answer 400 with what to do (`orgs.rs:564`, the wiki's page cap at `wiki.rs:285`).
  - The `load` line counts 5xx answers (`load.rs:70`), so a refusal that is the client's to fix
    must be a 4xx.
- **The schema is at 53 migrations** (`db.rs`; the last adds `machines.about`). This plan adds
  54. Changed since the draft: migrations 51 to 53 landed (compaction warnings, cheap
  compaction, machine About). They add only small settings columns and `context_note_tokens`
  (an integer on tool results), so nothing new counts and no counted column changed.

## Assumptions

- **Bytes of stored text are the measure.** The disk also holds row headers, indexes, free pages
  and the WAL. A fixed overhead per row stands in for the rest (below), and step 1 checks the
  ratio against `dbstat` on a QA database. Disk use stays above what's counted. The operator
  sizes the disk with a margin.
- **Deleting frees quota at once, not disk.** SQLite reuses freed pages for new rows. The file
  shrinks only with `VACUUM`, which this plan doesn't run (Not in this plan).
- **The server's owner is exempt:** their account's chats and their personal org's wiki are
  counted and shown, never refused, and the count caps don't apply to them. Orgs they make for
  others follow the limits like anyone's.
- **No real data was read for this draft.** The size estimates below come from the caps in the
  code, not from production.

## Options and picks

### 1. What counts, and against whom

- **A. One limit per account for everything.** Wiki bytes would have to belong to an account:
  the revision's author, or whoever wrote the page last. A teammate's edits would then fill your
  quota, an author's revisions would be orphaned when they leave, and an agent's revision loses
  its author when its chat is deleted (`ON DELETE SET NULL`).
- **B. Chats per account, the wiki per team.** Each team's wiki is easy to show and to check. But
  an org with 20 teams then holds 20 limits, and the bound per account multiplies by every team
  it can make.
- **C. Chats per account, the wiki per org, with caps on orgs owned and teams per org (my
  pick).**
  - A chat is private to its account and never changes account, so its bytes are that
    account's, its hires' included.
  - A wiki belongs to the org's teams together. The org's limit is shared by its teams.
  - Every org has an owner, and an account owns at most 5. So the bound per account is the chat
    limit plus 6 wiki limits (its personal org and 5 more).

### 2. How it is counted

- **A. Recount on demand** (`SUM(length(...))` over an account's entries before each turn). It
  takes about a microsecond per entry. An account with a million entries would hold the one
  database connection for about a second at every check.
- **B. A periodic recount** (nightly, or `dbstat`). Enforcement would lag by a day, and the scan
  holds the one connection for as long as the database takes to read. `dbstat` counts pages per
  table, not per tenant.
- **C. Counters kept by Rust code at each write path.** There are about ten such paths
  (`chat_store`'s inserts, reviews, repair, compaction, the queue's delivery, `wiki::write` and
  its trim, purges and the cascades of every delete). Missing one makes the counter drift
  silently. That is exactly the kind of bug this plan must not have.
- **D. Counters kept by triggers, in the same transaction as every write (my pick).**
  - SQLite runs a trigger inside the statement that fired it, for every write path, cascades
    included. That rules out a missed path and needs no dual write.
  - The counts roll up in two levels so the order of a cascade doesn't matter:
    - entries and reviews add to their chat's `chat_sessions.stored_bytes`, which adds to
      `users.chat_bytes`;
    - revisions add to their page's `wiki_pages.revision_bytes`, and the page adds its own text
      plus that to `teams.wiki_bytes`.
  - **Why the order doesn't matter.** I checked SQLite in a scratch script (Python's SQLite
    3.50.4; the bundled build is 3.54.1): during `ON DELETE CASCADE`, a child row's `AFTER
    DELETE` trigger fires after its parent row is gone.
    - So deleting a chat subtracts the chat's whole `stored_bytes` from its account in the
      chat's own trigger, and the entries' triggers change nothing.
    - If the order were the other way round, the entries would first lower the chat's count,
      which lowers the account's, and the chat would then subtract what's left. The total is
      right either way.
    - The same holds for a page and its revisions, and for a team or an account deleted whole.
  - **The check is one read.** An account's chats are one `users` row, and an org's wiki is the
    sum of its teams' rows (20 at most).
  - **The cost** is one or two primary-key updates per insert. At phase E's 256 turns, the
    database served 580 calls a second in all (`plans/managed-deployment.md`); entry inserts are
    a fraction of those. Step 1 measures inserts and a cascade delete before and after.
  - **The invalidation rule** (the counters are a cache of a sum): every insert, delete, or
    update of a counted column, in each counted table, adjusts them in the same statement. Tests
    compare them with a recount after every write path.

### 3. What a row counts

- **An entry:** its text, tool calls, native content (`reasoning_details`), thinking and context
  JSON, in UTF-8 bytes (`octet_length`), plus 200 bytes for the row and its three indexes.
- **A review:** its arguments, summary and reason, plus 200 bytes.
- **A wiki page or revision:** its text, plus 100 bytes.
- **Not counted:** queued messages (each at most 20,000 characters, and moved into entries by the
  next turn), timers, jobs, `tool_spend` and `deleted_spend` rows, logins and machines' MCP lists
  (at most 1.5 MB per machine, `director-machine/src/mcp_servers.rs:43`). Each is small or
  bounded; see Not in this plan. A machine's About line (`machines.about`, at most 500
  characters, migration 53) is small and bounded too.
- **The 200 and 100 are estimates.** Step 1 compares the counters with `dbstat` (pages × page
  size) on a QA database after a scripted chat, and sets each so the counter is within 25% of
  `dbstat`. That is free and needs no real data.

### 4. At the limit

**Chats.** Once an account's chats hold its limit or more:

- **What the user starts is refused with a 409**, before anything is stored: a new chat, a
  message (a queued one too), an edit or retry, an Allow, Run anyway, and compacting by hand.
  - The check sits in `check_ready` (`chat/settings.rs:20`), which send, Allow, run anyway and
    compact already pass (Deny returns before it, `chat/messages.rs:178`), and in `create`.
    `send` queues a message before it calls `check_ready`, so there the storage check runs first,
    on its own.
  - The text: "Your chats hold 2.0 GB, this server's limit for an account. Delete some in
    Settings → Usage."
  - Deny, Stop, archive, delete, export and reading always work.
  - Why 409 and not 507: the `load` line counts 5xx, and this is the account's to fix.
- **A running turn stops at its next model call**, compaction's included. The check goes next to
  the budget's hold (`turn_call.rs`, `reserve`): the turn ends with a notice, between steps, after
  the step's tool results are stored. No call is left marked running, so decision 8's "exactly
  once, or said to be unknown" holds.
  - Changed since the draft: `reserve` now has four callers, the turn's own call (`turn.rs:357`)
    and a compaction's summary calls (`turn_call.rs:396` in `summarize_cached`, `:609` and `:683`
    in `summarize_transcript`). The pick holds: the storage check goes at the top of
    `reserve`, before its early return for a chat with no budget, so all four stop. A
    compaction's `Compacted::Refused(why)` and the turn's `notice` already end the turn with
    the text.
  - The notice: "Stopped: your chats hold 2.0 GB, this server's limit for an account. Delete
    chats in Settings → Usage, then send a message to go on."
  - A harness worker (Codex, Claude Code) is checked before its CLI starts (`drive_turn`,
    `chat/harness_turn.rs:49`, which doesn't pass through `reserve`). A CLI run already under way
    finishes, and the next one is refused.
- **Agents' turns stop the same way.** A report, timer or job end that wakes a chat starts a turn
  that ends at its first call with that notice. Its report then goes up the tree, and the tree
  winds down in one short turn per agent.
  - **Rejected: a `storage` pause.** `chat_sessions.paused` has a CHECK listing three reasons
    (migration 31). Adding a fourth means rebuilding `chat_sessions`, which has four triggers of
    its own and is referenced by most other tables. A pause would also strand hires until each got
    a message of its own.
  - **Rejected: holding agents' messages queued without starting.** That strands them the same
    way, with no notice to say why.
- **The overshoot is one step per running turn:** at most 64 tool results of 20,000 characters
  plus one reply, about 1.3 MB of ASCII (5 MB worst). At most 16 turns run at once server-wide, so
  an account passes its limit by at most about 80 MB, and only while it holds the server's every
  slot.

**The wiki.** `wiki::write` is the one path every write takes: people's routes (`put_page` and
`delete_page`, `wiki.rs:516` and `:544`), the wiki tools (`wiki::run`, `wiki.rs:658`, whose
write, edit and delete reach it at `:735`, `:757` and `:773`) and the notes tools
(`notes.rs:218`). Changed since the draft: the draft cited `chat/tool_calls.rs:1385` for the
tools; that line is a test.

- A write that adds text is refused when the org's wiki plus twice the new text (the page's copy
  and its revision) would pass the limit.
  - Its error follows the page cap's precedent (`Refused::Invalid`, a 400 to a person, an error
    result to a model): "This organization's wiki holds 128 MB, its limit. Delete pages with
    their history in the Wiki page to make room."
  - A delete (no text) always goes through.
- **A delete frees nothing today,** since history stays. So managers get **Delete with
  history**:
  - `DELETE /api/teams/:id/wiki/page?path=&revision=&purge=true` removes the page and every
    revision in one transaction, for the team's managers (its org's owners and admins; a
    personal team's owner).
  - It is not offered to models: `wiki_delete` keeps history, as now.

**Orgs and teams** (constants, not settings):

- **An account owns at most 5 orgs besides its personal one** (`MAX_OWNED_ORGS`). `create_org`
  and `set_role` to owner check it: "You own 5 organizations, the most an account may. Delete one
  first."
- **An org has at most 20 teams** (`MAX_TEAMS`). `create_team` checks it.
- Both answer 400, as the invite cap does.
- **What exists stays.** An org already over a cap is kept and can't grow.

### 5. The limits and where they are set

| What | Default | Set by |
|---|---|---|
| Chats per account | 2 GB | `DIRECTOR_CHAT_STORAGE_MB` (decimal MB, at least 10) |
| Wiki per org | 128 MB | `DIRECTOR_WIKI_STORAGE_MB` (decimal MB, at least 1) |
| Orgs an account owns | 5 | constant |
| Teams per org | 20 | constant |

- **Environment variables, like `DIRECTOR_MAX_TURNS`.** They are read at startup and printed in
  the startup log. An empty value means the default. *Rejected: Settings for the server's owner*,
  which would be a new kind of setting (the server's, not an account's) with a table and a route
  of its own.
- **Why these defaults** (my estimate, no real data):
  - A busy coding turn stores about 1 to 5 MB: tens of steps at 10 to 25 KB each, more with
    hires.
  - A heavy user then writes about 1 to 1.5 GB a month. 2 GB is a month or two of heavy use,
    with a warning at 1.6 GB.
  - 128 MB of wiki holds over 10,000 revisions of a typical 5 to 10 KB page.
  - The bound per account is 2 GB + 6 × 128 MB ≈ 2.8 GB. Twenty accounts are about 56 GB of
    counted text.
- **With your OK, step 1 also runs the backfill on a copy of the nightly snapshot on TOWER.**
  That gives the real figure per account and how long the migration takes. It reads real data,
  so it waits for your approval and is reported in numbers only.

### 6. Warning before the limit

- **From 80%,** the account menu (bottom left) shows "Storage 82%", linking to Settings → Usage.
  It comes from `AuthState`, which the app reads at every load, so it updates on the next load.
  *Rejected:* a field in every send's reply, or a request on every turn's end.
- **At the limit,** the 409's text shows in the composer, and the notice in the transcript.
- **Settings → Usage gets a Storage section** (`GET /api/me/storage`):
  - your chats against your limit, as a bar;
  - your 20 biggest chats, each with its hires' bytes, with Delete (confirmed);
  - each org you're in, its wiki against its limit, and its teams.
- **Settings → Accounts** (the server's owner) shows each account's chat storage.

### 7. Retention

- **Out of this plan (my pick).** That covers deleting archived chats after N days, trimming
  revisions to fewer than 200 or by bytes, and `VACUUM`. Limits with Delete are the floor; how
  long to keep things is a product decision of its own.
- Compaction keeps every entry for recall, so it frees nothing, and this plan doesn't change
  that.

## Interfaces

### Database (migration 54)

Adds columns and triggers, then fills the counts from what's stored, in the migrations'
transaction. The byte expressions are written out in full in the migration; here `E(r)` is an
entry's, `R(r)` a review's and `W(text)` a wiki row's:

```text
E(r) = 200 + Σ COALESCE(octet_length(c), 0) for c in r.text, r.tool_calls,
             r.reasoning_details, r.thinking, r.context_json
R(r) = 200 + COALESCE(octet_length(r.arguments), 0) + COALESCE(octet_length(r.summary), 0)
           + COALESCE(octet_length(r.reason), 0)
W(t) = 100 + COALESCE(octet_length(t), 0)
```

```sql
ALTER TABLE chat_sessions ADD COLUMN stored_bytes INTEGER NOT NULL DEFAULT 0
    CHECK (stored_bytes >= 0);
ALTER TABLE users ADD COLUMN chat_bytes INTEGER NOT NULL DEFAULT 0 CHECK (chat_bytes >= 0);
ALTER TABLE wiki_pages ADD COLUMN revision_bytes INTEGER NOT NULL DEFAULT 0
    CHECK (revision_bytes >= 0);
ALTER TABLE teams ADD COLUMN wiki_bytes INTEGER NOT NULL DEFAULT 0 CHECK (wiki_bytes >= 0);

-- Entries and reviews into their chat: AFTER INSERT (+), AFTER DELETE (−) and AFTER UPDATE OF
-- the counted columns (+ new − old), six triggers, e.g.
CREATE TRIGGER chat_entries_stored_insert AFTER INSERT ON chat_entries
BEGIN
    UPDATE chat_sessions SET stored_bytes = stored_bytes + E(NEW) WHERE id = NEW.session_id;
END;
-- A chat into its account.
CREATE TRIGGER chat_sessions_stored_change AFTER UPDATE OF stored_bytes ON chat_sessions
    WHEN OLD.user_id IS NEW.user_id
BEGIN
    UPDATE users SET chat_bytes = chat_bytes + NEW.stored_bytes - OLD.stored_bytes
        WHERE id = NEW.user_id;
END;
CREATE TRIGGER chat_sessions_stored_moved AFTER UPDATE OF user_id ON chat_sessions
    WHEN OLD.user_id IS NOT NEW.user_id   -- adopt_unclaimed gives a chat an account
BEGIN
    UPDATE users SET chat_bytes = chat_bytes - OLD.stored_bytes WHERE id = OLD.user_id;
    UPDATE users SET chat_bytes = chat_bytes + NEW.stored_bytes WHERE id = NEW.user_id;
END;
CREATE TRIGGER chat_sessions_stored_delete AFTER DELETE ON chat_sessions
BEGIN
    UPDATE users SET chat_bytes = chat_bytes - OLD.stored_bytes WHERE id = OLD.user_id;
END;
-- Revisions into their page (insert, delete), and a page into its team: AFTER INSERT,
-- AFTER UPDATE OF text, revision_bytes, AFTER DELETE, with
-- (W(NEW.text) + NEW.revision_bytes) − (W(OLD.text) + OLD.revision_bytes).
-- Backfill: stored_bytes and revision_bytes from their rows, then chat_bytes and wiki_bytes
-- from those.
```

The comment above the migration says why there are two levels: so a cascade's order doesn't
matter.

### `storage.rs` (new)

```rust
/// The limits the server's owner set, in bytes (`DIRECTOR_CHAT_STORAGE_MB`,
/// `DIRECTOR_WIKI_STORAGE_MB`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits { pub chats: u64, pub wiki: u64 }

impl Limits {
    pub const DEFAULT: Limits = Limits { chats: 2_000_000_000, wiki: 128_000_000 };
    /// Parses the two variables as set (empty: the default); the error names the variable.
    pub fn parse(chats_mb: &str, wiki_mb: &str) -> Result<Limits, String>;
}

/// What part of a limit is used. `limit` is `None` for the server's owner.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, TS)]
pub struct Use { pub bytes: u64, pub limit: Option<u64> }

/// How full a `Use` is: under 80%, from 80%, or at the limit or past it. Pure.
pub enum Room { Fits, Near, Full }
pub fn room(used: Use) -> Room;

/// The chats of `user`'s account against `limits`. One read.
pub fn chats(conn: &Connection, limits: Limits, user: UserId) -> rusqlite::Result<Use>;
/// The same, for the account session `session` belongs to: the per-call check.
pub fn chats_of(conn: &Connection, limits: Limits, session: i64) -> rusqlite::Result<Use>;
/// The wiki of `team`'s org against `limits`: the sum of its teams' bytes.
pub fn wiki_of(conn: &Connection, limits: Limits, team: i64) -> rusqlite::Result<Use>;
/// "2.0 GB" for people and notices, in decimal units.
pub fn size(bytes: u64) -> String;
```

- `Chat` holds the `Limits` (passed in `main.rs`, as `max_turns` is).
- `wiki::write` gains `limits: Limits` and checks `wiki_of`. Its callers pass the limits on: the
  wiki routes, whose state becomes `{ db, limits }`, the wiki tools and the notes tools (and the
  tests that write pages).
- `SessionError::StorageFull(String)` maps to 409.

### API (bindings by `cargo test`)

- **`GET /api/me/storage`** returns `Storage`:

  ```rust
  pub struct Storage {
      /// The account's chats, hires' included.
      pub chats: Use,
      /// The 20 chats holding the most, each with its hires' bytes, biggest first.
      pub biggest: Vec<ChatSize>,
      /// Each org the account is in, personal first.
      pub wikis: Vec<OrgWiki>,
  }
  pub struct ChatSize { pub session_id: i64, pub title: String, pub bytes: u64,
                        pub updated_at: String, pub archived: bool }
  pub struct OrgWiki { pub org_id: i64, pub name: String, pub wiki: Use,
                       pub teams: Vec<TeamWiki> }
  pub struct TeamWiki { pub team_id: i64, pub name: String, pub bytes: u64 }
  ```

  `biggest` is one recursive query over the account's chats (`chat_sessions_by_parent`), run
  only when Usage opens.
- **`AuthState.storage: Option<Use>`:** the signed-in account's chats, `None` when signed out.
- **`GET /api/accounts`** returns `Account { user: User, chat_bytes: u64 }` rows in place of
  `User`s. Only Settings → Accounts reads it.
- **`DELETE /api/teams/:id/wiki/page`** takes `purge=true` (managers only, else 403).
- No new route skips a check: `/me/storage` is the caller's own, the purge checks the team's
  managers next to the route, and `/accounts` keeps `require_server_owner`.

### Web

- **Settings → Usage:** a Storage section above Team spend, as in 6.
- **The account menu:** the "Storage 82%" line and its link.
- **Settings → Accounts:** a Storage column.
- **The Wiki page's menu:** "Delete with history", confirmed, for managers.

## Tests and the end-to-end check

- **The counters (`storage.rs`, step 1):**
  - A test-only `recount(conn)` computes every counter from the rows with its own SQL, and
    `assert_counted(conn)` compares.
  - It runs after each write path: each kind of entry (`insert_user`, notice, system, context,
    assistant, tool result, compaction), a review, a queued message's delivery, an edit's branch,
    a chat deleted with hires, an account deleted, `adopt_unclaimed`, a wiki write, the
    revision trim (201 writes), a delete, a purge, a team deleted and an org deleted.
  - **A property test with a fixed seed** runs 2,000 random steps over those same functions
    (no new dependency, a small LCG), with `assert_counted` after each step.
  - Multi-byte text (`é`, emoji) counts its UTF-8 bytes.
  - **Migration 54** on a database at 53 with chats, reviews and wiki pages: the backfill
    equals `recount`. Its fixture includes a `system` entry with `breaks` and tool specs, and
    a compaction's pair of entries.
  - **Each check is shown to fail:** with one trigger dropped, its path's assertion goes red.
- **Chats at the limit (step 2),** with a tiny limit:
  - send, a new chat, an edit, an Allow, Run anyway and compact each get 409 and store
    nothing;
  - a queued send while a turn runs gets 409;
  - a running turn stops before its next call with the notice, its step's results stored and
    nothing left running, for the turn's own call and for a compaction's summary call (cached
    and fast tier), with no budget set on the chat;
  - a woken agent's turn stops at its first call, and its report reaches its hirer;
  - a harness turn is refused before its CLI starts;
  - Deny, Stop, delete and export still work;
  - deleting a chat lets the next send through;
  - the server's owner is never refused.
- **The wiki (step 3):**
  - a write that would pass the org's limit is refused, for a person (400) and a model (an
    error result), and a delete goes through;
  - a purge frees what the page held, by managers only (403 otherwise);
  - two teams of one org share the limit;
  - the owner's personal org is never refused.
- **Caps (step 4):**
  - the 6th org and the 21st team are refused;
  - making someone owner of a 6th org is refused;
  - an existing org over a cap keeps working and can't grow;
  - the owner is exempt.
- **`Limits::parse`:** empty, the minimums, bad numbers and overflow.
- **End to end, free** (a QA daemon on 127.0.0.1:7798, a fresh data folder, paid keys out of its
  environment, and a scripted fake model as `DIRECTOR_OLLAMA_URL` that streams large replies and
  tool calls):
  1. With `DIRECTOR_CHAT_STORAGE_MB=10`, a chat runs until the notice stops it mid-turn.
     Usage shows the bar near 100% and the chat at the top.
  2. A send gets the 409 text in the composer. Deleting the chat from Usage lets the next send
     through.
  3. The account menu shows "Storage 8x%" after a reload, past 80%.
  4. With `DIRECTOR_WIKI_STORAGE_MB=1`, wiki writes are refused at the limit, and a purge makes
     room.
  5. The org and team caps refuse the 6th and 21st, as the owner and as a second account.
  6. After a restart, every counter equals a recount, read by a scratch script with `sqlite3`.
  7. Screenshots of Usage, the account menu and the 409, in both themes.

## Steps

Each step leaves `pnpm check` green and is about 200 lines with its tests.

1. **Counting (structural; nothing is refused).**
   - Migration 54 and `storage.rs`'s reads, with the recount tests and the property test.
   - Measure, recorded here: an entry insert's time and a 50,000-entry chat's delete before and
     after, and the counters against `dbstat` on a QA database (setting the 200 and 100).
   - With your OK, the backfill on a snapshot copy on TOWER (numbers only).
2. **Chats at the limit:** `Limits` from the environment, `SessionError::StorageFull`, the
   check in `check_ready` and `create`, the per-call stop and the harness check.
3. **The wiki at the limit:** `wiki::write`'s check and the purge route.
4. **Org and team caps.**
5. **API:** `/me/storage`, `AuthState.storage` and the `Account` rows, with their bindings.
6. **Web:** the Usage section, the account menu line, the Accounts column and the purge item.
7. **Docs:**
   - ARCHITECTURE.md: Storage under Accounts, orgs, teams, keys;
   - README.md's table, `deploy/env.example` and `docs/hosting.md` (sizing the disk);
   - the manual's `limits.md`, which tells agents why a turn stopped.
8. **The end-to-end check,** recorded here.

## Risks, rollback, what you'll see

- **The migration reads every entry once,** at startup, before the server serves. Requests wait
  in systemd's socket meanwhile. I'd guess about 5 to 20 s per GB of database. Step 1's snapshot
  run gives the real figure before the deploy.
- **Triggers add work to every write.** Step 1 measures it. If an insert slows by more than 10%,
  I'll stop and report before going on.
- **A counter bug fails loudly.** The `CHECK (… >= 0)` columns abort a statement that would take
  a counter below zero. That can block a delete, which is the worst place for it. The recount
  tests and the property test are the guard; a repair is one recount `UPDATE`.
- **Text in non-ASCII scripts** counts up to four bytes a character, so the same pages fill a
  limit sooner. That is the real disk cost.
- **A limit stops agents mid-task.** The notice says why and what to do, and the bar warns from
  80%.
- **Rollback.**
  - Each step is its own commits, which `git revert` cleanly.
  - Migration 54 only adds columns and triggers. An older build refuses schema 54, so going
    back after a deploy means restoring `upgrade.sh`'s pre-upgrade snapshot, as for every
    migration.
- **What you'll see:**
  - new refusals: 409 on sends at the limit, 400 on wiki writes and on the caps;
  - a notice that stops turns;
  - new routes: `GET /api/me/storage` and the purge query;
  - changed types: `AuthState.storage`, and `GET /api/accounts` returns `Account` rows;
  - two environment variables;
  - the Storage section, the account menu line, the Accounts column and the purge item.
- **No new dependencies.**

## Open questions (my pick first)

1. **Defaults.** 2 GB of chats per account and 128 MB of wiki per org, or other numbers. Do you
   know the box's free disk, and how many accounts you expect?
2. **The owner's exemption.** Only your own account and personal org, or every org you own as
   well.
3. **Who purges a page's history.** The team's managers, or any member.
4. **Retention.** A plan of its own later, or a first rule here (say, archived chats older than
   90 days).
5. **The snapshot measurement in step 1.** Run it (it reads a copy of real data on TOWER), or
   rely on the QA estimates.

## Not in this plan

- **Retention and `VACUUM`** (section 7).
- **Caps on machines per account.** Each machine's MCP list is at most 1.5 MB; it is worth a cap
  only if accounts start joining many.
- **Counting queued messages, logins and the other small tables.**
- **A `storage` pause reason**, which would need `chat_sessions` rebuilt.
- **Related follow-ups, not steps here:**
  - running `web_fetch` on the chat's machine when it has one, so tenants' fetches leave from
    their own address;
  - pushing a session's changes to its events stream instead of the 1 s and 5 s reads
    (`chat.rs:184`, `:195`);
  - purging a page that's already deleted from the UI: the purge route takes one, but a deleted
    page 404s in the wiki, so a manager can't reach its history. Agents' `wiki_delete` leaves
    pages like that. A list of deleted pages with history, for managers, would do it. Done
    2026-11-20 and deployed as director-0.1.0-c413242976 (Progress, "After the deploy").

## Progress

Approved 2026-11-20 with the first pick of each open question: 2 GB of chats per account and
128 MB of wiki per org; only the owner's own account and personal org are exempt; a team's
managers purge; retention is a plan of its own; the snapshot measurement runs.

**Step 1, counting (migration 54).** Built as planned, with three changes found while testing:

- No insert trigger on `chat_sessions`: a new chat can't start with a count.
- `users_stored_insert`: an account that signs up with the id of one deleted by hand takes on the
  chats it left (`teams::adopt_unclaimed` already adopts them); without it, deleting one would
  take its count below 0 and the CHECK would refuse the delete.
- The update triggers subtract from the old parent row and add to the new one, so a row moved to
  another chat, page or team (by hand) moves its count too.
- `storage.rs`'s reads came with step 2 rather than step 1, since nothing outside tests read them
  before (and the crate allows no dead code).

Tests: `every_counter_equals_a_recount_after_every_write` (every write path, the cascades, and the
changes only a repair by hand makes), 2,000 random steps with a fixed seed, UTF-8 bytes, and
`each_trigger_is_what_keeps_its_counter`: with each of the 16 triggers dropped in turn, some path's
recount or CHECK fails. Migration 54's backfill equals a recount on a database at 53.

Measured (release build, this PC, WAL with `synchronous` FULL):

| What | 53 | 54 |
|---|---|---|
| An entry insert in one transaction (3 KB text) | 120-140 µs | 168-178 µs |
| An entry insert committed on its own, as turns write | 750-780 µs | 790-820 µs (+5%) |
| Counted ÷ `dbstat`, a scripted chat (12,420 rows) | | 1.01 (181 bytes a row beyond its text) |
| Counted ÷ `dbstat`, a scripted wiki (2,200 rows) | | 0.99 (166 bytes a row beyond its text) |
| Counted ÷ `dbstat`, 20,000 two-word messages | | 1.93 (the 200 over-counts tiny rows) |

The plan's bar was an insert 10% slower: the committed insert is 5%. Folding the bytes into the
existing head trigger (one update of the chat per insert, not two) measured within the noise, so
the triggers stay as planned. The 200 and 100 stay: both mixes are within 2% of `dbstat`.

The snapshot (19 Nov 10:00 UTC, schema 49, a copy on TOWER): migration 54 took 5.5 ms over 227
entries; one account's chats hold 444 KB; two teams' wikis 14 KB and 0.

**Found: deleting a chat was quadratic, before this plan (migration 55, kept).** Each
row a delete removes makes SQLite look for rows referring to it, and with no index led by the
referring column, that is a scan of the table per row. Deleting a chat took 1 s at 1,000 entries,
6 s at 2,000 and 94-107 s at 8,000, at schema 53 as at 54, holding the one connection, so the
whole server waited. Its entries refer to each other (`parent_id`, `first_kept_id`, and
`chat_sessions.head_id`), and each chat, review and entry removed also scanned every account's
entries (`from_session_id`, `review_id`) and revisions. With indexes on the first three the 8,000
took 0.25 s. At this plan's 2 GB a chat can hold ~500,000 entries, so "delete chats to make room"
couldn't work without it. Migration 55 adds a partial index for each of the nine references
(non-NULL rows only), as its own commit; asked whether to keep it, you left it to me on
2026-11-20, and it stays, since deleting to make room needs it.
`every_reference_a_chats_delete_looks_up_has_an_index` fails if a reference to a row a chat's
delete removes has none.

**Step 2, chats at the limit.** As planned. `Use::full()` stands in for `Room`: the server only
needs "at the limit or past it"; the web works out 80% from the bytes. The texts are
`storage::chats_refused` (the 409) and `chats_stopped` (the notice), which name what the chats
hold and the limit. Tests (a second account, since the owner is exempt, with its own key): each
of send, edit, Allow, Run anyway, a new chat and compacting is a 409 with nothing stored; a send
while a turn runs isn't queued; Deny and export work; deleting a chat lets the next message
through; the turn's own next call, a compaction's summary call (from the cache and from the fast
tier) and a woken agent's first call stop with the notice and nothing left running, and the
agent's report wakes its hirer, which stops the same way; a harness worker's CLI never starts;
the owner is never refused.

**Step 3, the wiki at the limit.** As planned; the wiki's routes take `wiki::Wiki { db, limits }`,
the limits coming from `Chat::storage_limits`. A purge also removes a page already deleted (its
history is all it holds), from the page's newest revision. Tests: two teams of one org share the
limit; a person's write is a 400 and a model's an error result, with the same text; a delete goes
through and frees only the page's own copy; a member's purge is a 403, a stale one a 409, a
manager's frees the page and its history, and the counters still equal a recount; the owner's
own wiki is never refused.

**Step 4, org and team caps.** As planned, with the errors in the API's usual lower case: "you own
5 organizations, the most an account may; delete one first", "that account owns 5 organizations,
…" for `set_role`, and "this organization has 20 teams, the most it may have; delete one first".
Personal orgs don't count toward the 5. Test: the 6th org and a 6th ownership are refused, the
21st team is refused, an org already past 20 renames and deletes its teams but adds none, and the
server's owner makes orgs and teams past both.

**Step 5, the API.** As planned. `GET /api/me/storage` lists orgs personal first, then by name,
and each org's teams biggest first. The biggest chats count each top-level chat with its hires,
archived ones included and marked. `AuthState.storage` is the chats' `Use` (`limit: null` for the
server's owner). `GET /api/accounts` returns `Account` rows: the user's fields flattened, plus
`chat_bytes`. Tests: `storage_lists_the_biggest_chats_with_their_hires_and_each_orgs_wiki_personal_first`,
and the accounts test checks the three fields. Three tests that compare the whole `AuthState`
gained `"storage": null` (an agreed change of shape).

**Step 6, the web.** As planned, with two changes:

- The account menu doesn't get a second Usage item. From 80%, its Usage item itself reads
  "Usage  Storage 82%", in the danger colour, so there's no duplicate control.
- The wiki page's "Delete with history" is a button beside Delete, for the team's managers, since
  the page has a row of buttons rather than a menu.

Settings → Usage's Storage section shows your chats as a line ("8.4 MB of 10.0 MB · 84%") over
a bar that turns red from 80%, then the 20 biggest chats with Delete (asked first, naming the
agents that go with it, as the chat list's menu does), then each org's wiki, its teams listed
when it has more than one. The owner's lines read "· no limit", with no bar. Accounts gains a
Storage column. `app/storage.ts` holds the figures (`formatBytes` as the daemon's `size`,
`percentFull`, `useText`, `storageWarning`), with tests.

**Step 7, docs.**
- ARCHITECTURE: Storage under Accounts, orgs, teams, keys, and the storage check among the
  turn's hard limits.
- README's table and `deploy/env.example`: the two variables.
- `docs/hosting.md`: sizing the disk.
- The manual's `limits.md`: a Storage line telling agents why a turn stopped and that
  `wiki_delete` frees almost nothing. `wiki.md` points to it.

**Step 8, the end-to-end check.** Passed, free, on 2026-11-20: 58 checks.
- **Setup.** A QA daemon on 127.0.0.1:7798 with a fresh data folder, no keys, sign-up open,
  `DIRECTOR_CHAT_STORAGE_MB=10` and `DIRECTOR_WIKI_STORAGE_MB=1`. A scripted fake model serves
  replies of about 1 MB that each call `wiki_list`, so a turn goes on.
- **Bea, a second account** (the owner is exempt), gets the model through a QA director-machine.
  Headless Edge walks the UI, one browser per theme.

1. A chat of 8 steps leaves Bea's chats at 8.0 MB. The account menu's Usage item then reads
   "Storage 80%".
2. A second chat stops mid-turn with the notice as its last entry, nothing left running, at
   10,057,663 bytes. That is one step past the limit, as planned.
3. At the limit:
   - a send and a new chat are 409s and store nothing;
   - the composer shows the 409's text.
4. Usage shows "10.1 MB of 10.0 MB · 100%" in red, the chats biggest first, and Bea's personal
   wiki with its 1 MB limit. Delete in Usage removes the 8 MB chat. Usage reloads at 20%, the
   next message is answered, and the menu says nothing of storage.
5. The wiki:
   - eight 60,000-character pages fit, and the ninth is refused with a 400;
   - the editor shows the refusal;
   - "Delete with history" is offered to Bea as her team's manager, and removes the page and
     its history, freeing over 120 KB;
   - the next write fits.
6. Caps:
   - Bea's 6th org and her org's 21st team are refused;
   - the owner makes 6 orgs.
7. The owner is not limited:
   - a 12-step chat ran to 12 MB with no stop;
   - their own wiki took 9 full pages, past 1 MB;
   - Accounts shows each account's chats;
   - their Usage on a phone says "no limit".
8. After a restart, all 53 counters equal a recount from the rows.

Found while running it, all in the test harness and none in the app:
- **Black light pages.** Headless Edge sometimes paints a light-theme page black once that
  browser has rendered dark, though the app's tokens and `color-scheme` are light (confirmed with
  a probe). Each theme now runs in its own Edge, and Usage opens over the new-chat page. The light
  shot of the 409 on the 10 MB chat still came out black; its dark one is right.
- **Slow requests.** Some browser requests went out about 25 s late while the daemon was idle
  (database p99 10 ms), so the waits are 60 s. Not explained.
- **Long words.** A 60,000-character word with no spaces is slow for Edge to lay out, so the
  test pages use ordinary words. A probe shows the wiki page renders a 60,000-character page of
  words in about 125 ms.

**Deployed.** On "Merge and deploy" (2026-11-20): direct-providers fast-forwarded to c33f4a8
and pushed; `release-linux.ps1` built director-0.1.0-c33f4a8b45; `upgrade.sh` installed it at
07:42:04 UTC (snapshot `pre-upgrade-20261120T074204Z.db`), with the daemon down about 0.3 s on
the socket and both machines relinked within a second. On the box afterwards:
- schema 55, the log line "storage limits in bytes … chats=2000000000 wiki=128000000";
- all 31 counters (chats, the account, pages, teams) equal a read-only recount from the rows,
  and the nine partial indexes are there;
- the owner's chats hold 1.2 MB; Settings → Usage on director.subash.us shows them with no
  limit and the 13 chats biggest first. The Size column wraps "737.6 KB" onto two lines.

Machines need no update: director-machine didn't change. Rollback: `restore.sh` with that
snapshot and director-0.1.0-868a02ce87 (still in releases).

**After the deploy** (2026-11-20, asked as "purge the wiki page history, fix the size column's
wrap", and By model being the only table in Settings that scrolls sideways), built on branch
storage-ui (93e3bf5..c413242):
- Sizes never split from their unit: `formatBytes` joins them with a no-break space, which also
  covers Settings → Accounts' Size column.
- The ledger's tables: token counts as "52.96k" and "2.432M" (2 decimals of k, 3 of M and B, the
  exact count on hover), headings Input, Cached, Output, and under each Cached count the share of
  that row's input read from the cache. Measured on the live page, By model needed 759 px in a
  721 px panel, and the headings "Input tokens", "Cached tokens" and "Output tokens" (never
  wrapped) were what took it; with the data copied from the live ledger it now needs 597 px.
  `compactTokens` stays as it is for single figures, since it drops trailing zeros.
- Deleted pages: `GET /api/me/storage` lists each org's 20 biggest deleted pages to its owners
  and admins (`OrgWiki.deleted`: team, path, the deletion's revision, what a purge frees, when),
  and Settings → Usage shows them under the org's wiki with Delete history, which calls the
  existing purge route from that revision. The wiki-full message and the manual say where
  deleted pages' history goes. No new route, permission or schema.
- Checked: `pnpm check`; a server test (managers see them biggest first, a member none, a purge
  from the listed revision frees exactly the listed bytes); a free UI run on a QA server
  (scratchpad `storage-ui/qa.mjs`, 22 checks, light and dark), with no table scrolling sideways,
  no number wrapping, and a purge from the page freeing what its row said with every wiki counter
  equal to a recount.

**Deployed.** On "Go ahead and merge and deploy" (2026-11-20): direct-providers fast-forwarded to
c413242 and pushed; `release-linux.ps1` built director-0.1.0-c413242976; `upgrade.sh` installed
it at 08:15:52 UTC (snapshot `pre-upgrade-20261120T081552Z.db`), with both machines relinked
within two seconds. On director.subash.us afterwards, in Settings → Usage: every table fits its
721 px panel with none scrolling sideways and no number wrapping, By model reads "2.432M" over
"2.088M | 86%", and the Personal org lists its 3 deleted pages biggest first (3.3 KB, 3.0 KB,
520 bytes) with Delete history; none was purged. No schema change; machines need no update.
Rollback: `upgrade.sh /root/director-0.1.0-c33f4a8b45-linux-x86_64.tar.gz` (same schema).

Refreshed 2026-11-19 against 9e7a0aa (the draft was written before migrations 51 to 53):

- Migration number 51 is now 54 (schema 53 today), in the interfaces, tests, steps and rollback.
- The schema paragraph says what 51 to 53 add and that none changes a counted column.
- Line references moved by the new code: `sessions::delete` 1032, `delete_account` 1043,
  `MAX_USER_CHARS` 174, turn limits 134-140 and 163, revision trim 309-312, `notes.rs` 22 and
  218, `chat.rs` reads 184 and 195.
- The wiki tools run in `wiki::run`, not `tool_calls.rs:1385` (a test); route lines added.
- `reserve` has four callers now (compaction's three summary calls); the per-call stop goes at
  its top, ahead of the no-budget return. The pick holds.
- Compaction (cheap or not) stores one summary and one system entry, as before; noted, with the
  system entry's double storage of its prompt (`text` and `context_json`, now with `breaks` and
  the machines text).
- Not-counted list gains `machines.about`; tests gain a system entry with `breaks` and the
  compaction call stop.
- Checked and unchanged: the tables and columns the triggers use, `chat_sessions`' four
  triggers and the paused CHECK, the wiki caps, the org and team code, Usage and Accounts in
  Settings, `AuthState`, the limits' places in README, `deploy/env.example` and the docs.
