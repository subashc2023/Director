# The super agent: recall, agent types, a team wiki, namespaced tools, self-extension

Status: **approved 2026-11-16 with every pick below** (order 0 → 1 → 2 → 3 → 4 → 5; each phase
needs its own approval before a deploy). Built on branch `superagent`, in the worktree
`C:\dev\Director-wt\superagent`, because the main checkout held another session's uncommitted
work. **Phases 0-5 built, merged into `direct-providers` (`a0737b2`), pushed and deployed
2026-11-16**; see the last Progress entry.

## Progress

- 2026-11-16: approved; worktree and branch made from `direct-providers` at `168afd4`.
- Phase 0, each with a check that failed first:
  - F1 `7b48881`: Stop also reaches a turn still starting (it starts stopped), and a running
    `delegate` refuses once its hirer is paused.
  - Flaky log test `634efd9`: capture uses one global subscriber.
  - F3 `ab0bb5d`: an empty summary is stored as an empty reply, so it counts.
  - P1 `22c3ca7`: a new id under a reused index starts a new call.
  - S2 `e7f8bb2`: both event streams end with `renew` after 15 minutes; the chat page doesn't
    flash an error for it.
  - D3 `cf52e0f`, and the `cd /` warning `53fe507`: checked in a debian:trixie container with
    stand-ins (scratchpad `d3/check.sh`).
  - D2 `577608b`: **changed from the pick.** systemd's manual says StateDirectory= also chowns
    the directory recursively to the unit's group on each run, which `StateDirectoryMode=0700`
    alone wouldn't stop, so the backup unit uses `ReadWritePaths=` instead.
  - W6 `b7adc96`: the right panel is keyed by chat (the budget draft and a shown next request
    no longer carry over). W1 `d242d73`: the invite page does the passkey step. Both checked in
    headless Chrome over CDP with a virtual authenticator on a QA daemon at localhost:7797
    (scratchpad `qa-sa-*.mjs`): failing on the old build, passing on the new.
  - Found on the way, `5f7917c`: director-machine's tests didn't compile on Linux (a `#[path]`
    through a missing `src/tests`).
  - S3 `07b053f`: output is read for 2 s at most after the kill. Its test is Linux-only; in
    rust:1.98-trixie it took 30 s before and passes after.
  - Left: P2 needs one paid call (approval); the lows wait for the polish run.
- Phase 1, the `history` toolset: built as below, with two changes from the plan (see "As
  built" under Phase 1). Its harness test fails when the search is let past the compaction
  (it finds 3 entries, not 1). `cargo test -p directord`: 645 passed, three runs in a row.
- Before Phase 2, `direct-providers` merged in (`f4ff365`, clean, `pnpm check` passed): the rename
  must see the shared-machine-models work, which took migration 34. So this plan's migrations
  are 35 on.
- Phase 2, in three commits, **steps 2 and 3 swapped**: dropping the calculator before the
  rename saves renaming its 112 test literals only to delete them.
  - Step 1 `6014abb`: every lookup goes through `tools::canonical`; `Op::Run` and the sentinel
    get the machine's own name (`tools::machine_name`). Tests unchanged.
  - Step 2 `cfc8521`: the Calculator is gone, with migration 35 (its test fails with the policy
    cleanup disabled). The tests use `history_search` as their cheap tool instead.
  - Step 3: the new names, the 9 aliases, migration 36, and the prompts, descriptions and
    messages that name tools. The tests' literals were renamed by a script of exact replacements
    with expected counts (scratchpad `rename_tools.py`), which left the toolset id `shell` and
    the sentinel's input alone. Revert checks, each failing for the right reason: no
    `canonical` (an old name is an unknown tool), the model's name on `Op::Run` (the machine
    refuses `files_list`), the model's name to the sentinel (it sees `files_write`), and no
    migration 36. 653 daemon tests pass.
  - Not changed: director-machine's own messages still name its tools ("use write_file"),
    which the aliases make work; installed machines say so anyway.
  - Step 3 is `8a593e6`; comments followed in `afd8cf9`.
- Phase 3, refactor first: `96bc999` moves `delegate`, `hire`, `brief`, `machine_named` and
  `overview` into `chat/hiring.rs`, **not agents.rs**: a child module of `chat` keeps Chat's
  fields and helpers private, where agents.rs would have needed about ten made `pub(crate)`.
  The moved lines are byte-identical but for two `pub(super)`; tests unchanged.
- Phase 3 build order (each a commit, each green):
  - 3a tiers: migration 37 `model_tiers` (per account: tier, provider, model, machine),
    `GET/PUT /api/models/tiers`, `agents_overview` lists them, and **`agents_delegate` gains
    `tier`** (not in the plan's interface: without it a hirer picks a caliber only through a
    type). Settings → Models gets the three pickers. **Built:** a tier is a `ModelChoice`, as
    `agents_delegate`'s `model` is, stored as one JSON object like pins; the hire checks the
    tier's model as it does any named model. Checked: `tiers` route tests, a harness hire on a
    set tier and an unset one (fails with tier resolution disabled), `check:picker` for the
    menu's choices, and in the browser on a QA daemon (7797): set, saved, stale "not listed
    now" after unpinning, unset. A machine's model as a tier wasn't tried in a browser.
  - 3b types with built-ins: `agent_types.rs` (parse, built-ins, tools and model resolution),
    migration 38 `chat_sessions.agent_type`, `agents_delegate` gains `type`, the child's prompt
    and tools, the hirer's prompt lists the types. **Built:** the frontmatter reader moved into a
    public `director_machine::context::frontmatter` first (`7ac945b`, refactor). Every new hire
    stores a type, the plain role's when none is named, so `hired_as` is `None` only for agents
    hired before types. The worker and manager prompts are now the built-in type's text plus
    Director's lines ("You were hired by agent #3 [as a committer] for one job..."): new system
    entries only. Revert checks: tools not narrowed, the type's model skipped, and the type's
    text dropped from the prompt each fail the harness test. **Not built:** `Session.agent_type`
    and showing the type in the web app's Config tab (the hire's result and the agent's system
    entry show it).
  - 3c folder types: `Op::LoadContext` also sends `.agents/agents/*.md` and
    `.claude/agents/*.md` (raw, capped; `serde(default)` for older machines); the daemon parses
    them, and a folder's type beats a built-in. **Built:** at most 50 files of 128 KB, read like
    instruction files (shared roots, no data dir, no protected names). The hire reads them again
    through the same `Op::LoadContext` (`Chat::hirable`); when the folders can't be read, only
    built-ins, and a missing type's error says why. Checked: the machine's test (order, skips,
    an older machine's answer), `with_folders`' test, and a harness hire whose file changes
    after the foreman's system entry (gets the new text; fails with built-ins only).
  - 3d prompts: the manager hands building to workers; the foreman names types. **Built**
    `9cba241`; the wording's effect on models' choices is unmeasured.
  - 3e learning: `agents_overview` shows type × model over 30 days. **Built:** a report is a
    user entry or queued message from the agent in its hirer's chat; one that doesn't start
    "Report from " (`agents::REPORT`) had no final answer. Cost is the agent's own calls and
    reviews. Checked by a unit test with rows of two accounts, a 31-day-old hire, a queued
    report and a brief (fails without the date filter).
  - 3f end to end: a harness test where the foreman hires a `committer` in a temp git repo and
    the scripted model commits through `shell_run`. **Built**
    (`a_committer_hired_into_a_repo_commits_through_shell_run`): a real `git init` in the
    chat's folder, the hire through `agents_delegate` with the type, the committer's offered
    tools and policies and prompt checked, its commit run by the real shell once allowed
    (`git log -1` shows it), and its report back in the foreman's chat. One model call a turn,
    so no two calls race to the fake. Not on a QA daemon: the harness runs the same path, and
    the plan's QA run would add only the HTTP layer the other tests cover.
- Phase 3 is done; Phases 4 (team wiki) and 5 (manual and library) are next.
- Phase 4 build order: `f64fcf6` makes `files_edit`'s matching public (`replace_text`,
  refactor); then 4a+b the storage, the `wiki` toolset and the API in one commit (the API is what
  uses a person's revisions, and dead code fails clippy); 4c the index in every chat's system
  entry; 4d the prompts' learning loop; 4e the web app's Wiki page; 4f end to end.
  - 4a+b **built:** migration 39 (the plan's two tables, numbered 39). A `PUT`/`DELETE` names the
    revision it was made from (0 or `null` for a new page); an agent's writes don't, since it
    reads and writes in one call. Toolset order: after history. The new toolset moved the tests'
    pinned tool lists (scratchpad `wiki_pins.py`, exact replacements, counted), the foreman's
    worst case (prompt now about 2,400 tokens: the `make_foreman` range is $0.005 to $0.008),
    and `a_huge_unknown_tool_name_is_not_echoed_whole` now checks the echo is the name's first
    64 characters, where it bounded the whole message, which lists every tool. Commit `c1b98f5`.
  - 4c **built:** the index only for a chat offered the wiki tools (it asks the model to keep it
    current). `read_context` takes the team and loads it, so it is fallible now; the fallback
    prompt for branches from before system entries leaves it out, as it leaves folder files out.
    The harness test fails with the change detection off. Commit `1f84643`.
  - 4d **built** `69cffaf`: the foreman's and manager's prompts file knowledge; every hired
    agent's report lines ask what it filed.
  - 4e+f **built:** `routes/wiki.tsx` and a Wiki tab on the left strip. Checked in the browser
    on a fresh QA daemon (7797) whose server Ollama was a scripted model (scratchpad
    `fake-model.py`, `qa-wiki-start.ps1`): the chat's model called `wiki_write` through a real
    turn and the page showed; an edit in the page made revision 2; the history named the person
    and linked the agent's revision to `/chat/1`; a page `index` written then reached a new
    chat's system prompt; the layout stacks at phone width. Seen there: an agent's `wiki_write`
    replaces a page whole without seeing a person's edit, as `files_write` does a file.
- Phase 5 build order: 5a the guard; 5b the team library (`agents/*` types, `skills/*` skills);
  5c the manual under `director/`.
  - 5a **built:** `WikiCall::guarded` names `index`, `agents/*` and `skills/*`; `run_tool` waits
    for the user on such a write whatever the tool's policy (file and shell tools already ask
    after the machine's check, so the wiki is the only new case). People's writes go through the
    API, which has no guard. The harness test fails with the guard off (the `agents/x` write
    runs at once). Commit `a322c7d`.
  - 5b **built:** `802385f` makes the machine's `SKILL.md` frontmatter reader public (refactor),
    so a skill page is read by the same rules as a file. Then `wiki::library` reads the first 50
    pages under `agents/` or `skills/` (more is a problem shown to the user); types are the
    folders', then the team's (source `wiki:<path>`), then the built-in ones, the first of a
    name winning (`agent_types::available`, which replaces `with_folders`), at the hire and in a
    hirer's prompt; skills are the folders' then the team's (`context::skills`), the team's only
    for a chat offered the wiki, shown with `page=` in place of `path=` and a sentence saying
    to read them with `wiki_read` (prompts without one don't change). `Skill` gains `in_wiki`
    (serde default). When the folders can't be read the branch keeps the lists it had, the
    team's parts as they were then. Revert checks, each failing at its own assertion: the
    prompt's list without the team's types, the hire without them, no wiki skills, and the wiki
    before the folders. Commit `e553b73`.
  - 5c **built:** `6ee9689` makes the type file limits public (refactor), so the manual's test
    can check them. Seven pages in `docs/manual/` (roles and hiring, agent types, skills, the
    wiki, tools, limits, compaction and recall), served under `director/` by `wiki::read` and
    `wiki::list` (revision 1, no change time) and refused by `wiki::write`, for agents and people
    alike; `WikiPage` gains `read_only`, and the web app shows such a page without Edit, History
    or Delete. `wiki_list`'s description points to the manual: it is offered wherever the wiki
    is. **Changed from the plan:** the limits page states only what the test can check against
    a constant (no turn limits or retries, which are private to `chat`), and points to each
    tool's own description for that tool's limits. Two existing assertions changed for the
    agreed behavior: the team's page is no longer the first listed (the manual's sort first).
    Revert checks, each failing for its own reason: an example call, a type and a skill that
    don't parse; a name that isn't a tool; a wrong limit; the tools page missing a tool; and
    the manual written to, not read, and not listed. The "no pages yet" texts (`wiki_list` with
    no prefix, the web list) went: the manual makes them unreachable. Checked in the browser
    on a fresh QA daemon (7797, scratchpad `qa-manual-start.ps1`): the seven pages listed,
    `director/tools` shown as "Director's manual, read only" with no Edit, History or Delete, a
    new `director/mine` refused with the daemon's message, and a team page `how/qa` saved with
    its buttons. Seen there, from 4e: the page list doesn't show a page just made until the
    open page changes.
- 2026-11-16, **merged and deployed** on the user's "push and deploy": `superagent` merged into
  `direct-providers` as `a0737b2` (its tree the same as `78c8359`'s, whose full checks passed),
  pushed `c55f21b..a0737b2`, and installed on director.subash.us as
  `director-0.1.0-a0737b2450` by the release's own `upgrade.sh` (D3's), after a snapshot copied
  to this PC (`data/backup-before-superagent-2026-11-16/director-20261116T194031Z.db`, schema
  33, hash checked); `upgrade.sh`'s own is `pre-upgrade-20261116T194244Z.db`. The schema went 33
  → 39: 34 is shared machine models, merged earlier and not deployed until now. D2 on the box:
  `/var/lib/director` was `0755 director:director-backup`, as the review supposed; the new
  backup unit was installed by hand before the upgrade (`upgrade.sh` doesn't install units; the
  old one is `/root/director-backup.service.before-a0737b2`), and after the daemon's restart
  and a backup run under the new unit it stays `0700 director:director`. No warnings or errors
  in the log, no restarts, machine 3 (fedora) linked again within a second, the served wiki
  chunk matches the release's, and the five other sites behind the shared Caddy answer as
  before (app and pandecta 307).

## Goal

In your words (2026-11-16): one point of contact, a manager agent at the top, that takes a user's
whole supply of tokens across every source, allocates it to their work across their machines,
and learns as it goes. You named five things it still needs:

1. Compaction, with recall of what came before it.
2. A router/worker split with handoffs: an expensive manager rarely builds; it hands each job to
   a worker of the right caliber, with the right context (a commit writer loads past commit
   messages), instead of one builder compacting between jobs.
3. A knowledge base that agents and humans share and grow.
4. More tools, namespaced like MCP's (`toolset_tool`), so nothing clashes later.
5. Self-extension: reading its own docs, and making plugins and new kinds of agents.

And: what else, looking at pi.

## What exists today

Most of the skeleton is built (`docs/ARCHITECTURE.md`, `plans/foreman.md`):

- **The hierarchy.** Each account has one foreman: a chat with a budget (since
  `plans/director-chats.md`, every chat is a chat with the one Director, on an allowance per
  message, and the Director keeps notes under `notes/` in the personal wiki). It hires managers (own a
  folder across briefs, keep `.director/notes.md`) and workers (one job) with `delegate`, naming
  a machine, folders, a model and a budget. Workers report back as messages that wake their
  hirer. Depth is capped at 3 levels, budgets roll up the tree and are checked before every call,
  Stop stops a tree, and 100 unattended turns pause it.
- **Supply.** Every model call goes to OpenRouter, Anthropic, OpenAI, a server Ollama or a
  machine's own model server. Each call is priced to the nanodollar and summed in the ledger by
  supply, demand and model.
- **Machines.** Any number of the user's computers link out to the server and run file tools and
  shell commands, fenced to shared folders. A sentinel reviews every shell command.
- **Multi-tenant.** Orgs, teams, invites, keys per team, private chats. It is live at
  director.subash.us.
- **The harness.** Compaction is pi's (summary plus kept entries, nothing deleted). The prompt
  and tools are frozen per system entry, so requests only grow and stay cached. The harness also
  has steering, retries, AGENTS.md and skills, branches, export, and a 200-call and 2-hour turn
  limit.

So "swarms across machines" works today. What it lacks is what your list names:

- The model can't read what compaction took out of its context.
- There is only one kind of worker. Every hire gets the hirer's tools and a generic prompt, and
  its model is whatever the hirer names.
- Nothing is shared beyond files on a machine.
- Tool names have no namespace.
- An agent can't see Director's own docs or extend it.

## How this was checked

- **Baseline.** `pnpm check` passed (exit 0, 92 s) before any change: fmt, clippy, 633 + 72 + 16
  tests, typecheck, the web checks and the build.
- **Review.** Four read-only reviews covered the agent loop, the provider and money code,
  security with machines, and the web app with the deploy kit. I re-read the code behind every
  finding listed as confirmed below.
- **Pi.** I read pi 1.5.2's docs (`earendil-works/pi`, `packages/coding-agent/docs/`): compaction,
  extensions, MCP, code mode, virtual models, how-pi-works, and pi-durable's README.

## Phase 0: what the review found

**Fixed** (one commit each, each with a test that failed first and then passed):

| # | What | Commit |
|---|---|---|
| S1 | An `AGENTS.md`, `CLAUDE.md` or `SKILL.md` that **links to a protected file** went into the prompt unasked. A repo can link `AGENTS.md` to `~/.ssh/id_ed25519` or a `.env`, where `read_file` would have asked first (`director-machine/src/context.rs` `in_scope`). These files are now skipped with the reason. | `f47927a` |
| F2 | **Denying an agent's waiting tool call never reported to its hirer**, so the tree above it waited for good (`chat.rs` `decide`). Deny now reports and wakes the hirer, as a turn's end does. | `bdff6e2` |
| F5 | **A final answer cut at the token limit was replaced** by "stopped without a final answer", and its text never reached the hirer (`agents.rs` `report`). It is now the report, marked as possibly cut. | `1a947a7` |

**Still open**, each a small fix of its own. The pick is in the last column.

| # | Sev. | What | Checked | Pick |
|---|---|---|---|---|
| F1 | med | **Stop doesn't reach a `delegate` in flight.** A hire committed after Stop starts a paid turn that isn't paused (`chat.rs` `hire`/`brief` never look at `paused`) | Read: no check | Fix: refuse the hire or brief inside its transaction when the hirer is paused |
| W1 | med | **An invite opened by an account with a passkey loses the invite.** `invite.tsx:78` treats sign-in's passkey step as signed in, the accept gets a 401, and the redirect drops the `#token` | Confirmed | Fix: do the passkey step on the invite page, as `signin.tsx` does |
| D3 | med | **`upgrade.sh`: a failed `systemctl restart` exits under `set -e`** with `current` on the new release and no rollback | Confirmed | Fix: let the health check decide, so the rollback runs |
| D2 | low-med | **`director-backup.service` has no `StateDirectoryMode`**, so systemd may set `/var/lib/director` to 0755 and its group to director-backup every hour. The files stay 0600 | Plausible (systemd docs); the live box not looked at | Fix: `StateDirectoryMode=0700` |
| S2 | med | **An open event stream outlives its login**: sign-out and revoke don't end `/events` streams | Reviewer; not re-run | Fix: end each stream after 15 min (the client resumes with its cookie) |
| S3 | low-med | **On Unix, a `setsid` child escapes the shell's kill** and holds its pipes, so the call never returns and fills the machine's 4 shell slots | Reviewer | Fix: stop reading the pipes a few seconds after the kill |
| F3 | low-med | **A summary call that returns no text isn't counted in the spend** or the budget, and runs again on the next message (`chat.rs` `Turn::compact`) | Reviewer | Fix: store it as a notice-bearing compaction failure with its cost |
| P1 | low-med | **Two streamed tool calls that share an `index` merge into one** (`chat_completions.rs` `add_call`). Some OpenAI-compatible servers send `index: 0` for parallel calls | Code confirmed; whether servers do this not verified | Fix: a new non-empty id starts a new call |
| P2 | ? | **Claude via OpenRouter keeps its signed reasoning after a compaction**, and its path has no retry without it. Direct Anthropic has both | Not verified: needs one paid call, cents | Check first, then fix if it fails |
| W6 | low | The right sidebar's typed budget carries over to the next agent opened | Confirmed | Fix: key the section by session |
| — | low | `api()`'s flat 10 s timeout reports slow machine listings as "Can't reach directord"; a chat over 500 entries shows only the newest 500 with no notice; provider error text isn't redacted on the call path; several more in the reviews | Reviewers | Later, with the polish run |
| — | — | **The flaky log test** (`http::tests::a_request_logs_its_route_pattern_and_status_never_its_path`) failed once in this pass and passed alone. `load::capture::logs` uses a thread-local subscriber | Seen | Fix: capture with a per-test global dispatcher, or drop the line count |

Health notes, not defects:

- `chat.rs` is 4,400 lines of non-test code with four jobs: HTTP checks, the turn engine, the agent
  tools and event streams. Phase 3 adds to the agent tools, so I'd move `delegate`, `hire`,
  `brief` and `overview` into `agents.rs` first, as a refactor of its own.
- `transport_error` and `read_capped` exist in both `openrouter.rs` and `chat_completions.rs`,
  with different caps.
- A model with a window under about 40k tokens can't compact: 20k kept plus a 16k reserve.

## Phase 1: recall after compaction

**Today.** Compaction keeps every entry in the database, and the user can read them all. The
model gets the summary plus the files read and changed. Like pi, it then has no way back to the
detail: pi's doc says the entries "remain stored" but names no tool for the model.

**Options.**

- (a) A full-text index (FTS5, built into the bundled SQLite) over `chat_entries`. It ranks
  natural-language queries well, but needs a migration, triggers, and about 30% more database for
  tool output.
- (b) **A regex scan of the branch's compacted entries, per call.** No schema, and the same
  pattern language as `search` on files, which models already use well.
- (c) The transcript as a file the file tools read. But transcripts live on the server, and files
  live on machines.

**Pick (b).** A chat's compacted part is at most tens of MB, scanned on the read pool, so the
writer never waits (wrong: there is no read pool, see "As built"). The ceiling, marked in code:
about 1 s at 100 MB. Past that, (a).

**Interfaces.** A `history` toolset, offered to every chat (no folder needed):

```rust
// tools.rs
Tool::HistorySearch { pattern: Regex, limit: usize }   // limit 1..=50, default 20
Tool::HistoryRead { from: i64, limit: usize }          // entries, 1..=100, default 20

// chat_store.rs
/// The branch's entries the model is no longer sent (before the newest compaction's first kept
/// entry), newest first, whose text or tool-call arguments match `pattern`: at most `limit`, and
/// how many more. Scans at most MAX_SCAN_BYTES, saying when it stopped.
pub fn search_compacted(conn: &Connection, session: i64, pattern: &Regex, limit: usize)
    -> rusqlite::Result<Found>;
pub struct Found { pub hits: Vec<Hit>, pub more: usize, pub compacted: bool, pub stopped_at: Option<i64> }
pub struct Hit { pub id: i64, pub kind: &'static str, pub created_at: String, pub snippet: String }

/// Entries of the branch from `from` on, oldest first, as the summarizer's transcript writes
/// them (`compaction::Transcript`): each cut at 20,000 characters, 40,000 in all, then the id to
/// go on from. `None` when `from` isn't on the branch.
pub fn read_branch(conn: &Connection, session: i64, from: i64, limit: usize)
    -> rusqlite::Result<Option<Page>>;
```

- `history_search` returns lines like `#1234 user 2026-11-16T10:02Z: …snippet…`. Before any
  compaction, it says the whole conversation is in context.
- New compaction entries end with one line naming the two tools, when the toolset is offered.
  Existing entries aren't reworded, so their requests' prefixes stay as they were.
- Only the chat's own branch. A hirer reading its agents' transcripts is question 2.

**Tests.**

- A compacted message is found; one still kept isn't.
- An entry on another branch isn't found.
- A pattern too large for the regex size limit is an error result.
- `history_read` pages with the next id, and an id from another chat is refused.

**End to end.** A free scripted run on the QA daemon (port 7787) with a fake model: a chat
compacts, and the next turn's `history_search` finds a fact that only the compacted part held.

**As built.**

- **No read pool.** The daemon has one database connection (`Db` is one connection behind a
  mutex), so the plan's "scanned on the read pool, so the writer never waits" was wrong. The
  scan is chunked instead: `chat_store::entries_before` reads at most 100 entries or about 2 MB
  per query, newest first, and `tools::history_search` loops over it, so other queries get the
  connection in between, and stops after 64 MB, saying so. `chat_store` has the three queries
  (`compacted_before`, `entries_before`, `entries_from`); the matching and formatting are in
  `tools.rs`.
- **The end-to-end run** is the harness test
  `chat::tests::after_a_compaction_the_history_tools_find_and_read_what_it_took_out`: the real
  turn engine, compaction and tool loop over a scripted model, the same path a QA daemon would
  run. A search finds the compacted message and not the kept one that also matches; a read pages
  and says where to go on; an unknown id is an error; the summary sent ends with the note.
- **Existing chats** get the tools with their next message (a tool their system entry didn't
  freeze writes a fresh one, so that message misses the prompt cache once), and the note with
  their next compaction.

## Phase 2: tool names in namespaces

**Rule.** Every tool is `<toolset>_<verb>`, and toolset ids are lowercase letters only (a test
checks it), so the first `_` always splits them. Tools from MCP servers will be
`mcp__<server>__<tool>`, as pi and Claude Code name them. No built-in toolset is called `mcp`, so
the two can't collide.

| Toolset | Today | New |
|---|---|---|
| files | `list_dir`, `read_file`, `search`, `write_file`, `edit_file` | `files_list`, `files_read`, `files_search`, `files_write`, `files_edit` |
| shell | `shell` | `shell_run` |
| agents | `delegate`, `overview` | `agents_delegate`, `agents_overview` |
| usage | `get_budget` | `usage_openrouter_credits` (the foreman misread `get_budget` as its own budget, `plans/foreman.md`) |
| calculator | `calculate` | **removed** (the roadmap's approved cut; tests move to `history_*`) |
| history | — | `history_search`, `history_read` |

**What must not break.**

- **Chats under way** have the old names frozen in their system entry until their next one.
  `tools::canonical(name)` maps the 9 old names to the new ones, kept for good: 9 lines.
  Everything that looks a tool up goes through it: the toolset, the policy, `Tool::parse`,
  compaction's file lists, the sentinel and the UI's `delegate` link.
- **Machines don't change.** `Op::Run.tool` today carries the model's name (`chat.rs:3947`). It
  will carry the machine's own name for the call (`read_file`, `shell`), taken from the parsed
  `FileTool`/`ShellCall`, so every `director-machine` already installed keeps working. A test
  checks that a `files_read` call reaches the machine as `read_file`.
- **Stored settings.** Migration 35 drops `calculator` from `hidden_toolsets` and `calculate`
  from `tool_policies`, as migration 28 did for Projects, and migration 36 renames the keys of
  `chat_sessions.tool_policies` (numbers as built: 34 is the shared machine models').
- **History is never rewritten.** Old tool calls and results keep the names they were made under.

**Steps.**

1. Structural: route every lookup through `canonical`, with no new names yet. The tests pass
   unchanged.
2. The new names, the aliases, migration 34, and the tests' literals renamed by a script that
   only rewrites exact quoted tool names.
3. Drop the calculator, moving its tests to `history_search`.

## Phase 3: agent types and model tiers (the router/worker split)

**An agent type** is a markdown file with frontmatter, a superset of Claude Code's
`.claude/agents/*.md`, so files people already have work:

```markdown
---
name: committer
description: Commits the working tree's changes in this repo's style. Brief it with what changed and why.
role: worker            # worker (default) or manager
model: fast             # fast | standard | strong (your tiers), provider/model, or inherit (default);
                        # Claude Code's haiku | sonnet | opus read as fast | standard | strong
tools: files_read, files_search, shell_run   # default: the hirer's; never more than the hirer has
---
Read `git log -15 --format=%B` first and write the message the way those are written. Stage only
what the brief names. Never push.
```

- **Where types come from.** The first source holding a name wins:
  1. the chat's folders, `.agents/agents/*.md` and `.claude/agents/*.md`, read in the same
     `Op::LoadContext` round trip as skills (an older machine sends none: serde default);
  2. the team wiki's `agents/` pages (phase 5);
  3. built-ins in the binary: `worker` and `manager` (today's prompts), plus `reviewer`,
     `committer`, `pr-writer` and `ci-fixer`, your example (question 3).
- **The hirer's system prompt** lists each type's name and description, as it lists skills.
  Changes come as context entries.
- **`agents_delegate` gains `type`.**
  - At the hire, the body is read again from its source (the newest version) and stored on the
    child (migration 35: `chat_sessions.agent_type`, JSON with name, source and prompt).
  - The child's prompt is the base prompt, then the type's body in place of the generic role
    text, then Director's own lines: who hired it, and to end with a report. So the report
    contract holds whatever a type says.
- **Tools.** A type's `tools` are intersected with the hirer's. A toolset with none left is
  hidden, and a tool left out of an offered toolset is denied. So a type can never widen what the
  hirer may do.
- **The model.** Resolved in this order: `delegate`'s `model`, then the type's, then the hirer's.
- **Tiers.** `fast`, `standard` and `strong` are each account's choice of three models (table
  `model_tiers`, `GET/PUT /api/models/tiers`, set in Settings → Models, listed by
  `agents_overview`). An unset tier means the hirer's model, and `agents_overview` says so. This is
  pi's virtual model idea, cut to what a hirer needs: a name for a caliber.
- **The context recipe** ("load past PR messages") is the type's own instructions, run with its
  own tools. There is no preloading machinery: a step's output is better chosen by the model that
  reads it. *Rejected:* a frontmatter `context:` list of commands run before the first call.
- **Prompts.**
  - The manager's prompt changes from "Do small jobs yourself" to "hand building to workers of the
    right type and tier; do yourself only what is quicker than writing the brief".
  - The foreman's prompt names the types.
  - Only new system entries get these.
- **Learning which model fits.** `agents_overview` shows each type × model over 30 days: jobs, the
  average cost, and how many ended without a final answer. It is read from data the ledger
  already has. This is the start of allocation that learns. Choosing for the hirer is later.
- **Before this phase:** the refactor that moves `delegate`, `hire`, `brief` and `overview` out of
  `chat.rs` into `agents.rs`.

**Tests.**

- A folder type beats a built-in.
- A type's tools are never wider than the hirer's.
- `model: fast` resolves through the tier, and through the hirer's model when the tier is unset.
- The child's system entry holds the type's body and Director's report lines.
- An older machine's context without types still loads.
- Claude Code's model names map to tiers.

**End to end.** Free on the QA daemon: the foreman hires a `committer` in a temp git repo with a
scripted model. Its system entry and tools are checked, and so is its commit, which the scripted
model makes through `shell_run`.

## Phase 4: the team wiki

**Options.**

- (a) **Pages in the database, per team.** Always reachable, shared by a team whatever machine
  each member uses, and shown by the web app without a machine.
- (b) A git folder on a machine. Versioned for free and editable in any editor, but only while
  that machine is online, and not shared across members' machines.
- (c) Embeddings and vector search. *Rejected:* pages are few and short, and agents find things
  with a regex as well as they do in code. That is Karpathy's "LLM wiki" pattern: an index page,
  linked pages, and the model keeping them current.

**Pick (a)**, with export to a folder later.

**Schema** (migration 36):

```sql
CREATE TABLE wiki_pages (
    id         INTEGER PRIMARY KEY,
    team_id    INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    path       TEXT NOT NULL,        -- lowercase segments [a-z0-9._-] joined by '/', <= 200 chars
    text       TEXT,                 -- NULL: deleted (its history stays)
    revision   INTEGER NOT NULL CHECK (revision >= 1),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (team_id, path)
) STRICT;
CREATE TABLE wiki_revisions (
    page_id    INTEGER NOT NULL REFERENCES wiki_pages(id) ON DELETE CASCADE,
    revision   INTEGER NOT NULL,
    text       TEXT,
    user_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,          -- a person's edit
    session_id INTEGER REFERENCES chat_sessions(id) ON DELETE SET NULL,  -- an agent's
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (page_id, revision)
) STRICT;
```

- **Limits.** 64,000 characters a page, 2,000 pages a team, the newest 200 revisions of each.
- **Tools.** The `wiki` toolset, in the chat's team: `wiki_list {prefix?}`,
  `wiki_read {path, offset?, limit?}`, `wiki_search {pattern, prefix?}`,
  `wiki_write {path, content}` and `wiki_edit {path, old_text, new_text, replace_all?}`.
  - Reading and editing behave as the file tools do. The edit matching is
    `director_machine::file_tools`' own, made public rather than copied.
  - Each write is one transaction: a page and a revision.
- **API.** `GET /api/teams/:id/wiki?prefix=`, and `GET/PUT/DELETE /api/teams/:id/wiki/page?path=`.
  A `PUT` names the revision it edited, and a stale one is a 409, so two people editing don't
  overwrite each other silently. `GET .../revisions` gives the history. Any member of the team may
  read and write.
- **The web app.** A Wiki page: the list by prefix, a page as text with an editor, and the
  history with who changed what, an agent's edit linking to its chat. Markdown rendering waits:
  the app renders no markdown today, and model text is shown as plain text on purpose.
- **What every chat is told.**
  - The team's `index` page (at most 8,000 characters) goes in the system entry, as instruction
    files do.
  - It is labelled as the team's shared wiki: material to consult and keep current.
  - Its changes come as context entries. The same machinery compares their SHA-256.
- **The learning loop.** Role prompts ask the foreman and managers to file durable knowledge
  (decisions, how-tos, gotchas) and keep `index` current. Workers say in their report what they
  filed.

**Tests.**

- A page's revisions and their attribution.
- The 409 on a stale revision.
- A member of another team gets a 404.
- The limits.
- The index enters the system entry, and its change comes as a context entry.
- `wiki_edit` matches as `files_edit` does.

**End to end.**

- Free: one chat writes a page and updates `index`, and a new chat's system prompt holds the
  index.
- In the browser: the page shows, an edit there makes a revision, and the history names the agent
  and the person.

## Phase 5: self-knowledge and self-extension

Data, not code, on the server. Code only on the user's own machines, with the owner in the loop.

- **Its own docs.**
  - A short agent manual, `docs/manual/*.md`, is built into the binary and shown as read-only
    wiki pages under `director/`. Every team sees them, and `wiki_search` and `wiki_read` reach
    them. No new tool.
  - The pages cover roles and hiring, the agent-type and skill formats, wiki conventions, tool
    names, budgets and limits, and compaction and recall.
  - A test parses every example in the manual with the real parsers, so the manual can't drift
    from the code.
- **The team library.**
  - Wiki pages `agents/<name>` are the team's agent types, in the same format.
  - Pages `skills/<name>` are its skills: the model sees each one's name and description and reads
    it with `wiki_read`.
  - Both are read when a message is stored, with no machine needed.
  - So an agent makes a new kind of subagent by writing a page, and makes a repo-specific one by
    writing `.agents/agents/x.md` in its folder.
- **Guard.** An agent's write to `index`, `agents/*` or `skills/*` always asks the user, as a
  write to a protected file name does. Those pages change what every agent in the team is told.
  People edit them freely, and every revision names who made it.
- **Plugins as code: not on the server, ever.** A tenant's code would run beside everyone else's.
  The next step, its own plan, is MCP servers on machines:
  - the machine's owner lists them in the machine's own config, which the lock guards;
  - `director-machine` runs them over stdio;
  - their tools appear as `mcp__<server>__<tool>`, offered directly or found by a search, as pi's
    exposure levels do.

  An agent can write an MCP server, but only the owner can switch it on. That is the human in the
  loop for code that runs with their permissions.

**Tests.**

- The manual's pages list and read, and can't be written.
- A team type is hired.
- A folder type beats a team type.
- An agent's write to `agents/x` waits for the user, and a person's doesn't.

## What else, from pi and elsewhere (not in this plan, in my order)

1. **MCP on machines** (above). pi now has MCP built in, with `mcp__server__tool` names and
   direct, deferred or code-mode exposure. It is the ecosystem's plugin interface. Built
   2026-11-17: `plans/mcp-on-machines.md` (stdio servers, tools only, asking by default).
2. **Wake timers.** A turn may end with "wake me in N minutes", or when a command on a machine
   exits. A CI agent then waits for free instead of holding a 10-minute `shell` call. Scheduled
   agents follow, such as a nightly wiki lint, as in Karpathy's pattern.
3. **Claude Code and Codex as workers**, over their stdio protocols. These are the subscription
   supply in ARCHITECTURE.md's "Runtime adapters".
4. **Fallback across supplies.** Retry the same model through another provider when one is down,
   as pi's routers get the `failed` call. Tiers can list a fallback.
5. **A worktree per parallel worker.** A manager can do it today with `git worktree add` through
   `shell`. It would become a `delegate` option once it's common.
6. **Notifications** when an agent waits for you.
7. **Deferred tools** once a chat has over about 30, as pi's `deferred` and Anthropic's tool
   search do. They fit the frozen tool list, because it doesn't change.
8. **Code mode** (pi): the model writes a script that calls tools in a sandbox, for fan-out tasks.
   It needs a JS engine, a new dependency, so it comes later.
9. **Markdown rendering** in chats and the wiki.

Related: `plans/shared-machine-models.md` (another session's draft, not mine) shares a machine's
models with a team. It is supply-side, and touches none of the above.

## Open questions (my pick first)

1. **Order.** *Pick:* 0 → 1 → 2 → 3 → 4 → 5, each phase its own commits and its own approval
   before a deploy. *Else:* names (2) first. Recall (1) goes first only because it gives the
   calculator's tests a home.
2. **Recall scope.** *Pick:* the chat's own branch. *Else:* also the chats of agents it hired.
   That helps a manager check a worker's work, but works against keeping each context small.
3. **Built-in types.** *Pick:* ship `reviewer`, `committer`, `pr-writer` and `ci-fixer`. *Else:*
   only `worker` and `manager`, with the rest left to folders and the wiki.
4. **Wiki storage.** *Pick:* the database, per team. *Else:* a git folder on a machine.
5. **Library writes by agents.** *Pick:* always ask. *Else:* allowed like other pages, with the
   history as the guard.
6. **Tier names.** *Pick:* fast, standard and strong. *Else:* small, medium and large.

## Risks

- **A shared wiki is shared memory, so it can carry prompt injection.** A misled agent can write
  instructions that other members' agents then read. A team already shares keys, so it is a trust
  boundary. The mitigations: library and index writes ask, every revision names its writer, and
  the index is labelled as material.
- **Renaming tools changes what models see** in new chats. Old chats keep working through the
  aliases, and machines see no change.
- **The index costs prompt tokens** in every chat with a wiki: at most about 2,000, and cached.
- **Types from repos are untrusted text,** like AGENTS.md. A type can't widen its hirer's tools,
  and the sentinel still reviews every shell command.
- **A misconfigured tier spends more,** within the budgets, which still bound every call.

## Rollback and observable changes

- **Rollback.** Each step is one `git revert`. Migrations 35 and 36 rewrite stored tool settings
  (the calculator dropped, policies renamed), so a rollback after they are deployed means
  restoring the pre-upgrade snapshot `upgrade.sh` takes, as with every migration. Later phases'
  migrations (37 on) only add.
- **Observable changes:**
  - new tools (`history_*`, `wiki_*`), the renames, and Calculator gone;
  - routes `/api/models/tiers` and `/api/teams/:id/wiki...`;
  - the Wiki page, and tiers in Settings → Models;
  - TS bindings: new types for tiers, pages, revisions and agent types, plus `Session.agent_type`;
  - prompts: the manager's and foreman's role text, the index, and type lists, in new system
    entries only.
- **No new dependencies.** FTS5 isn't used, and `regex` is already in the build.
