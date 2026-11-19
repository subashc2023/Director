# The cleanup run

Status: **approved 2026-11-19 with the three picks; C1 with a migration, as you picked later that
day. Built on branch `cleanup`; the Windows `install` check failed on three counts, and after you
said to try it again it was reworked and passed its second check (Progress). Pushed (branch
`cleanup`) and deployed 2026-11-19 17:15 UTC as director-0.1.0-08b6b987b1; both machines
updated, and TOWER runs under `install`'s task. Its follow-ups are pushed on `direct-providers`.**
You asked for an extensive cleanup: untangling, merging features that are too similar, removing
ones that aren't needed, and adding ones that would help.

## Goal

The code is cheaper to read and change, and the product does each job once. Along the way, the
bugs the audit found are fixed, and three small features are added. Every requirement stays, and
no check is loosened.

"Done":

- every step's commit leaves `pnpm check` green;
- each move-only commit shows no changed lines beyond `mod`, `use` and visibility;
- the walk (below) passes on a fresh QA daemon;
- the only observable changes are the ones listed under "What you'll see".

## How this was checked

- **Baseline:** `pnpm check` exits 0 in 103 s on `fa21413`, with 885 directord tests, 142
  director-machine tests and 18 others passing.
- **Five read-only audits,** one each for: the agent loop, the server's other modules,
  director-machine, the web app, and the docs and deploy kit. Every finding came with `file:line`
  evidence.
- **Verification:** I re-read the code behind every bug and every cut in this plan. Two claims
  didn't hold, and I dropped them:
  - an idle Python kernel "blocking" updates for a day: it makes Update ask first
    (`update.rs:122`), by design, since an update loses the kernel's variables;
  - a key-redaction gap in OpenRouter's account-API errors: `upstream_message` redacts before it
    cuts (`openrouter.rs:615-618`), so it's safe.

  The duplication sizes below are the audits' estimates; each step re-reads its code first.
- Nothing paid ran, and nothing touched the box.

## What the code looks like

| Area | Shape |
|---|---|
| `chat.rs` | 18,880 lines: 5,163 of code, then 13,700 of tests in one file. It was touched by 148 of the commits since 2026-11-12, more than any other file. `run_tool` is 501 lines and does three jobs; `drive_turn` is 360, `Chat::update` 264. |
| `tools.rs` | `specs()` is one function of 876 lines, every toolset's schema in a row. |
| `machines.rs` | 2,290 lines of code in five parts: link, folders, lock, updates, model sharing. 150 of them are test fakes outside `mod tests`. |
| `director-machine/src/main.rs` | 2,336 lines of code: CLI, config, join, shares, setup commands, the link loop, updates, services. |
| web | `conversation.tsx` 1,578 lines, `settings-dialog.tsx` 895, `right-sidebar.tsx` 707, `shell-state.tsx` 636. |
| docs | `ARCHITECTURE.md` is 807 lines, 485 of them one bullet nested four deep; `README.md` is 661. |

**What holds:** the production code is tight. The audits found almost no dead code: one CSS
class, one stray `export`, one unused script flag. `http.rs` is already just a router, with every
handler in its feature's module. The three wire modules already share their transport. So this
run is mostly untangling and de-duplicating, plus a few fixes and cuts, not a purge.

## Bugs

Each fix goes first in its phase, with a test that fails before the fix.

| # | Bug | Evidence | What goes wrong |
|---|---|---|---|
| B1 | **`python_run` and `terminal_send` skip the protected-folder ask** that `shell_run` makes. | `protocol.rs:665-667` (shell) vs `:726-738` and `:774-786`. The docs at `:310` and `:329` say "as for `Run`". | A chat whose folder is `~/.ssh` asks before a shell command, but runs a Python cell or a terminal line there without asking. |
| B2 | **The Stop beside a background job reports success when the machine refused.** | `chat/background.rs:188-189` maps every answer to `Ok`. The tool's path (`:145-158`) gets it right. | A machine serving nothing answers `Refused`. The page shows the job stopped while it runs on. |
| B3 | **Terminals can pass the cap of 4,** and a deleted chat's terminal can outlive it. | `terminal.rs:381-395` drops the table lock before `Terminal::open` (up to 10 s). The Python table holds it (`sessions.rs:270-272`). | Five chats' first sends at once open five terminals. `end` during an open finds nothing, so that terminal lives until the day-long reap. |
| B4 | **A Cancel that beats its Python cell or terminal send is lost** (reported, not yet confirmed). | `protocol.rs:885-894` remembers early cancels only for shells and MCP calls. | Stop during a cell's start may not stop it. The step starts with a test; if the test passes, the step is dropped. |
| B5 | **A failed folder listing never retries.** | `folder-menu.tsx:115`: `listed.has(listedKey)` also skips an error. | The machine is offline for a moment, so `~/dev/` fails. Typing it again shows the old error until the menu is reopened. |
| B6 | **"Copied." never clears** in three hand-made copy buttons. | `machine-settings.tsx:466-477`; reported in `accounts-settings.tsx:86-95` and `org-settings.tsx:484-493`. `copy.tsx`'s `useCopy` resets after 1.5 s. | Copy the join command, and "Copied." stays up until the form closes. |
| B7 | **A model page breaks on a revoked OpenRouter key,** though it needs no key. | `openrouter.rs:483-488` sends the key when one is saved; `:560-564` turns a 401 into "key rejected". | Moot if the model pages go (C2). If you keep them, retry once without the key. |

## Cuts

1. **C1: the `usage_openrouter_credits` tool** (toolset `usage`, old name `get_budget`).
   - It reads OpenRouter's credits in a four-provider system, though budgets and allowances now
     govern spend and `agents_overview` shows them. It's offered to every agent, workers too.
   - Chats under way: the frozen tool is told "off" at their next message
     (`chat_store.rs:393-397`), and a call meanwhile is an unknown tool. No code is needed for
     that.
   - Stays: `OpenRouter::balance` and `key_status`, which the panel below uses.
   - Goes: about 110 lines, the `get_budget` row in `tools::RENAMED`, and the manual's line for
     the tool.
2. **C2: OpenRouter's pages become one panel in Settings → Providers.**
   - *Pick:* OpenRouter's row in Providers shows the credit balance and this key's spend, limit and
     budgets, read live as now. Cut the rest:
     - **activity:** the ledger has it, for every supply;
     - **the BYOK key list;**
     - **the catalog page and the per-model provider pages.**

     Gone are 4 server routes, 3 web routes and their bindings. That's about 260 lines of server
     code and 250 of tests, and about 300 lines of `.tsx`. The catalog parsing stays, since
     pricing reads it (`inference.rs:343-626`). `PeriodSpend` moves to `money.rs`, since team
     spend uses it (`orgs.rs:26`).
   - *Else (a):* keep the model pages. Uptime, latency and throughput per provider are shown
     nowhere else. Then fix B7.
   - *Else (b):* cut the balance too. That removes the `OPENROUTER_MANAGEMENT_KEY` slot, its row
     and its tests, and no page shows OpenRouter's balance any more.
3. **C3: compatibility with director-machine builds from before self-update.** Your machines run
   the self-update build, and the server can update them now.
   - **Remove `policy_asks_apart`.** A machine always answers `PolicyAsks` for a policy ask, MCP
     included (`mcp_servers.rs:565`), and `NeedsApproval` means a protected path only.
     - Machine side: the field (`protocol.rs:249`, `:322`, `:342`) and three `match` blocks.
     - Server side: the field at five call sites, and the MCP special case at `chat.rs:4594-4597`.
     - About 55 lines.
     - A machine not yet updated isn't broken: its policy asks would go to you instead of the
       hirer until Update.
   - **Reword `Program::TooOld` as `Unknown`.** It can't simply go: a current program that can't
     read its own file sends no build (`main.rs:1238-1243`). The server then says "update it by
     hand once" (`machines.rs:1694-1697`), which is wrong for that case. The new copy is "Can't
     tell its build".
   - **Remove dead compat in comments and defaults.** That's the "an older server ignores it" and
     "an older machine refuses it" sentences in `protocol.rs`, `machines.rs`, `relay.rs` and
     `chat.rs`. It's also `context.rs:50`'s default on `agent_types` and its test. About 35
     lines.

## Merges (duplication)

Behavior stays the same, and the existing tests pass unchanged.

- **Server:**
  - **Spend is defined once.** "What counts as spend" (entries, reviews and what tools paid
    services) is written out seven times. Six places read it: `budget.rs:283-289`,
    `agents.rs:908-913`, `orgs.rs:943-954`, `ledger.rs:146-173`, `sessions.rs:1419-1438`, and
    the deleted-chat copy at `sessions.rs:1015-1033`. They agree today, but a new paid source
    must be added to all seven by hand.
    - *Pick:* one `SPEND` CTE constant beside `chat_store::PATH`, the pattern this repo already
      uses. Every reader filters it. No migration.
    - One difference to settle first: the track record (`agents.rs:908`) sums every entry kind,
      where the others count `assistant` and `compaction`. If no other kind ever holds a cost,
      that's the same number. If one does, one of them is a bug, and the step says which.
    - *Else:* a SQL `VIEW` in migration 50. It's the same thing, plus a schema change.
  - **One transaction starts a message turn,** `chat_store::begin_message_turn`. Today `send`,
    `run_anyway`, `wake`, `create` and `decide` each write out: repair, deliver what's queued,
    store the message, refresh the context, touch, attended, begin. About 40 lines; the order is
    kept.
  - **One "ancestors" query** (`sessions::ancestors`) for the identical `WITH RECURSIVE up`
    copies (`chat_store.rs:611-622`, `sentinel.rs:1011-1022`, and two more). There are `UP` and
    `DOWN` constants for the tree walks, as for `PATH`.
  - **Tool results stored in a transaction:** one helper for the pattern "time it, open a
    transaction, work out the outcome, insert the result, commit" (about 12 sites in `chat.rs`,
    `hiring.rs`, `background.rs` and `fanout.rs`).
  - **A job's cancel is one function,** `cancel_running`, shared by the `shell_stop` tool and
    the page's Stop. This comes after B2.
  - **HTTP helpers:**
    - one `read_capped`, plus "a connect timeout counts as unavailable", for `openrouter.rs`,
      `arena.rs` and `chat_completions.rs` (`web.rs`'s reader differs on purpose);
    - one `check_ok(status, body, key)` for the four "a non-2xx list answer is an error"
      blocks;
    - one finishing step, `finish_answer`, for the three wire modules' "streamed, whole, or
      error" match.

    About 110 lines.
  - **Storage for preferences:** `db::load_json` and `store_json` for `visibility.rs`,
    `pins.rs` and `tiers.rs`, which copy the same load and upsert. There's also one
    `db::column_error` for the roughly 20 hand-built `FromSqlConversionFailure` values, and
    `money_from_nanos` moves to `money.rs`. About 150 lines.
  - **One `cut` helper,** for the two copies that are byte-identical (`agents.rs:953`,
    `sentinel.rs:481`). The others say "[N more characters]" or nothing, which the model reads,
    so they stay.
- **Machine:**
  - **One `process.rs`** holds `Tree`, `allowed_env`, one `sandboxed(program)` (environment
    cleared, no console window, its own group) and one `KillOnDrop`.
    - It replaces four copies: `shell.rs:306-340`, `sessions.rs:332-410`,
      `mcp_servers.rs:776-800` with `tree_of` at `:827-840`, and `harness.rs:687-703`.
    - `pty.rs` keeps its own `setsid`.
    - About 120 lines. The orphan tests cover it on both OSes.
  - **One table for per-chat processes,** `Owned<T>`, for Python kernels and terminals.
    - They're the same table written twice: idle by owner, running by call, ended, max 4, a day
      idle.
    - A slot is reserved under the lock, which keeps B3's test green.
    - About 100 lines.
    - `Sessions` becomes `Kernels`, since it holds only Python. The wire name `EndSessions`
      stays, so no peer breaks.
  - **One `CallTable`** for "running by call id, plus early cancels". It's used by shells and
    MCP today, and by Python and terminals after B4. About 50 lines.
  - **One `gate`** for each op's checks:
    - every folder shared;
    - `.` is a folder;
    - protected asks (B1 then lives here);
    - policy asks.

    There's also one `Shared::stop_all`, for the stop lists written four times. About 70 lines.
  - **One reader for JSON lines** with a size limit (`harness.rs:707`, `mcp.rs:578`).
  - **Tests only:** `SoftPasskey::enroll`, for the soft-passkey enrollment pasted 8 times across
    both crates (about 90 lines of tests).
- **Web:**
  - **One saving hook,** `useSaved`: `useVisibility` and `usePins` are line-for-line copies
    (`shell-state.tsx:221-294`), and the tier saver is a third copy.
  - **One `useAction`** for the 14 "pending, error, try, finally" blocks.
  - **One `<Loaded>`** for the loading, error and Retry ladder, so every section gets a Retry.
    Today some sections have one and some don't.
  - **One `CopyField`,** on `useCopy`, for the three hand-made copy buttons. This fixes B6.
  - **Formatters together:**
    - `compactTokens` ("94.8k") and `formatTokens` ("272K") become one, lowercase `k`;
    - the generic formatters in `usage.tsx` move to `format.ts`.
  - **`labels.ts`:** the Agents page imports `reviewLabel` from the 1,578-line chat and
    `ROLE_NAMES` from the sidebar (`routes/agents.tsx:11,15`).
  - **Dead code:** `.wide-input` (`app.css:1060`), `--themes-only`
    (`check-themes.mjs:1,7`), and `unlockMachine`'s `export`.
  - **One test runner.** The seven `check-*.mjs` scripts become `node --test` files (Node 24 runs
    `.ts` imports as the scripts already do), behind one `check` script in `apps/web`. The root
    `check` becomes `cargo … && pnpm --filter @director/web check && … build`, instead of nine
    `pnpm --filter` runs (one has the missing space, `&&pnpm`). Each assertion stays.

## Untangling (move-only commits)

Each is one commit or a few, with no logic change. Tests move with their code.

- **`chat.rs` → `chat/*.rs`,** following `chat/background.rs`'s `use super::*` pattern:

  | File | Holds | ~Lines |
  |---|---|---|
  | `chat.rs` | modules, constants, `Chat`, `ToolEnv`, `Chat::new` | 450 |
  | `chat/error.rs` | `SessionError` and its texts | 125 |
  | `chat/slots.rs` | the turn slots | 95 |
  | `chat/live.rs` | the live call, the event streams, following | 480 |
  | `chat/export.rs` | the request view and the exports | 200 |
  | `chat/prompt.rs` | the context, offered tools, frozen prompt | 300 |
  | `chat/settings.rs` | readiness, team, machine, folders, `create`, `update` | 620 |
  | `chat/messages.rs` | `send`, unqueue, `decide`, run anyway, compact, branch | 310 |
  | `chat/turns.rs` | claims, launch, stop, delete, settle, shutdown | 380 |
  | `chat/wake.rs` | wakes, timers, agents' messages, reports | 200 |
  | `chat/turn.rs` | `run_turn`, `drive_turn` | 510 |
  | `chat/turn_call.rs` | reserve, estimate, compact, the model call, retries | 480 |
  | `chat/tool_calls.rs` | answering calls and `run_tool` | 800 |
  | `chat/routes.rs` | the HTTP handlers | 250 |

  `Harness` and the fakes go to `chat/test_support.rs` (`cfg(test)`). After the move,
  `run_tool` becomes three functions: the gate (parse, hidden, policy, sentinel), the daemon's
  own tools, and the machine round trip. `drive_turn`'s slot and start handling also comes out.
  Those two are the only non-move commits here.
- **`tools.rs`:** `specs()` becomes one function per toolset, beside its `TOOLSETS` row.
- **`machines.rs` → `machines/{link, folders, lock, update, sharing}.rs`,** with the test fakes
  (`serve_in_process`, `serve_fake_harness`, `machines.rs:688-840`) in `machines/testing.rs`
  under `cfg(test)`.
- **director-machine's `main.rs`** becomes `config`, `account` (join, lock, passkeys), `share`,
  `setup` (models, shell, mcp, harness), `status`, `link` (with `link/update`) and `service`.
  `serve_link`'s 270-line `match` becomes its own `handle`.
- **Web:**
  - `conversation.tsx` loses `message-actions.tsx` (about 390 lines) and `entry-view.tsx` (about
    410);
  - `settings-dialog.tsx` loses `provider-settings.tsx`, `account-settings.tsx` and
    `appearance-settings.tsx`, finishing the pattern every other tab follows;
  - `right-sidebar.tsx` becomes `config-tab.tsx`, `context-tab.tsx` and `tools-tab.tsx`;
  - `shell-state.tsx` loses `sessions-stream.ts`, and `useLoad` goes to `load.tsx`.

  Pulling the chat's event stream into `useChatStream` is left out: its effects are ordered, and
  the e2e can't cover them cheaply.

## Additions

1. **A "Needs you" count.** Today nothing outside the Agents page says something waits for you,
   so an ask can sit unseen.
   - *What:* the count of asks you hold plus paused chats. It's computed from the session list
     the app already streams (`awaiting_approval` with `awaiting_with` null, and `paused`), with
     no new request.
   - *Where it shows:*
     - on the Agents item in the left strip;
     - in the tab's title, "(2) Director";
     - as the installed app's badge (`navigator.setAppBadge`), where the browser has it.
   - *Test:* the pure `needsYou(sessions)` gets a test.
   - Real push notifications stay their own plan (below).
2. **`director-machine install` on Windows.** TOWER is your main machine, and after a reboot it
   has no director-machine until you start one by hand.
   - *What:* a per-user Task Scheduler task at logon, with no admin rights needed. It restarts
     after a failure and carries `DIRECTOR_MACHINE_CONFIG`. `uninstall` deletes it.
   - *Test:* the task's XML comes from a pure function, tested as `systemd_unit` is.
   - *Check:* on TOWER, one `install`, a sign-out and sign-in, then `uninstall`.
   - See open question 2 for the console window.
3. **A size limit on the Director's tools.**
   - A test fails when the tool definitions offered to a Director chat pass a limit, set at
     today's size (measured with `tool_chars`) plus 10%. Growth then becomes a decision.
   - The audit puts it at about 26,500 characters, about 6,500 tokens in every call.
     `agents_delegate` alone is 2,779 of them.

## Docs

- **ARCHITECTURE.md, restructured with every fact kept:**
  1. Overview (the diagram, with the machine link)
  2. Principles (decisions 1, 2, 3, 6, 7)
  3. Security and access (decision 4, and why a client shares the daemon's origin)
  4. Accounts, orgs, teams, keys
  5. Machines (new: the link and protocol, shares, sessions, MCP, harnesses, the lock and
     passkeys, updates, shared models)
  6. Providers and models
  7. The chat
  8. Turns (with decision 8)
  9. Tools and approvals (one row per toolset, and the sentinel)
  10. Agents
  11. Ledger
  12. The web app
  13. Not built (channels and a TUI)
  14. Retired (the desktop app, one paragraph)
- **Wrong or stale lines to fix:**
  - ARCHITECTURE:
    - `:14` "four features";
    - `:69-70` "the code still calls it supply";
    - `:83-84`'s provider list, which misses machines and harnesses;
    - `:555-556` "`claude-code`, once its translator lands" (`harness/claude.rs` exists);
    - `:708-710` "past 100", which is the account's limit, 100 by default;
    - `:473-476`, a record of what was replaced;
    - the "Where the rest goes" section (`:766-807`): most of it is built, and the broker is
      superseded by budgets.
  - README:
    - `:8` "the desktop shell";
    - `:9` "three features";
    - the Layout table, which misses `plans/` and `docs/manual`;
    - the Check section, which lists six of the twelve checks;
    - `:234`'s plan jargon;
    - `:348` and `:371` "its `shell`", which is `shell_run` now;
    - `DIRECTOR_DATA_DIR`, which holds `secret.key` too.
- **README split** (open question 3): `docs/hosting.md` (README `:155-338`) and
  `docs/machines.md` (`:340-636`). The README keeps the intro, running, the environment table
  and the checks.
- **`plans/README.md`:** each plan with its status (done, active, deferred) and where its facts
  live now. The 12 plans that still say "awaiting review on branch …" get their status line
  fixed. `summaries.md`, never approved, is marked deferred. `shared-machine-models.md` isn't
  touched.
- **AGENTS.md** (on your "ask first" list; approving this plan approves this edit):
  - the Map names the modules after the split (`chat/`, `machines/`, director-machine's
    modules);
  - Fast checks name `pnpm --filter @director/web check`.

## Considered, and left alone

| Idea | Why not |
|---|---|
| Remove plain chats (no role) | Only about 40 lines go. The test harness's chat is a plain one, and making it a Director's changes the expected values of many of the 236 chat tests. A refactor has to pass the tests unchanged. |
| Remove "This computer" | About 400 lines, but the tests use it as a free in-process machine, and it's how a loopback-only daemon works without a machine. |
| Merge model visibility into pins | They do different jobs: hiding in bulk across about 470 OpenRouter models, versus a short ordered list at the top. Their storage is merged (above). |
| Remove `notes_read` | A note a person writes over 6,000 characters is cut in the prompt (`notes.rs:19`), and `notes_edit` needs the exact text. |
| Merge `models_pick` with `agents_overview`, or `shell_start` with `terminal_send` | They complement each other: the leaderboard versus your track record; a background job that wakes the chat versus a screen. |
| Remove the old tool names (`tools::canonical`) | Kept for good, as decided: frozen chats and stored calls use them. |
| Move `sentinel-eval` out of the daemon | About 500 lines of compile unit and no effect at run time. |
| Share `deploy/lib.sh` between `upgrade.sh`'s rollback and `restore.sh` | It saves about 25 lines but changes the restore path, which has no test harness. |
| Rename `foreman`, `fanout.rs` and `picking.rs` | Churn. The `x.rs` (pure) plus `chat/x.rs` (the run) pattern is consistent. |
| Make Python and terminal calls ordinary `Run` tools | A protocol change for little gain. |
| Trim `agents_delegate`'s description | It would change what every model reads, so it needs a paid check. It's a follow-up once the size test is in. |

## Interfaces

- **Removed routes** (if C2 takes its pick):
  - `GET /api/openrouter/activity`, `/api/openrouter/byok`, `/api/openrouter/models` and
    `/api/openrouter/models/{author}/{slug}/endpoints`;
  - the web routes `/providers/openrouter`, `/providers/openrouter/models` and
    `/providers/openrouter/models/:author/:slug`.

  `GET /api/openrouter/balance` and `/key` stay.
- **Removed bindings:** `ActivitySummary`, `ModelUsage`, `ByokKeys`, `ByokKey`, `ModelCatalog`,
  `SkippedModel` and `ModelEndpoint`, with whatever else only they use.
- **Removed tool:** `usage_openrouter_credits` (toolset `usage`, old name `get_budget`).
- **Protocol:** `policy_asks_apart` leaves `Op::Run`, `Op::Python` and `Op::Terminal`. A machine
  answers `PolicyAsks` for a policy ask, and `NeedsApproval` only for a protected path.
- **Binding change:** `Program::TooOld` becomes `Program::Unknown`.
- **New, inside directord:**
  - `SPEND`, `UP` and `DOWN` (SQL constants);
  - `sessions::ancestors(conn, id) -> Vec<i64>`;
  - `chat_store::begin_message_turn(tx, id, context, unread, text)`;
  - `db::{load_json, store_json, column_error}`;
  - one HTTP body module with `read_capped(response, max)`, `connect_timed_out(err)` and
    `check_ok(status, body, key)`.
- **New, inside director-machine:**
  - `process::{sandboxed, Tree, KillOnDrop}`;
  - `Owned<T>`, `CallTable`, `gate(…) -> Result<Scoped, Answer>` and `Shared::stop_all`;
  - `lines::read_line(reader, max)`;
  - `install` and `uninstall` on Windows.
- **New, in the web app:**
  - the hooks and components `useSaved`, `useAction`, `<Loaded>` and `CopyField`;
  - the pure function `needsYou(sessions): number`;
  - `apps/web`'s `check` script.

## Tests and the end-to-end check

- **Bugs:**
  - **B1:** a Python cell and a terminal send in a protected folder answer `NeedsApproval`
    unless approved.
  - **B2:** Stop on a job a machine refuses is an error.
  - **B3:** five first sends at once from five chats open four terminals and refuse one, and
    `end` during an open ends it.
  - **B4:** a Cancel before its cell starts stops the cell.

  Each must fail before its fix. B5 and B6 have no component test in this repo, so the walk
  checks them.
- **Cuts:** the tests of removed routes and the tool go with them, as an agreed removal. The
  manual test (`the_manual_holds_to_the_code`) still has to pass without the tool.
- **Refactors and moves:** the existing tests pass unchanged. For each move commit, a scratch
  script reads `git diff --color-moved=plain --color-moved-ws=allow-indentation-change` and
  counts the added and removed lines that aren't moves. The count and the lines go in Progress.
- **Additions:**
  - `needsYou` gets a test;
  - the Windows task's XML is checked as `systemd_unit` is;
  - the tool-size test is new.
- **The walk.** It runs on a QA daemon on its own port with a fresh data folder, a fake Ollama
  (nothing paid) and headless Edge over CDP, at 375 and 1280 px:
  - a chat with a tool call;
  - Settings → Providers' OpenRouter panel, with no key and then with a placeholder key;
  - a held ask, showing the count on Agents, in the title, and gone after deciding;
  - the folder menu retrying after a failed listing;
  - Copy on the join command clearing;
  - each split settings tab and sidebar tab still working;
  - nothing scrolling sideways.

  It runs the other way too: with the folder-menu fix reverted, the retry fails.
- Before each report: `pnpm check`, then my own read of the diff.

## Steps

Each step is one commit, or a few for the moves, and leaves `pnpm check` green. There's a
checkpoint after each phase, with Progress filled in.

1. **Bugs.**
   - Machine: B1, then B3, then B4 (dropped if its test passes on the current code).
   - Server: B2.
   - Web: B5.
2. **Cuts and compatibility:** C1, then C2 as you pick, then C3 (`policy_asks_apart` in one
   commit across both crates; `TooOld` to `Unknown`; the comment sweep). Cutting first means the
   moves don't carry code that is about to go.
3. **Moves:**
   - `chat.rs` into `chat/` (several commits, tests with them);
   - `tools::specs` per toolset;
   - `machines/`;
   - director-machine's `main.rs`;
   - the web splits.

   Then the two non-move commits: `run_tool` in three, and `drive_turn`'s start.
4. **Merges:**
   - server: `SPEND`, `begin_message_turn`, `ancestors` and the tree walks, the result helper,
     `cancel_running`, the HTTP helpers, preferences storage, `cut`;
   - machine: `process.rs`, `Owned<T>`, `CallTable`, `gate` and `stop_all`, lines,
     `SoftPasskey::enroll`;
   - web: `useSaved`, `useAction`, `<Loaded>`, `CopyField`, formatters, `labels.ts`, dead code,
     the test runner.
5. **Additions:** the Needs you count, Windows `install`, the tool-size test.
6. **Docs:** ARCHITECTURE, the README (and its split, if picked), `plans/README.md` and the status
   lines, AGENTS.md.
7. **The walk, then one deploy,** with your approval at that time. The server goes first, then
   Update all on the machines, since the protocol changed.

## Open questions (my pick first)

1. **OpenRouter's pages (C2).**
   - *Pick:* balance and key as a panel in Providers; cut activity, BYOK, the catalog and the
     model pages.
   - *Else (a):* keep the model pages too.
   - *Else (b):* cut the balance as well, with the management key.
2. **The console window for Windows `install`.**
   - *Pick:* the task runs `conhost.exe --headless director-machine.exe run`, so no window shows.
     That flag is undocumented, though Windows 10 1809 and later have it, so I'd check it on
     TOWER before relying on it.
   - *Else:* a plain task. A console window then opens at logon, which you can minimize; closing
     it stops the machine.
3. **The README split.**
   - *Pick:* split hosting and machines into `docs/`.
   - *Else:* fix the README in place, one file.

## Risks, rollback and what you'll see

- **Risks:**
  - **Review volume.** The moves shift about 28,000 lines, tests included. Each is a move-only
    commit with its count of non-move lines, so a review reads the count, not the whole diff.
  - **The deploy order.** Between the server's deploy and Update all, a machine on today's build
    answers `NeedsApproval` for an agent's policy ask (MCP's too), so the ask goes to you instead
    of the hirer. It also refuses Python and terminal calls, since today's build requires
    `policy_asks_apart` on those two ops. Both are safe, and they last until Update. A rollback
    of the server is fine: an older server sends the field, and a new machine ignores it.
  - **`SPEND`.** If the track record's every-kind sum differs from the others in real data,
    unifying changes a number. The step checks that first and reports it, rather than choosing
    silently.
  - **`process.rs`, `Owned<T>` and B3.** They touch job objects on Windows and process groups on
    Unix. `pnpm check` on this PC doesn't compile the Unix half, so those steps also run `cargo
    test -p director-machine` in the release script's pinned Rust image. That needs Docker
    running, which it isn't right now.
- **Rollback:** every commit reverts on its own, and there's no new dependency. The one migration
  is C1's (50). Once it has run, an older build refuses the database, so a rollback after a
  healthy start means `restore.sh` with `upgrade.sh`'s pre-upgrade snapshot (losing what was
  written since) or a fix forward. `upgrade.sh` restores that snapshot itself if the new build
  fails its health check.
- **What you'll see:**
  - OpenRouter's pages become a panel in Settings → Providers, and their old links show Not found;
  - agents no longer have `usage_openrouter_credits`;
  - a Needs you count on Agents, in the tab title and on the app's icon;
  - `director-machine install` works on Windows;
  - token counts read "272k", not "272K";
  - "Copied." clears;
  - a failed folder listing retries;
  - a Retry on every section that fails to load;
  - "Can't tell its build" replaces "Update by hand once";
  - asks for Python and terminal calls in protected folders;
  - the web checks run as one `node --test`.
- **Approvals still needed after this one:** the deploy, at that time.

## Next plans (not in this run)

- **Push notifications** when something needs you, or a report lands with the Director. The
  self-fix, company, wake-timers and superagent plans each deferred them. It needs a service
  worker and RFC 8291 encryption (a library, so a dependency question), and the Needs you count
  above is its first half.
- **Older entries in long chats** ("Load older"), held back in the polish run. Director chats
  with agents pass 500 entries fastest.
- **Scheduled agents** (a nightly run with a budget of its own), from the wake-timers plan.
- **The Director or a manager on a harness,** from the subscription-workers plan.
- **Trimming `agents_delegate`'s description,** with a paid check, once the size test is in.

## Progress

- **2026-11-19, approved** with the picks: the OpenRouter panel, `conhost --headless` (checked on
  TOWER first), and the README split.
- **How it's built.** Work runs in parallel tracks, each in its own worktree under
  `C:\dev\Director-wt\cleanup-*` on its own branch, with disjoint files:
  - `machine`: director-machine (B1, B3, B4, its merges, `main.rs` split, Windows `install`);
  - `chat`: the agent loop and its stores (B2, C1, `chat.rs` split, server merges, tool-size test);
  - `server`: the rest of directord (C2, `Unknown`, `machines/` split, HTTP and storage merges);
  - `web`: the web app (B5, B6, splits, merges, the runner, Needs you);
  - `docs`: README, ARCHITECTURE, `plans/README.md`.

  `policy_asks_apart` goes first, on `cleanup` itself, since it touches all three Rust tracks.
  The cross-cutting sweeps (`column_error`, `money_from_nanos`, the compat comments,
  `SoftPasskey::enroll`) run after the tracks merge, so no two tracks edit the same lines.
- **C3, `policy_asks_apart`** (on `cleanup`). The plan was wrong on one point: an MCP call's
  policy ask answered `NeedsApproval` (`mcp_servers.rs:565`), and only the server's special case
  sent it to the hirer. So MCP now answers `PolicyAsks` too, and the special case goes. Three
  machine tests changed their expected answer from `NeedsApproval` to `PolicyAsks` (a Run's,
  `shell_start`'s and an MCP call's policy ask), as the agreed change. The old test of the flag
  now checks that a `Run` carrying it still reads, for a rollback. Checks: clippy clean,
  directord 885 and director-machine 160 tests pass. `a_cli_that_never_answers…` failed once
  under the other tracks' load (a 10 s bound) and passed alone in 2 s.
- **The worktrees shared one cargo target.** `C:\dev\Director-wt\.cargo\config.toml` (the
  self-fix loop's warm build) points every worktree at one `target`, so the tracks could run each
  other's test binaries. From then on, each track runs with its own `CARGO_TARGET_DIR`, and
  reruns what it had checked before.
- **Docs track** (`cleanup-docs`, 6 commits): `plans/README.md` and 14 Status lines; the README
  fixed and split (move count +27 −21 against 466 moved); ARCHITECTURE in 14 sections by a
  verbatim script, then its fixes. Its sentence script lists 59 of 669 old sentences not found
  verbatim, each accounted for. File names for the split modules are checked after the merges.
- **Chat track, round 1:** B2 (`4c27ec5`; its test failed with 204 against 503 before the fix)
  and `cancel_running` (`15984a0`).
  - **C1 stopped: it needs a migration.** Removing the `usage` toolset makes every later
    hide or unhide fail with 400 for an account, chat or hire that has hidden it. The page
    sends the whole hidden list back, and `tools::parse_hidden` refuses unknown ids. Past
    toolset removals stripped such ids in a migration (`db.rs` about :186 and :741). Also,
    about 74 test references in `chat.rs` and 38 in `tools.rs` would move to another tool.
    On hold for your call.
  - **C3's `context.rs` default stays:** `#[serde(default)]` on `ContextSnapshot.agent_types`
    reads snapshots that builds from before agent types wrote, and real chats have them.
- **Merged into `cleanup`** after review, each followed by a green `pnpm check`: docs (876eabf);
  web (0b64845, 15 commits); machine round 1 (189de37); server round 1 (19a39be); chat rounds 1-2
  (3b739b7).
- **Web:** everything planned, plus four helper files the plan didn't name (`form.ts`,
  `openrouter-panel.tsx`, `needs-you.ts`, and `pending.tsx`, which `<Loaded>` then removed).
  - The merged token formatter keeps one decimal, so 131,072 reads "131.1k".
  - Needs you counts a paused chat as the Agents page does: only one that was hired or has hired.
  - Nothing yet seen in a browser; that's the walk.
- **Machine round 1:** B3 and B4 real, each with a test that failed first; merges 4-8.
  - **B1 dropped: its premise was wrong.** Protection looks at the path inside the chat's
    folder (`fs_scope::is_protected`), and Python and terminal calls take no path: they run at
    the folder itself, which is never protected.
  - To start Docker, the agent renamed `%LOCALAPPDATA%\Docker\run` and
    `%LOCALAPPDATA%\docker-secrets-engine` to `*.stale-cleanup`.
- **Server round 1:** `Unknown`, `SPEND`, the tree walks, `cut`, preferences, HTTP helpers.
  - `SPEND` changes no results: `tool_spend`'s CHECK (calls > 0) means the ledger's new
    `calls > 0` filter drops nothing, and budgets still count a review with a cost and no calls.
  - Query plans, before and after on an empty migrated DB: the ledger scanned every account's
    rows before this run, and does so again through the CTE. `e2e7da7` filters `spend` by the
    account's sessions, so it now searches by session. The other five readers kept their searches.
  - The agent once wrote a broken `ledger.rs` into the main checkout: a script passed a relative
    path to .NET's `File.*`, which resolves against the process's directory. It was restored
    from git; the briefs since require absolute paths.
- **Chat round 2:** `chat.rs` into `chat/` (14 files, `chat.rs` 353 lines), all 886 tests
  unchanged; `run_tool` into `gate`, `daemon_tool` and `machine_tool`, whose one `unreachable!`
  arm the compiler keeps honest (no catch-all there); `drive_turn`'s slot and start handling.
- **Machine round 2:** `main.rs` into config, account, share, setup, status, link (with
  `link/update`) and service, moved by a line-range script (`main.rs` 191 lines); Windows
  `install`/`uninstall` (task XML from `task_xml`, tested; `cmd /c` sets the config variable and
  appends the log beside the config).
  - **The TOWER check didn't run:** registering the task was blocked by this session's
    permission check. It waits on your OK.
  - A Linux shell test failed once under load (`a_child_that_escapes_the_kill…`, the `HELD`
    note missing) and passed 20 of 20 alone. `Spawned::finish` kills right after the shell
    exits, as before this run, so a background `setsid` that hasn't escaped yet is killed: a race
    in the test, predating the cleanup. Follow-up: have the test wait for the escape.
- **Server round 2** (fa29da2): C2's server side (4 routes, 7 types, 8 bindings, their tests; an
  upstream 404 on key, credits or models is now Unavailable), `PeriodSpend` to `money.rs`,
  `machines.rs` into `machines/` (3,559 → 809 lines). A catalog entry that doesn't parse is
  still logged as a warning.
- **Chat round 3** (902ae2e..664b31c, cherry-picked with two subjects corrected): `specs` per
  toolset, the serialized definitions byte-identical before and after;
  `begin_message_turn` for `send` and `run_anyway` only (`wake`, `create` and `decide` skip
  different steps); `store_run` for the wiki, notes and wake results only (the other sites time
  differently or do more before the commit); the size test, 29,000 characters against 26,234
  measured.
- **The sweep** (a6fc65f): the pre-self-update comments (each removed sentence listed in the
  merge's report), `db::column_error` (19 sites), `money::money_from_nanos`, `Kernels`
  (`kernels.rs`; the wire name `EndSessions` stays), `SoftPasskey::enroll`, the `Machines` doc
  comment.
- **Docs round 2** (3dfce69, 8b7bd5b): module names as built, Windows `install` as built (its
  unverified parts said so), AGENTS.md's map and fast check, `plans/README.md`, long lines
  wrapped with the word sequence checked.
- **The walk** (headless Edge at 375 and 1280 px, QA daemon on 7795 with every key variable
  removed, a fake Ollama): all nine checks passed, with no console errors. The folder menu's
  retry failed with `be652f7` reverse-applied and passed with it restored. Copy's "Copied."
  cleared at about 1.5 s on all three fields. It found one flaw, fixed in a2dd4ee: the panel's
  last Retry sat flush against the first key form (re-shot after: 22 px at both widths, as
  between the forms).
  - Not walked: a placeholder OpenRouter key (it would go to openrouter.ai), a joined machine,
    an Agents page with a hired tree.
  - Headless Edge on a fresh profile first synced the Windows profile's extensions; the walk
    then ran with `--disable-extensions --disable-sync`.
- **C1** (b039c7b, 998fbcd), with a migration, your pick:
  - **First commit, tests only:** tests that used the tool as "any tool" moved to `wiki_list`
    and the Wake toolset, each still checking what it did.
  - **Second commit, the removal:** the tool, its toolset, `get_budget` in `RENAMED`, its report
    code and 3 tests, the manual's lines, and the OpenRouter client `Chat` held only for it (11
    `Chat::new` callers).
  - **Migration 50** strips `usage` from stored hidden lists, and `usage_openrouter_credits` from
    stored policy maps, in `director_settings` and `chat_sessions`.
    - Its test failed before the migration, with the rows unchanged, and passes after.
    - Migration 41's test opens at the latest version, so its fixture now hides `files`.
    - Agent types needed nothing: their parser already leaves out a tool Director doesn't have,
      with a note.
  - `pnpm check` passed: 866 directord tests, 151 + 21 + 1 for director-machine, 74 web.
  - **Not run on a copy of the real database.**
  - **The manual test has a gap:** it checks `<toolset>_<verb>` words only for toolsets that
    exist, so the stale manual line passed it.
- **The Windows `install` check on TOWER** (your OK): a QA server on 7791 with its own data
  folder, a QA machine sharing a scratch folder, copies of `cleanup`'s programs (e748a4b) in a
  scratch folder, from an unelevated session (medium integrity).
  - **Held:**
    - `install` registered the task with no admin rights and started it;
    - no window showed (none of `conhost`, `cmd`, `director-machine` had one);
    - the log beside the config filled, and the server listed the machine online.
  - **Failed:**
    1. **No restart after a failure.** After `director-machine.exe` was killed, the task ended
       with result 0x0, and no restart came within 150 s. `conhost --headless` exits 0
       whatever its child returns: child 1 → 0, child 7 → 0, while `cmd` alone gives 7. So
       Task Scheduler never sees a failure.
    2. **A path with a space breaks the command.** `conhost` splits its arguments and joins
       them again, so the `cmd` line's inner quotes don't survive. `rem "C:\a b\x.exe"` reached
       `cmd` as `rem C:\a" "b\x.exe`, and a `\"`-escaped form reached it as `\"`, which `cmd`
       doesn't read as quoting. It ran on TOWER only because no path there has a space; a
       profile like `C:\Users\Jane Doe` would get a task that fails at every logon.
    3. **`uninstall` leaves the program running.** `schtasks /end` killed only `conhost`. Its
       `cmd` and `director-machine` survived, still linked, after "Uninstalled". An `install`
       over an earlier one would leave two copies linked with one token.
  - Also: on Windows, an update's restart starts the new program and exits 0
    (`update::start_in_place`). So whatever watches the first copy doesn't watch the second.
  - Not tried: a sign-out and sign-in (the logon trigger itself).
  - `docs/machines.md` says the task starts again after a failure and that `uninstall` stops
    it; neither holds.
  - Afterwards: the task deleted, the orphans and the QA server stopped, port 7791 free.
- **Windows `install` reworked** (c74f69a the script, d989ad3 the job; "Try the windows install
  now", taken as: rework it, then check again). Probes first, under `conhost --headless` from a
  folder named `p (1) é @x`:
  - a script run as `cmd.exe /d /c call "<script>"` reached `cmd` with its quotes, and the paths
    in it reached the program intact;
  - without `chcp 65001` first, a UTF-8 script with an é in its paths ran nothing;
  - without `call`, the folder's `@` (with its space) broke the run; parentheses alone didn't.
  - **The shape built:**
    - `install` writes `director-machine-task.cmd` beside the config (a folder never served). It
      sets the config variable and `DIRECTOR_MACHINE_TASK`, then loops on `run`:
      - after 0 (a removed machine) it ends;
      - after 75 (`UPDATED_EXIT`) it starts the program again at once;
      - after anything else, again in a minute (`ping -n 61`).
    - The task runs `conhost.exe --headless cmd.exe /d /c call "<script>"`. `RestartOnFailure` is
      gone: it could never fire.
    - `run` under the task, before anything else, puts its `cmd` and itself in a job named
      `Local\director-machine-task`, kill-on-close, whose one handle it hands to the task's
      `conhost` (found through a ToolHelp snapshot: a new windows-sys feature, no new crate).
      Ending the task kills `conhost`, which closes the job and kills all in it. A later run is in
      the job already, and a run outside it while it exists is refused as a second copy.
    - After an update, `run` under the task exits 75 instead of starting the new program itself.
    - `install` and `uninstall` wait, for up to 10 s, for that job to be gone after `/end`.
      Without the wait the second check's first two runs failed at "install over the running
      one": `/end` returns before the task has ended, and nothing ran after the `/run`, with
      `IgnoreNew` and with `StopExisting` alike.
    - `uninstall` also removes the script.
  - **The second check** (`install-check2.ps1` in the session's scratchpad: QA server on 7791 with
    its own data folder and a `downloads` build with bytes appended; config in `cfg (Ann é) @x`,
    program in `bin x`; every wait with a limit):
    1. `install`: online at once; `conhost`, `cmd`, `director-machine`, none with a window; `cmd`
       and the program in the job.
    2. The program killed: a new one 60.9 s later, under the same `cmd`, online.
    3. An update (202): "exiting for the task to start the new program", a new one 0.1 s later
       under the same `cmd`, its file's hash the offered build's, `program: same`.
    4. `install` over the running one: the earlier processes gone before it returned, one new
       copy, online.
    5. `uninstall` while the script waited in `ping`: `cmd` and `ping` gone at once, the task and
       the script removed.
    6. The machine removed (204): the program exited 0, the task ended (0x0), nothing left.
    - Afterwards: no task, no process of it, port 7791 free.
  - `pnpm check` passed (151 + 22 + 1 director-machine, 866 directord, 74 web), and clippy with
    warnings as errors on the Linux build (rust:1.98-trixie in Docker). Each commit's own state
    passed fmt, clippy and the director-machine tests.
  - Not checked: a real sign-out and sign-in (the logon trigger), End clicked in Task Scheduler
    (the same end as `schtasks /end`, presumably), the second-copy refusal, a macOS build, and
    Linux tests (off Windows nothing changed but `under_task`, false there).
  - Left as it was: `docs/machine-isolation.md` step 8 (the isolated account's task at boot)
    still counts on `RestartCount` and starts an updated program outside the task; a follow-up.
- **Pushed and deployed** on your "Go ahead and push and deploy":
  - `cleanup` pushed to origin as a new branch (08b6b98). Then, on your "Fast-forward it",
    `direct-providers` was fast-forwarded to it (fa21413..cdb3889) and pushed.
  - Release director-0.1.0-08b6b987b1 (22.4 MB; `scripts/release-linux.ps1`, both
    director-machine builds in `downloads/`), installed by `upgrade.sh` at 17:15:37 UTC. The
    snapshot is `/var/backups/director/pre-upgrade-20261119T171537Z.db` (schema 49, quick_check
    ok). Rollback: `restore.sh` with that snapshot and director-0.1.0-471229687a, losing what was
    written since, or a fix forward.
  - Before: the box ran 471229687a on schema 49, quiet; migration 50 had no rows to rewrite there
    (no hidden `usage`, no `usage_openrouter_credits` policy), so it only raised the version.
  - After: schema 50, quick_check ok, no foreign-key errors, no warnings or errors in the journal;
    the restart took 0.28 s on the socket; fedora relinked 1.5 s later; the public page, its 9
    assets and the box's other sites answered as before.
  - Machines: TOWER's program wasn't running (offline since 09:30 UTC). fedora shows Out of date,
    but it's locked, and a locked machine refuses an update (`NeedsUnlock`); unlocking takes the
    account's passkey, so it waits for you. Until fedora updates, its old build refuses Python and
    terminal calls from this server and sends an agent's policy asks to you (Risks above).
- **Both machines updated, TOWER's task installed** (your "set up tower and fix the follow ups"):
  - fedora: you unlocked it and clicked Update; at 17:25:58 UTC it went from 000a8772… to
    585817be…, the served Linux build, and relinked 0.6 s later.
  - TOWER: its program (c34e1fe2…, from before this run) started by hand, then Update at 17:34:12
    (to 1bfbbb6d…, the served Windows build; the earlier one kept as `.old`). The copy started by
    hand stopped, then `director-machine install`. The task `director-machine` runs
    `conhost --headless cmd.exe /d /c call "…\Roaming\Director\director-machine-task.cmd"`, with
    `cmd` and the program under it and no window. It linked on 1bfbbb6d… at 17:34:36, and logs to
    `%APPDATA%\Director\director-machine.log`. No server warnings or errors since the deploy.
  - Not tried: a sign-out and sign-in (the logon trigger itself).
- **The follow-ups** (branch `follow-ups`, d0a6415..b1d0813; on your "Yes, push it",
  `direct-providers` fast-forwarded to it and pushed; `pnpm check` passed:
  151 + 22 + 1 director-machine, 866 directord, 74 web):
  - The setsid shell test: under load (twice as many busy loops as CPUs, in rust:1.98-trixie),
    40 of 100 runs failed before (no held-output note: the child was killed before it left the
    session) and none of 100 after, from a binary holding the new command. The child now writes
    its id from its own session, and the command waits for that. clippy on the Linux build passed.
  - The manual test: each snake_case word in the manual must be a tool, a tool's old name, a word
    of a tool's parameters, or one of models_pick's result fields. With `usage_openrouter_credits`
    added to the tools page, it failed naming it; without, it passes.
  - `docs/machine-isolation.md` step 8 uses `install`'s loop under `conhost --headless`. Under
    isolation Update is refused (an administrator's folder), so the update half of the earlier
    note never arose; the restart and ending the task did. Not run with nobody signed in.
  - The old-build comments the sweep missed (config, lock, harness, context), with
    `HarnessReport`'s binding. Left: background.rs's test of an older machine refusing
    `shell_start` (a test of the server's handling, not a comment), protocol.rs's rollback test,
    and db.rs (migrations).
