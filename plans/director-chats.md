# One Director, many chats

Status: approved 2026-11-17 with every pick (D at $5, the Director's tools, delete keeps spend,
five notes in the personal wiki). Built the same day, a054f69..a636f34, and checked end to end
(below). Pushed 2026-11-17 (through 1e7b04a) and deployed the same day as
`director-0.1.0-944a025c7f` (below).

## Goal

The Director is one agent with many chats. Every chat you start is a chat with it, and you may
start as many as you like. What makes it the same Director in each chat is what they share:

- the same prompt: its role, and its notes;
- the same tools and tool settings;
- the same knowledge base: the team wiki.

Nothing else carries over from one chat to another.

Also:
- No budget to type when you start a chat. Spending is still capped, automatically.
- You can star, archive and delete chats.
- The Director keeps a few notes across chats, like the files current agents keep: AGENTS.md,
  SOUL.md, USER.md, ENVIRONMENT.md and MEMORY.md.

## What's there now

- **One Director per account, as one chat.**
  - A chat with `role = 'foreman'` is the Director, and the unique index
    `chat_sessions_one_foreman` (migration 29) allows one per account. A second gets 409 "you
    have a Director already: chat {id}" (`chat.rs` `SessionError::HasForeman`,
    `sessions::make_foreman`).
  - Every other chat you start is a plain chat (`role` NULL). It has no Director prompt, no
    `agents` toolset and no budget.
- **New chat** (`conversation.tsx`) offers three kinds: Chat, Director ("Hires agents on a
  budget") and No memory (`history` and `wiki` hidden). Director needs a typed budget above $0;
  migration 29's CHECK ties a budget to a role.
- **Budgets** (`budget.rs`, `plans/foreman.md`) are lifetime caps on an agent's tree. Before each
  model call, the call's worst case is checked against what the tree has spent and holds. When it
  doesn't fit, the chat pauses (`paused: "budget"`) until you raise the budget in Config. A hire's
  budget can't exceed its hirer's (`chat/hiring.rs`), and only an agent with a budget may hire.
- **Tool settings are per chat**: `hidden_toolsets` and `tool_policies` on `chat_sessions`. A
  draft's Config sets them; a hire copies its hirer's, narrowed by its type.
- **No star, archive or delete.** The router has no such routes (`chat.rs` 3976-3991), and the
  list shows each Director tree, then the plain chats, newest first (`left-sidebar.tsx`).
- **A chat's deletion would take its spend with it.** A team's spend and the ledger are summed
  from `chat_entries` and `tool_reviews`, both `ON DELETE CASCADE`. `ledger.rs` says so: "A
  deleted chat's calls go with it, as from a team's spend."
- **The prompt** (`context.rs` `system_text`) is `BASE_PROMPT`, then the role, the environment,
  the folders' instruction files, the team wiki's index (cut at 8,000 characters), skills and
  agent types. It's frozen in the chat's system entry.
  - A later change, such as a new wiki index revision, reaches the model as a context entry with
    the next message (`change_text`).
  - A tool turned on that the frozen list lacks writes a fresh system entry.
- **The team wiki** (`wiki.rs`, migration 39) stores pages per team, with revisions. Every
  account has a personal team, "Personal" (`teams::personal`).

## What current agents keep in notes

- **OpenClaw** ([agent workspace](https://docs.openclaw.ai/concepts/agent-workspace/index.html))
  seeds a workspace with these files:
  - AGENTS.md: operating rules, and how to use memory;
  - SOUL.md: persona and boundaries;
  - USER.md: who the user is;
  - IDENTITY.md: name and vibe;
  - TOOLS.md: local tool notes;
  - HEARTBEAT.md: a periodic checklist;
  - MEMORY.md: curated long-term memory;
  - BOOTSTRAP.md: a first-run ritual.

  They're injected at session start, cut at 12,000 characters each and 60,000 in all (older
  versions 20,000). Community guides say MEMORY.md isn't loaded for sub-agents, and that
  sub-agents get only AGENTS.md and TOOLS.md.
- **Hermes Agent** ([memory](https://hermes-agent.nousresearch.com/docs/user-guide/features/memory))
  keeps:
  - MEMORY.md, capped at 2,200 characters;
  - USER.md, capped at 1,375.

  The agent curates them, and a write over the cap is refused, so the agent consolidates. Both
  are injected once per session as a frozen snapshot, so the prompt cache holds.
- **Claude Code** has CLAUDE.md, plus an auto-memory folder with a MEMORY.md index. That is the
  same shape as this repo's own working memory.

The common core is: the user's standing instructions (AGENTS.md), who the agent is (SOUL.md),
what it knows about the user (USER.md), and what it has learned (MEMORY.md), all small, curated
and injected at the start. Your ENVIRONMENT.md fits Director better than TOOLS.md: machines,
folders, accounts and how things are set up.

## Assumptions

- **The Director is per account.**
  - Your chats in any team are chats with your Director.
  - The team wiki is the knowledge base of the chat's team, as now.
  - The notes are yours, whichever team a chat is in.
- **Hired managers and workers stay as they are.** They're agents a chat hires, with budgets, and
  they show under the chat that hired them. Star, archive and delete act on chats with the
  Director, and a chat's hires go with it.
- **Model, machine and folders stay per chat.** A chat works somewhere; that's not the
  Director's identity.
- **"No memory" stays,** as an option when you start a chat: no past chats, wiki or notes.
  True incognito is still its own follow-up.

## Options and picks

### 1. How spending is capped without typing a budget

- **A. No cap** on chats with the Director; hires keep the budgets the Director gives them.
  Simplest, but it removes the only limit on what a chat's tree can spend. The pause after 100
  unattended turns bounds it only loosely.
- **B. An automatic lifetime budget per chat** ($5 by default). A chat that runs short pauses
  until you raise it in Config, so it stays manual whenever a chat does real work.
- **C. A monthly limit per team,** set once by its owner. It's a new feature, and with no default
  it's A until someone sets it.
- **D. An allowance per message (my pick).** A chat and every agent it hired may spend up to $5
  between your messages, and each message you send starts a fresh $5.
  - Hires keep their own lifetime budgets inside that.
  - When the allowance runs out, the chat pauses as now ("Paused: it spent its $5 since your
    message. A message resumes it.").
  - No number to type. It's still a hard cap per thing you asked for, and the pause asks for
    exactly what the cap exists for: your word that it should keep going.

  The default ($5) lives in Settings → Director and is copied into each new chat. Config can
  still change one chat's allowance.

### 2. Where tool settings live

- **Per chat, as now,** with new chats copying the account's defaults. Chats then drift apart:
  allowing shell in one leaves the others asking.
- **The Director's, one list for every chat (my pick).**
  - Config → Tools in any of your chats edits it, and says it applies to every chat.
  - Hires keep their own copy, taken at hire and narrowed by their type, as now.
  - A No memory chat keeps its own hidden memory toolsets on top.

### 3. Delete and spend

- **Spend goes with the chat** (what `ledger.rs` says now). In a shared team, deleting chats
  would lower the spend the team's managers see.
- **Spend stays (my pick).** The delete's transaction first sums the chat tree's calls into
  `deleted_spend`, by team, account, day, where it ran and model. Team spend and the ledger
  include those sums, and the ledger shows them as one "Deleted chats" row.

### 4. Where notes live

- **Their own table** with revisions: clean scoping, but new storage, limits and an editor.
- **Pages in your personal team's wiki under `director/` (my pick).** This reuses the wiki's
  revisions, size limits, search, edit tools and page API.
  - The `notes` toolset reaches them from a chat in any team.
  - A chat in your personal team also sees them through `wiki_*`, with the same protections.

### 5. Which notes

My pick is five. Each is capped at 6,000 characters, between Hermes' 2,200 and OpenClaw's 12,000,
and a longer write is refused so the Director consolidates. That's at most 30,000 characters
(about 7,500 tokens) in all.

| Note | What it holds | Who writes it |
|---|---|---|
| AGENTS.md | Your standing instructions to the Director | You; the Director's changes ask first |
| SOUL.md | Who it is: tone, values, boundaries | You; the Director's changes ask first |
| USER.md | What it has learned about you | The Director |
| ENVIRONMENT.md | Your machines, folders, accounts, services, conventions | The Director |
| MEMORY.md | Decisions, lessons and facts worth keeping | The Director |

Left out:
- IDENTITY.md: SOUL.md covers it.
- TOOLS.md: ENVIRONMENT.md covers it.
- HEARTBEAT.md: nothing runs on a schedule yet.
- BOOTSTRAP.md: it's a first-run ritual. Notes start empty, and the role prompt says how to fill
  them.
- Daily logs: the `history` toolset already searches past chats.

### 6. When a chat sees a changed note

- **Frozen until the chat's next compaction** (Hermes): cheapest, but stale in a long chat.
- **Told with the chat's next message (my pick),** as a changed wiki index is now: the new text
  arrives as a context entry. It's the pattern `context.rs` already uses, and it costs one
  note's text once per chat per change.

### 7. Who sees which notes

- **Chats with the Director:** all five, plus the `notes` toolset.
- **Hires:** AGENTS.md and ENVIRONMENT.md only, with no notes toolset: your rules and your setup
  apply to their work. They report, and the Director files what's worth keeping.
- **No memory chats:** AGENTS.md and SOUL.md only, with no notes toolset.

### 8. What archive does

My pick: archiving stops the chat's tree, as Stop does, and moves the chat to Archived. You can
still open it, and sending it a message brings it back. So nothing runs where you can't see it.
`history` still searches archived chats; deleted ones are gone.

## Interfaces

### Schema

- **Migration 41, many Directors:**
  ```sql
  DROP INDEX chat_sessions_one_foreman;
  CREATE TABLE director_settings (
      user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
      -- What a new chat may spend between the user's messages (`budget`), in nanodollars.
      allowance_nanos INTEGER NOT NULL CHECK (allowance_nanos > 0)
  );
  -- Every chat nobody hired is a chat with the Director, with the default allowance.
  UPDATE chat_sessions SET role = 'foreman', budget_nanos = 5000000000
      WHERE role IS NULL;
  UPDATE chat_sessions SET budget_nanos = 5000000000 WHERE role = 'foreman';
  ```
  No row in `director_settings` means $5. The existing CHECKs hold: a foreman has a budget and
  no parent. No table is rebuilt.

  Built with one change: `director_settings` also gets `hidden_toolsets` and `tool_policies`
  here, JSON as on `chat_sessions`, taken from the account's existing Director chat where there
  is one. Once the UPDATE makes every chat a foreman, nothing tells which chat was the Director,
  so migration 42 couldn't find it.
- **Migration 42, the Director's tools:** each chat nobody hired keeps only its No memory choice
  in `hidden_toolsets` (`history` and `wiki` when both were hidden, else none), and its
  `tool_policies` become `{}`.
- **Migration 43, star, archive and delete:**
  ```sql
  ALTER TABLE chat_sessions ADD COLUMN starred_at TEXT;
  ALTER TABLE chat_sessions ADD COLUMN archived_at TEXT;
  CREATE TABLE deleted_spend (
      team_id INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
      user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
      day TEXT NOT NULL,                      -- YYYY-MM-DD, UTC
      source TEXT NOT NULL CHECK (source IN ('chat', 'review')),
      provider TEXT, model TEXT, machine_id INTEGER,
      cost_nanos INTEGER NOT NULL, calls INTEGER NOT NULL, unpriced_calls INTEGER NOT NULL
  );
  ```
  Each delete adds one row per group. The ledger's grouping columns are to be confirmed while
  building.
- **Migration 44:** No memory chats also hide `notes`.

### Server

- **`POST /api/sessions` (`NewSession`):**
  - `role` and `budget` go.
  - `hidden_toolsets` and `tool_policies` give way to `memory: bool` (default true).
  - Every chat it makes is a chat with the Director, with the account's allowance.
  - `SessionError::HasForeman`, `sessions::make_foreman`'s check and `foreman_of` go.
- **`budget::chain`:** the cap of a chat nobody hired counts what its tree spent since your last
  message:
  - entries with an id above that message's entry;
  - reviews made at or after its time, on the server's one clock.

  A hire's cap stays lifetime. `agents_delegate`'s limit "no larger than your own budget" reads
  the allowance for a chat with the Director.
- **`GET/PATCH /api/director`:** the account's allowance, hidden toolsets and tool policies.
  - `sessions::settings` gives a chat with the Director the account's tool settings, plus its
    own hidden memory toolsets.
  - `PATCH /api/sessions/:id` refuses `hidden_toolsets` and `tool_policies` for such a chat
    ("these are the Director's: change them in its settings"). For a hire, it changes the hire's
    own copy, as now.
- **`PATCH /api/sessions/:id`:**
  - `starred: bool` and `archived: bool`, for chats nobody hired; a hire gets 400 "a hired agent
    goes with the chat that hired it".
  - Archiving stops the tree, as `POST stop` does.
  - Sending a message clears `archived_at`.
- **`DELETE /api/sessions/:id`:** the same chats only.
  - It stops the tree and waits up to 10 s for its turns to end, or answers 409.
  - Then, in one transaction, it adds the tree's spend to `deleted_spend` and deletes the chat.
    Its hires, entries, queue and reviews go by `ON DELETE CASCADE`, and wiki revisions keep their
    text with the chat set to NULL.
  - Its in-memory turn state goes, and its event streams get a deleted event.
  - Answers 204.
- **`Session`** gains `starred: bool` and `archived: bool`. `GET /api/sessions` lists starred
  chats first, then the rest newest first; archived chats come last, marked.
- **Team spend (`orgs::spend_of`) and the ledger** add `deleted_spend`.
- **The `notes` toolset:**
  - `notes_read(name)`;
  - `notes_write(name, text)`;
  - `notes_edit(name, old_text, new_text)`, matched by `replace_text` as `wiki_edit` is.

  `name` is one of `agents`, `soul`, `user`, `environment` or `memory`, kept as the page
  `director/<name>` in the account's personal team. A write over 6,000 characters is refused
  with "notes are short: merge or drop older lines first". Changes to `agents` and `soul` ask
  you whatever their policy, as protected wiki pages do now.
- **`context.rs`:**
  - `ContextSnapshot` gains `notes: Vec<NoteRef { name, revision, chars, sha256, cut }>`, and
    `ChatContext` their texts, which `set_wiki_index` mirrors.
  - `system_text` puts AGENTS.md as "The user's standing instructions" before the folders'
    files, and says the folders' files win where they differ.
  - The other notes form a "Your notes" block after the role.
  - `change_text` tells a changed note's new text.
  - `FOREMAN_PROMPT` gains a few lines on keeping the notes: short, team knowledge in the wiki.

### Web

- **New chat:** no kind picker and no budget, only a "No memory" switch. Starting a chat never
  says you have a Director already.
- **Left sidebar:**
  - Starred, then your chats newest first, each with its hires below it as now; then Archived,
    folded.
  - A chat's menu offers Star, Archive and Delete. Delete asks first, and says its hires go too.
- **Config:**
  - Tools, for a chat with the Director, says it applies to every chat.
  - The budget field becomes "Per message", with what's spent since your message.
- **Settings → Director:**
  - the default allowance;
  - the tool settings;
  - the five notes, each a text box with its character count, saved through the wiki page API.
- **Role badge:** only hires show one (Manager, Worker). The Director badge goes, since every
  chat is one.

## Tests and the end-to-end check

- **Server**, sized like their neighbors, each watched failing with its change reverted:
  - **Many chats:** two chats start without a budget. Both are Directors with the default
    allowance, and both offer `agents`. A request with `role` or `budget` is refused.
  - **Allowance:**
    - A tree that spent its allowance since your message pauses, and your next message lets
      it run.
    - A hire's report doesn't reset it.
    - A hire's own lifetime budget still binds.
  - **Tools:** a policy set through `/api/director` applies to two chats; a hire keeps its copy;
    a No memory chat keeps its hidden memory toolsets.
  - **Star and archive:** starring and archiving order and mark the list; a hire is refused;
    archiving stops a running tree; a message unarchives.
  - **Delete:**
    - The chat, its hires and their entries are gone; another account gets 404.
    - Team spend and the ledger totals are the same before and after.
    - Deleting during a turn stops it first.
  - **Notes:**
    - A note is in a new chat's prompt, and its change reaches another chat with that chat's
      next message.
    - Hires get AGENTS.md and ENVIRONMENT.md only; No memory chats get AGENTS.md and SOUL.md.
    - A write over 6,000 characters is refused.
    - A change to `agents` or `soul` waits for your decision.
  - **Migrations 41-44** on a copy of a database at 40: plain chats become Directors, tool
    settings move, the no-memory choice survives.
- **Web:** typecheck, the check scripts and the build.
- **End to end, free:** QA daemon on 7787, fake model, a scratch copy of nothing real.
  - Start two chats. Allow shell in one, and the other runs shell without asking.
  - Exhaust an allowance with priced fake calls, then resume with a message.
  - Star, archive and delete a chat with a hire, with spend unchanged.
  - The model edits MEMORY.md, and the other chat's next request carries the change.
  - A browser pass over New chat, the sidebar groups and menu, and Settings → Director.
- **Paid, optional (cents, your OK):** one real model given the notes and asked to remember
  something, to see it uses `notes_edit` sensibly.

## Steps

Each leaves everything green. Steps 1-4 are behavior changes, each with its own tests; step 5 is
docs.

1. **Many chats with the Director, and the allowance:** migration 41, `NewSession`, the budget
   chain, the pause text, New chat, the Config field, Settings → Director (allowance only).
2. **The Director's tools:** migration 42, `/api/director`, `sessions::settings`, Config → Tools,
   Settings → Director (tools).
3. **Star, archive and delete:** migration 43, the routes, `deleted_spend` in spend and ledger,
   the sidebar.
4. **Notes:** migration 44, the `notes` toolset, the prompt blocks and changes, `FOREMAN_PROMPT`,
   Settings → Director (notes).
5. **Docs:** README, ARCHITECTURE, the manual (roles-and-hiring, tools), and pointers from
   `plans/foreman.md` and `plans/superagent.md`.

### Progress

- **Step 1** built. Decisions made while building:
  - "Your last message" is your newest message anywhere in the chat's tree, a hire's chat
    included: a message to a hire paused by the allowance then lets it go on.
  - A Director chat whose next call can cost more than its whole allowance says to raise it, since
    a message alone can't help.
  - A chat whose role changed (a plain chat the migration made the Director's) gets a fresh system
    prompt at its next message, even when no new tool would write one.
  - A model with no known price stops a Director chat before each call, as it stopped the old
    Director. Every chat is now one, so a chat on such a model can't run until it moves to a
    priced one. Prices are kept from the last good read of OpenRouter's catalog, so this happens
    only for a model the catalog lacks, or before its first read works.
  - A request that still sends `role` or `budget` gets 422 (unknown field), not 400.
- **Step 2** built. Decisions made while building:
  - A chat's `Session.hidden_toolsets` holds only its own (its No memory choice), and
    `tool_policies` is empty for a chat with the Director; `memory` says which kind it is. A
    `RETURNING` can't join the Director's settings, so the web reads them from `/api/director`.
  - Config → Tools in a chat with the Director (or a draft) edits the Director's settings and says
    "For every chat with the Director." A No memory chat shows its memory toolsets off and fixed.
  - Settings → Director doesn't repeat the tools panel: it says they're set in any chat's Config →
    Tools, which edits the same settings from any chat or a new one. (You asked earlier for no
    duplicate controls; say if you want the panel there too.)
  - A request that still sends `hidden_toolsets` or `tool_policies` to start a chat gets 422.
- **Step 3** built. Decisions made while building:
  - `deleted_spend` keeps what the ledger groups by: team, account, day, a call's or a review's,
    provider, machine, model, with calls, unpriced calls, cost and token sums. Team, account and
    machine go to NULL with them, as an entry's do, so nothing it summed leaves a total. A review
    is `review = 1` rather than the plan's `source` text.
  - The ledger's demand rows give `session_id: null` for the one "Deleted chats" row.
  - Starring or archiving doesn't move a chat's `updated_at`, so it keeps its place in time.
  - Any word of yours in the tree brings an archived chat back (a message, a decision, run
    anyway), where its unattended count resets.
  - Delete claims each chat in the tree as its turn ends, so nothing starts in it before it's
    gone. A following events stream ends at its next read (as for any chat it can't read) rather
    than with a deleted event; the deleting tab moves to a new chat itself.
- **Step 4** built. Decisions made while building:
  - The notes are pages under `notes/`, not `director/`: `director/` is the read-only manual
    built into the binary, and the wiki refuses writes there.
  - How to keep the notes is told in the notes block of a chat that has the `notes` tools, not in
    `FOREMAN_PROMPT`, so a No memory chat isn't told to use tools it lacks. The block shows even
    when the notes are empty, saying so.
  - Settings → Director lists the five notes with each one's size against the 6,000 cap, each
    opening in the wiki's editor (with its history), instead of a second editor of five text
    boxes. A person may write a longer note there; chats are told it cut at 6,000.
  - A wiki tool's change to `notes/agents` or `notes/soul` asks first in any team, as a `notes`
    tool's does.
- **Step 5** done: README, ARCHITECTURE, the manual's roles, limits and tools pages, and pointers
  from `plans/foreman.md` and `plans/superagent.md`.
- **Checked:**
  - Each step's behavior was reverted piece by piece (45 reverts in all), and a test failed for
    each.
  - Free end to end (`e2e-chats.mjs` with `fake-chats.mjs` as Ollama, a fresh QA daemon on 7787):
    23 checks pass. They cover the default allowance and a new chat taking the account's, two
    chats with no 409, a No memory chat's tools, a policy set through `/api/director` holding in
    another chat and a chat's own refused, a note reaching another chat with its next message and
    a new chat's prompt, a hire, star and archive order, a hire refused, delete taking the hire,
    the ledger keeping the tree's calls as one row, the team's spend unchanged, and a message
    unarchiving.
  - Migrations on a copy of the 2026-11-17 10:00 UTC snapshot (schema 39 → 44): the Director
    chat and the 6 plain chats all became Director chats at $5, the old Director's tool settings
    became the account's, integrity and foreign keys check out.
  - A browser pass on the QA daemon: New chat's No memory switch, the Tools tab (shared, a No
    memory chat's memory toolsets off and fixed), the sidebar menu (star, archive; Starred and a
    folded Archived), Settings → Director (allowance saved, notes linking to the wiki editor),
    and Config's per-message allowance.
- **Not verified:** running out of an allowance end to end (a QA daemon can only fake free
  providers; the integration tests cover it with a priced catalog), Delete through the browser's
  confirm dialog (the API run covers delete), and the optional paid check.

**Deploy, 2026-11-17 18:33 UTC, with your go-ahead:** `944a025` to director.subash.us as
`director-0.1.0-944a025c7f` (19.9 MB), by `release-linux.ps1` (51 s) and `upgrade.sh`, as for
`c6089ab`. `deploy/` and `scripts/` hadn't changed since `c6089ab`, and no new environment variable
is read, so `upgrade.sh` alone did it.
- **Before:** the box was quiet: no turns, one events stream, load 0.3, and one machine linked
  (3, "fedora").
- **The run:**
  - The sum checked on the box. `upgrade.sh` took `pre-upgrade-20261117T183349Z.db`.
  - The old daemon stopped at 18:33:49.826 and the new one listened at .952. Fedora relinked at
    51.508.
  - The script pruned the oldest release (`eb9edaaa01`) and the older pre-upgrade snapshot.
- **After:**
  - The schema is 44, `quick_check` is ok and no foreign key is broken on the live database; the
    snapshot is at 40 and ok.
  - All 8 top-level chats are Director chats at $5. There's one `director_settings` row ($5,
    nothing hidden, no policies), no deleted spend, and nothing starred or archived.
  - 0 restarts, and 0 warnings or errors.
  - From TOWER, all 120 tries of the public `/api/health` (18:33:44 to 18:36:37) answered 200
    across the restart.
  - The live page's 9 scripts are all in this build. Its chunk with Settings → Director
    (`shell-main-CgccXPqR.js`) answers 200.
  - The other sites answered 200, 307, 404, 200 and 307 at their roots (subash.us, app, api,
    docs, pandecta), as at the last deploy.
- **Rollback:** stop `directord`, put `pre-upgrade-20261117T183349Z.db` back as the database,
  point `current` back at `director-0.1.0-c6089ab8f4` and start it, as `upgrade.sh`'s own rollback
  does. The older build refuses schema 44, so it needs the snapshot, and anything written since
  18:33:49 UTC would be lost.

## Risks, rollback, what you'll see

- **Every existing chat becomes a chat with the Director.**
  - At its next message it's offered `agents` and gets the Director's prompt in a fresh system
    entry: one cache miss each.
  - Its own tool settings give way to the Director's: a chat that hid shell gets it back unless
    the Director's settings hide it.
  - Your current Director chat's lifetime budget becomes a $5 allowance per message.
- **The allowance is checked against the worst case.** A big reply limit on a dear model can
  make one call's worst case exceed $5 by itself, pausing every time. The pause names the
  shortfall; raise that chat's allowance or the default.
- **Notes add up to about 7,500 tokens** to each chat with the Director, once frozen and then
  cached.
- **A note is text in the prompt that the Director writes,** so a bad note persists across
  chats. You can see and edit every note, the wiki keeps their revisions, and AGENTS.md and
  SOUL.md can't change without your OK.
- **Delete is permanent** for content; only the spend sums remain.
- **An open tab from before the deploy** gets 400 on New chat (`role` is gone) until it reloads.
- **Rollback:** `upgrade.sh`'s snapshot restore. Older builds refuse a newer schema, and they'd
  misread many Directors anyway.

## Open questions (my pick first)

1. Spending cap: **D, $5 per message**, or A, B or C above?
2. Tool settings: **the Director's, for every chat**, or per chat with defaults?
3. Delete: **keep the spend**, or let it go with the chat?
4. Notes: **the five above, in your personal wiki under `director/`**, or their own table?
5. Default allowance: **$5**, or another amount?
