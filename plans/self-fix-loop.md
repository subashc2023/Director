# The self-fix loop: papercuts become pull requests

Status: **approved 2026-11-19 UTC with every pick; steps 1 to 5 built, pushed and deployed; the
type is installed; the paid run's first try stopped on a gap in the type (no hire under the fixer
could write files); the type now supports both harnesses and the fixer editing itself, deployed as
director-0.1.0-21b6ce2d75; the paid run's second try passed, and pull request 2 is merged and
deployed as director-0.1.0-868a02ce87, and the next pass deleted its papercut; the machines'
update waits for you** (Progress at the end). It follows "the self-fix loop" in the
follow-ups of `plans/the-company.md` and `plans/robust-tools.md`, and `plans/machine-self-update.md`,
which made shipping a fix to every machine one button.

## Goal

In your words: "a papercut, then a worker in its own worktree, then checks, then a branch, then
your go-ahead." Concretely:

1. You write "Fix the open papercuts" (or one by name) in any chat with the Director.
2. For each papercut, one at a time, a fixer agent:
   - claims the page;
   - has a worker change Director's source in a worktree on TOWER, never in your checkout;
   - runs `pnpm check`;
   - has a reviewer review the change;
   - commits, pushes a `fix/<name>` branch, and opens a **draft pull request**;
   - writes the pull request's link on the papercut page and reports.
3. Your go-ahead is merging the pull request. Nothing merges, deploys or updates a machine
   without you; shipping stays deploy (your OK) then Update all.
4. The next pass closes papercuts whose pull request you merged, and makes the changes you asked
   for in a pull request's comments.

## What exists already

Most of the loop is built; this plan mostly connects it. Read from the code, not memory:

- **Papercuts** are wiki pages under `papercuts/`. Every chat offered the wiki is told to file one
  (`context::PAPERCUTS_PROMPT`, manual page `director/papercuts`), and the Agents page counts
  them.
- **Hiring** (`chat/hiring.rs`). A hire may name a machine and any folders that exist on the
  account's own machine (`check_folders` asks the machine). Its tools come from its type
  (`agent_types::narrowed`), and are never wider than its hirer's.
- **Harness workers.** Claude Code and Codex, on the user's own subscription, spend no budget.
  Claude Code runs with `--permission-mode default`. Every command it runs goes through
  `shell_run`'s policy and the sentinel, and a file outside its folders asks the user
  (`director-machine/src/harness_runs.rs`).
- **Long commands.** `shell_start` runs a background command for up to 24 hours and wakes the
  chat when it ends.
- **Built-in types.** `reviewer` (changes nothing) and `worker` exist.
- **Asks** go up the tree. The manual tells hirers to pass anything outward-facing up to you,
  into Needs you.
- **The sentinel** treats the user's own messages in the chats above an agent as the only
  authority. A brief or a report never grants anything (`sentinel.rs`).
  - Its reviewer already counts `git add`/`commit` and the project's scripts as ordinary work.
  - It flags pushes to remotes the user didn't name, force pushes, rewriting history and
    deleting branches.
- **Budgets and caps.** Budgets reserve down the tree. A message of yours renews the Director
  chat's allowance. At most 100 agent-started turns run in a tree before it pauses for you.
- **GitHub on TOWER.** `gh` is logged in (keyring; scopes `repo`, `workflow`, `gist`,
  `read:org`; no `delete_repo`). `origin` is `https://github.com/subashc2023/Director.git`.

What is missing:

1. **Agents can't delete a wiki page,** though `director/papercuts` tells them to delete a fixed
   one. Only a person can, through `DELETE /api/teams/:id/wiki/page`. So no agent can close a
   papercut, and the Agents page's count only grows.
2. **The fixer's instructions:** a type that runs the loop, and the papercut page's states.
3. **The repo's facts for agents.** The repo has no `AGENTS.md`, so a worker in a worktree knows
   neither `pnpm check` nor the conventions. Today those facts live in this machine's memory
   notes.
4. **A place on TOWER for fixes:** a worktree and a build folder shared between fixes.

## Assumptions (checked in step 1 where marked)

- TOWER is online, unlocked, with its shell on, and offers Claude Code. If it doesn't, the worker
  and reviewer run on a model, at a cost.
- *Step 1:* `pnpm check` passes in a fresh worktree of `origin/direct-providers`. Nothing it runs
  needs `data/`, an `.env` or a fixed port that your own daemons hold.
- *Step 1:* a `.cargo/config.toml` in `C:\dev\Director-wt` with `target-dir = "target"` gives
  every fix the build folder `C:\dev\Director-wt\target`.
  - Cargo resolves a config path from the folder above `.cargo`.
  - The repo's own `.cargo/config.toml` sets only `[env]`, so it doesn't override this.
- A papercut a fixer takes on is small: one goal, about 200 lines of diff. No new dependency,
  migration, public interface or security boundary, since those need a plan by your rules. A
  bigger one gets a "Needs a plan" line and comes back to you.

## Options and picks

### 1. Where the go-ahead happens

- **(a) Pick: a draft pull request on GitHub.** It's the standard tool for reading a diff, it
  works from your phone, and merging there is the go-ahead.
  - The cost: an agent pushes `fix/*` branches with TOWER's GitHub login. Any agent with a shell
    on TOWER can already do that; this makes it a normal step.
- (b) A local branch only, merged by you on TOWER. Nothing leaves the machine, but reviewing it
  needs a terminal.
- (c) A diff view and a Merge button in the app. A large new surface: worth building only if
  pull requests prove a poor fit.

### 2. Where the fix happens

- **(a) Pick: one long-lived worktree, `C:\dev\Director-wt\fix`, made once.** The fixer's chat
  gets the folder `C:\dev\Director-wt` and nothing else. The worker gets
  `C:\dev\Director-wt\fix`.
  - **No agent's folders include your checkout,** which holds `data\` (the old database and
    `secret.key`) and is where your Claude Code sessions work.
  - Agent types are read from a hirer's folders, and the fixer's folder is `C:\dev\Director-wt`.
    So a worker can't plant a type: `.agents/agents/reviewer.md` inside `fix\` would never be
    read as one.
  - Each fix switches the worktree to a new branch rather than recreating it. Only changed files
    get new times, so the build folder stays warm, and `node_modules` stays too.
  - The one worktree is also the lock: one fix at a time. A fixer that finds it busy or dirty
    stops and reports.
- (b) A worktree per fix (`Director-wt\<name>`). Fixes could run side by side, but each new path
  rebuilds the workspace's crates, and the shared build folder grows with every path.
- (c) A separate clone. It's as isolated as (a), but makes its folder the place types are read
  from, unless it gets a parent folder: (a) is that, with a worktree.

### 3. Where the fixer's instructions live

- **(a) Pick: a type in the team wiki, `agents/papercut-fixer`, installed from a new manual page,
  `director/self-fix`.**
  - Any Director chat can hire it, so "Fix the open papercuts" works anywhere.
  - Writing an `agents/` page already asks you (`WikiCall::guarded`). So a fixer that changes its
    own type, or a fix pass that edits it, waits for your Allow.
  - The text is versioned in this repo as the manual page. The Director installs it, filling in
    the machine and folder, when you ask.
- (b) A type in the repo, `.agents/agents/papercut-fixer.md`. It's versioned with the code, but
  the Director chat would need your checkout as a folder to see it, and so would every fixer.
- (c) A skill for the Director instead of a type. The Director's own context would then fill
  with every fix.

### 4. Who does what in a fix

- **(a) Pick:**
  - The **fixer** is a manager on the standard tier. It has no file-writing tools.
  - The **worker** and the **reviewer** run on Claude Code on TOWER when it's offered: free, and
    the bulk of the reading and writing.
  - The fixer itself commits, pushes and opens the pull request. Three commands don't need a
    committer and a pr-writer hire, each with its own prompt and turns.
  - **Changed 2026-11-19 after the paid run (Progress):**
    - Director's own harness and Claude Code are both supported. A worker on Claude Code, a worker
      on a model, or the fixer itself makes the change, as you prefer.
    - The fixer has `files_write` and `files_edit`, since a hire's tools can't be wider than its
      hirer's.
- (b) Codex for the worker and reviewer. Your `~/.codex/rules/default.rules` has 49 allow rules
  that Codex applies before the sentinel sees a command (`plans/subscription-workers.md`), so
  Claude Code comes first.
- (c) Everything on models. It works without Claude Code, at a measured cost.

### 5. Closing a papercut

- **(a) Pick: a `wiki_delete` tool for agents.** It makes the manual's "when it is fixed, delete
  the page" possible. The history keeps every revision. Deleting the index, `agents/`,
  `skills/` or your notes asks you, as writing them does.
- (b) You delete each merged papercut's page in the wiki yourself.

### 6. The repo's facts

- **(a) Pick: an `AGENTS.md` at the root, in the shape of your `~/.agents/AGENTS.PROJECT.md`, and
  a `CLAUDE.md` that is just `@AGENTS.md`.**
  - Workers read it in their folder. Director's own chats read it too: `AGENTS.md` wins over
    `CLAUDE.md` (`director-machine/src/context.rs`).
  - Your own Claude Code sessions here would load it too. **That changes what they start
    with,** and editing a repo's `AGENTS.md` is on your ask-first list, so it's listed in full
    below for you to approve.
- (b) Keep the repo's facts inside the fixer's type text, where only fixers see them.

### 7. What starts a pass

- **(a) Pick: you ask, in any Director chat.** Your message is the authority the sentinel reads
  for the whole tree, including the pushes.
- (b) A daily wake timer the Director re-arms. This already works today if you tell it to. The
  100-turn cap pauses it about every 8 fixes until you write.
- (c) A fix started by the filing of a papercut. Rejected: the sentinel would have no message of
  yours to read, and code would change with nobody asking.

## The loop, end to end

```
you: "Fix the open papercuts."               (any Director chat; push and draft PR named)
Director: wiki_list papercuts/ → hires papercut-fixer for the first page
  on TOWER, folders [C:\dev\Director-wt], budget $B; waits for its report, then the next page
papercut-fixer (manager, standard tier):
  1. read the page; act on its state line (below)
  2. small fix? else "Needs a plan:" / "Not a code fix:" line, report
  3. claim: "Fixing: <title>, branch fix/<name>"
  4. in fix\: clean tree, fetch, switch -c fix/<name> origin/<default>, pnpm install
  5. hire worker (Claude Code) in C:\dev\Director-wt\fix: change + test, no commit
  6. shell_start pnpm check (≤ 90 min); failures → back to the worker
  7. hire reviewer (Claude Code): findings → worker → checks; ≤ 2 rounds
  8. commit, push -u origin fix/<name>, gh pr create --draft
  9. "Fix proposed: <url>"; switch --detach origin/<default>
 10. report: PR, change, checks, review, spend
you: review the PR on GitHub → merge (or comment, or close)
next pass: merged → page deleted; comments → changes on the same branch
then, as today: deploy (your OK) → Update all on the Machines page
```

## Interfaces

### `wiki_delete` (server)

The tool:

```json
{
  "name": "wiki_delete",
  "description": "Delete a page of the team's wiki, such as a papercut that is fixed. Its history keeps every revision.",
  "parameters": {
    "type": "object",
    "properties": { "path": { "type": "string", "description": "The page's path." } },
    "required": ["path"],
    "additionalProperties": false
  }
}
```

Its plumbing:

- **`wiki.rs`:**
  - `WikiCall::Delete { path: String }`.
  - `guarded()` covers it with the same paths as a write: `index`, `agents/`, `skills/` and the
    user's notes.
  - `run` reads the page, then writes it as deleted from that revision, in the caller's
    transaction (`write(conn, team, path, None, author, Some(revision))`, which the HTTP delete
    already uses). Results:
    - `deleted <path>; its history keeps revision <n>`;
    - an error for a page that doesn't exist (the `missing` text);
    - an error for a manual page (`director/…`), as a write gets.
- **`tools.rs`:**
  - the spec;
  - `WikiArguments::check` takes `wiki_delete` with `path` only;
  - it joins the wiki toolset;
  - its label is "Delete a wiki page".
- **`sessions.rs`:** the default policy is allow, as for `wiki_write`, which can already replace
  a whole page.
- **Existing chats** keep their frozen tool list until a tool change refreezes it (append-only
  requests), so a chat started after the deploy has it.

### Papercut states (`docs/manual/papercuts.md`)

A papercut page's last line may say where its fix stands; the fixer writes these, and other
agents adding to the page leave them last:

- `Fixing: <agent>, branch fix/<name>`
- `Fix proposed: <pull request URL>`
- `Needs a plan: <why>` / `Not a code fix: <why>`

"Open" stays "the page exists". The page is deleted once its pull request is merged.

### `director/self-fix` (new manual page, `docs/manual/self-fix.md`)

The page says:

- what the loop is;
- that it's for a team whose machine holds a clone of Director's source, with GitHub access;
- the one-time setup (below);
- the type to install, with `<machine>` and `<folder>` to fill in.

The type, as installed for you (machine `TOWER`, folder `C:\dev\Director-wt`):

```agent-type
---
name: papercut-fixer
description: Fixes one papercut (a page under papercuts/) in Director's own source and opens a draft pull request for the user's review. Hire one per papercut, one at a time, on TOWER with the one folder C:\dev\Director-wt, briefed with the page's path. It needs nothing else.
role: manager
model: standard
tools: wiki_list, wiki_read, wiki_search, wiki_edit, wiki_delete, files_list, files_read, files_search, shell_run, shell_start, shell_stop, agents_delegate, agents_overview, agents_decide, history_read, context_compact
---
You fix the papercut your brief names, in Director's source: the git worktree `fix` in your
folder. You write no file yourself: a worker makes the change, a reviewer reviews it, and you run
the checks, commit, push and open the pull request. The user's merge is the go-ahead: never
merge, never push to the default branch, never force-push, never delete a branch.

1. Read the page. If its last line says where it stands:
   - "Fix proposed: <url>": in `fix`, run `gh pr view <url> --json state,reviews,comments`.
     Merged: delete the page with wiki_delete, and report it fixed. Open, with comments from the
     pull request's author asking for changes: switch to its branch, bring it up to date with
     `git merge --ff-only origin/<branch>`, and make them (steps 5 to 9). Open otherwise:
     report that it waits for the user's review. Closed: report that, and stop.
   - "Fixing: <agent>": stop and report, unless agents_overview shows that agent isn't working;
     then go on.
   - "Needs a plan" or "Not a code fix": report it, and stop.
2. Fix it only if it's a small change to this repo: one goal, about 200 lines, and no new
   dependency, migration, public interface or security boundary (`fix/AGENTS.md`). Otherwise add
   a line "Needs a plan: <why>" or "Not a code fix: <why>" with wiki_edit, and report.
3. Claim it: add the line "Fixing: <your title>, branch fix/<name>", the name being the page
   path's last segment.
4. In `fix`: `git status --porcelain` must print nothing; if it prints anything, report it and
   stop. Then `git fetch origin`, find the default branch (`gh repo view --json
   defaultBranchRef`), `git switch -c fix/<name> origin/<default>`, and
   `pnpm install --frozen-lockfile --prefer-offline`. If `target` in your folder is over
   <cap> GB, run `cargo clean` in `fix` first.
5. Hire a worker with folders ["<folder>\fix"], on Claude Code if agents_overview offers it on
   this machine, else on your model. Its brief: the papercut's text; that `AGENTS.md` in its
   folder has the repo's rules and checks; to make the smallest change that fixes it, with a
   test that fails without it; to run the tests near the change; not to commit.
6. Run the full checks `AGENTS.md` names with shell_start in `fix`, 90 minutes at most. If they
   fail, send the worker the failure (agents_delegate with its agent), then run them again.
7. Hire a reviewer the same way, briefed with the papercut, the branch, and
   `git diff origin/<default>...`. Send the worker the findings that hold, and run the checks
   again. At most two rounds; after that, report what is left, and stop.
8. Commit in the repo's style (`git log -15 --format=%B`), `git push -u origin fix/<name>`, and
   `gh pr create --draft`, its body naming the papercut page, what changed and why, the checks
   and the review.
9. Replace the "Fixing" line with "Fix proposed: <url>", then `git switch --detach
   origin/<default>` in `fix`, so the branch can be checked out elsewhere.
10. Report: the pull request, what changed, the checks, each review finding and what was done
    about it, and what you spent.
```

`<cap>` is set from step 1's measurement. The budget the Director gives each fixer is set from
step 7's.

- Frontmatter values are read literally (`director_machine::context::frontmatter`), so the
  description's path has single backslashes.
- The manual's prose keeps one line per paragraph, as its lint requires; the lines inside the
  fence are exempt.

### One-time setup on TOWER (done by hand in step 1, and described in `director/self-fix`)

```
C:\dev\Director-wt\
  .cargo\config.toml     [build] target-dir = "target"  → every fix shares C:\dev\Director-wt\target
  fix\                   git worktree add --detach C:\dev\Director-wt\fix origin/direct-providers
  target\                the shared build folder (cargo makes it)
```

### `AGENTS.md` (repo root), for your approval

```markdown
# Director

Facts for agents working on this repository; the standing rules are in your global instructions.

- **What it is:** a self-hosted server and web app that pools a team's AI token sources and runs a
  tree of agents on the user's machines.
- **Map:** docs/ARCHITECTURE.md. `crates/directord`: the server (`chat.rs` the agent loop,
  `tools.rs` the tools, `db.rs` the schema). `crates/director-machine`: the program each machine
  runs. `apps/web`: the web app. `docs/manual`: the agents' manual, compiled into the server.
  `plans/`: one plan per significant change, with its Progress.
- **Setup:** `pnpm install`.
- **Fast checks:** `cargo test -p directord <test name>`, `cargo test -p director-machine <test
  name>`, `pnpm --filter @director/web typecheck`.
- **Full checks** (before reporting done): `pnpm check` (format, clippy with warnings as errors,
  every test, the web checks and its build).
- **Run locally:** `cargo run -p directord` on 127.0.0.1:7777 (`DIRECTOR_ADDR`, `DIRECTOR_DATA_DIR`).
  Try a change on another port with its own data folder, never the real one.
- **Tests:** in the file they test (`mod tests`). Every behavior change in `crates/` gets one, and
  every wait in a test has a time limit.
- **Change size:** one goal per commit, about 200 lines of diff. Anything bigger, or that changes
  a schema, public interface, dependency or security boundary, starts as a plan in `plans/`.
- **Don't touch:** the migrations already in `db.rs` (add new ones); `apps/web/app/bindings` by
  hand (`cargo test` writes them; one shown as changed with no diff is a line-ending artifact);
  `data/`; `plans/shared-machine-models.md`.

## Local rules

- UI text is a few words. Never reuse a tool's description as UI copy.
```

Every fact in it was read for this plan (`package.json`, `.cargo/config.toml`, `db.rs`'s
`MIGRATIONS`, `main.rs`'s `DEFAULT_ADDR`). The last two "Don't touch" items and the local rule
are rules you gave in earlier sessions.

## Tests and the end-to-end check

Committed tests, sized like their neighbors, each watched failing with its change reverted:

- **`wiki.rs`:**
  - A delete removes the page: a read gives `None`, the list leaves it out, and the history
    keeps its revisions with the delete last.
  - A missing page gives the error.
  - A manual page is refused.
  - `guarded()` is true for deleting `index`, `agents/x`, `skills/x/…` and a note, and false
    for `papercuts/x`.
- **`chat.rs`:** a model's `wiki_delete` of `agents/x` waits for the user. Of `papercuts/x`, it
  runs.
- **`tools.rs`:** parsing `wiki_delete` with no `path` is refused. The tests that list every
  tool gain the new one (the agreed change, as `context_compact` did).
- **The manual:** the existing tests cover `director/self-fix`.
  - `the_manual_holds_to_the_code` parses its agent-type example with `agent_types::parse` and
    checks every tool it names. So the page needs `wiki_delete` first, and `director/tools`
    must name it.
  - The listing test compares the manual's pages with `MANUAL_PAGES`.

Free end-to-end checks:

1. **Step 1, on TOWER:**
   - the setup;
   - a cold `pnpm check` in `fix`, timed;
   - the size of `C:\dev\Director-wt\target`;
   - a one-line change, then a warm `pnpm check`, timed;
   - your checkout's `git status` and its `target` folder's newest file are unchanged throughout.
2. **`wiki_delete` on the QA daemon** (7787, fake model):
   - a chat deletes `papercuts/x`: the Agents page's count drops, and the page's history shows
     the delete;
   - deleting `agents/x` lands in Needs you.

The paid end-to-end check (step 7, with your OK), on the live server:

- In a new Director chat: "Fix papercuts/<one>. Push the fix branch to origin and open a draft
  pull request."
- **Recorded:** each hire and what it ran on, the page's lines as they change, the checks' times,
  the review, the pull request, the time from start to report, and the spend per agent.
- **Your checkout is untouched:** `git status` is unchanged, and no file under
  `C:\dev\Director` is newer than the start.
- **After you merge** (or comment), a second pass: the merged papercut's page is deleted, or the
  comment's changes land on the same branch.
- **First budget:** the fixer at $2 and the Director chat's allowance as you have it. The
  measured spend sets the budget the description names. (Since work-queue step 2, 5fcbb07,
  hires have no budget and chats no allowance: every call draws on the team's pool.)

## Steps

Each is one commit and leaves `pnpm check` green, unless marked otherwise.

1. **Setup and baseline on TOWER.** No commit; recorded in Progress.
   - Make `C:\dev\Director-wt`, its `.cargo\config.toml` and the `fix` worktree.
   - Run the timed `pnpm check`s and measure the build folder, as above.
   - If `pnpm check` fails there for a reason of its environment, that cause is fixed first, in
     its own commit.
2. **`wiki_delete`:** the code, its tests, `docs/manual/tools.md`, `docs/manual/wiki.md` and the
   ARCHITECTURE line.
3. **Papercut states** in `docs/manual/papercuts.md`.
4. **`director/self-fix`:** the manual page with the setup and the type, in `MANUAL_PAGES`, with
   `<cap>` from step 1.
5. **`AGENTS.md` and `CLAUDE.md`:** as above, as you approve them.
6. **Push and deploy**, each on your OK. Then install the type: in a Director chat, "Install the
   papercut fixer from director/self-fix for TOWER, C:\dev\Director-wt". Its write to
   `agents/papercut-fixer` asks you.
7. **The paid run** on one papercut, with your OK. Changes to the type text that the run shows a
   need for go into `docs/manual/self-fix.md`, one commit each, and are reinstalled through the
   same guarded write.
8. **The second pass** after your merge, and the plan's Progress record (its own commit).

## Risks

- **Agents push to your GitHub.** TOWER's `gh` login has `repo` and `workflow` scopes.
  - What guards it:
    - the fixer's type says never merge, push to the default branch, force-push or delete a
      branch;
    - the sentinel flags those, and pushes to remotes your message didn't name;
    - pull requests are drafts;
    - nothing merges without you.
  - **Not covered:** a determined misuse of the token through an allowed command. Branch
    protection on `direct-providers` would stop a direct push. That's your GitHub setting, and
    as far as I know a private repo needs a paid plan for it (not verified).
- **Prompt injection through a papercut.** Agents file papercuts, sometimes quoting tool output
  from outside. What limits it:
  - a papercut grants nothing, because the sentinel reads only your messages;
  - the fixer has no tools that write files, and its commands go through the sentinel;
  - the worker's folder is the worktree, and Claude Code asks you before touching a file
    outside it;
  - the worktree holds no secrets (`data\` and `.env` files aren't in git);
  - you read every diff before it merges.
- **Cost.**
  - The worker and reviewer on Claude Code cost nothing.
  - The fixer's calls and the sentinel's reviews cost money. Budgets, your allowance and the
    100-turn cap bound a pass: about 8 fixes per message of yours, at roughly 8 to 12 agent
    turns a fix (the worker's report, the checks' end, the review, a round of fixes, the push).
  - Step 7 measures it.
- **Disk.**
  - Your checkout's `target` is 104 GB after weeks of builds; C: has 342 GB free.
  - The shared build folder is one checkout's worth, warm. The fixer cleans it past `<cap>`.
- **TOWER's capacity.** A fix's build competes with your own work for CPU. One fix at a time
  limits it.
- **A fix that passes checks and is wrong.** Caught, if at all, by the reviewer and then you; the
  draft pull request is where.
- **Self-modification.**
  - The fixer's type is a guarded wiki page, so changing it asks you.
  - The manual page, `AGENTS.md` and the code change only through pull requests you merge.

## Rollback

- `git revert` the commits. `wiki_delete` has no schema: a deleted page stays in the history and
  can be written back.
- Delete the wiki page `agents/papercut-fixer`.
- Remove the worktree: `git worktree remove C:\dev\Director-wt\fix`, then delete
  `C:\dev\Director-wt`.
- Close any open fix pull requests, and delete their branches.

## Observable changes

- A new tool, `wiki_delete`, in new chats offered the wiki. Its default is allow, and it asks for
  guarded pages.
- Two manual pages change (`director/papercuts`, `director/tools`, plus `director/wiki`'s
  line), and one is new (`director/self-fix`).
- The repo gains `AGENTS.md` and `CLAUDE.md`, which change what Claude Code, Codex and Director
  load in it.
- TOWER gains `C:\dev\Director-wt`, and the repo gains a registered worktree.
- GitHub gains `fix/*` branches and draft pull requests.
- No schema change and no new dependency.

## Open questions (my pick first)

1. Go-ahead: **draft pull request** · local branch only · in-app diff (later).
2. Worker and reviewer: **Claude Code on TOWER** · Codex · models.
3. Closing papercuts: **`wiki_delete` for agents** · you delete them.
4. `AGENTS.md` and `CLAUDE.md` in the repo: **add them as drafted above** · keep the facts in
   the type only.
5. What starts a pass: **you ask** · a daily timer · on filing (rejected).
6. The first papercut for step 7: **the smallest open one in your wiki** · one I file from the
   plans' "Noticed, not changed" lists.
7. Fix size: **about 200 lines, one goal**, or the number you review in one sitting.

## Not in this plan

- **Deploying from Director** after a merge. It touches shared production, and stays your OK
  through me until it has its own plan.
- **Notifications** when a fix is ready or something lands in Needs you.
- **Fixes running side by side** (more worktrees).
- **Papercuts from other teams or accounts reaching the operator:** a privacy question for its
  own plan.
- **A fixes view in the app** (pull request state, diff, merge), only if pull requests prove a
  poor fit.
- **Deleting merged branches.** GitHub's "automatically delete head branches" setting does it
  for the remote.

## Progress

- 2026-11-19 05:15 UTC: approved as written ("Approved"), with all seven picks.
- **Step 1, setup and baseline (TOWER, 2026-11-19).**
  - Made `C:\dev\Director-wt\.cargo\config.toml` (`[build] target-dir = "target"`) and the `fix`
    worktree, detached at `origin/direct-providers` (456e16d). Cargo built into
    `C:\dev\Director-wt\target`, not `fix\target`.
  - Cold: `pnpm install --frozen-lockfile --prefer-offline` 7 s, then `pnpm check` passed in
    311 s (843 + 142 + 17 + 1 tests). The build folder: 5.6 GB.
  - **Found and fixed first (e55e443):** after the check, `git status` listed all 144 ts-rs
    bindings as modified with no byte of content changed. A checkout under `core.autocrlf`
    writes them with CRLF, `cargo test` rewrites them with LF, and git counts any size change
    as a change without comparing content (`git update-index --refresh` says "needs update").
    The fixer's "clean tree" rule would have failed every fix after the first.
    `.gitattributes` now checks them out with LF; a fresh worktree of e55e443 has no CR in
    any binding. This worktree's stale entries were re-recorded with `git add` (no staged
    change).
  - Warm: on e55e443 with a one-line change to `wiki.rs`, install 1 s, then `pnpm check`
    passed in 108 s; `git status` then listed only `wiki.rs`, and was empty once it was put
    back. The build folder: 7.6 GB. So `<cap>` is 20 GB, about four fresh builds; the
    fixer's 90-minute limit on the checks leaves a wide margin.
  - Your checkout: `git status` clean before, and its `target` folder's newest file stayed
    2026-11-19T04:04:22Z through both timed checks (05:16 to 05:26 UTC). The later steps
    built in your checkout as usual.
- **Deviations found while writing the type (step 4):**
  - A manager's `agents_overview` lists only the agents below it, so a fixer can't tell
    whether the agent named in a "Fixing" line still works. The fixer now reports a "Fixing"
    line and stops; the Director, whose overview lists every agent, says in the next brief when
    nobody works on it any more, and the fixer takes it over.
  - An agent is told who hired it, not its own number, so the claim line can't name the
    fixer: it is `Fixing: branch fix/<name>, since <date>`.
  - The manual page is in every team's wiki, so it names no machine or folder: the type has
    `<machine>`, `<folder>` and `<cap>` to fill in at install, and no fenced block other than
    the type (the manual test checks every fence by its kind).
- **Steps 2 to 5, built 2026-11-19** on `direct-providers`, one commit each, each with
  `pnpm check` passing (846 + 142 + 17 + 1 tests, clippy, format, the web checks and build):
  - e55e443 `.gitattributes`: the bindings check out with LF (found in step 1).
  - 6ddb2e8 `wiki_delete`, its tests, `director/tools`, `director/wiki` and ARCHITECTURE. Two
    more tests that count tools by position moved by one, as agreed. Each new test was watched
    failing with its part reverted: `guarded()` without `Delete` fails the wiki guard test and
    the chat test; a `run` arm that doesn't write fails the delete test and the chat test; the
    check without `wiki_delete`'s field list fails the parse test (its first version, with
    `content` as the extra field, passed that mutation, so it uses `old_text`).
  - f5fc0d9 the papercut states in `director/papercuts`.
  - 9110bc9 `director/self-fix` in `MANUAL_PAGES`; a planted bad tool name in its type fails
    `the_manual_holds_to_the_code`.
  - 017a2d9 `AGENTS.md` and `CLAUDE.md`, as drafted, except that the bindings item no longer
    mentions the line-ending artifact e55e443 removed.
- **Free end-to-end check, passed** (scratchpad `e2e-delete.mjs` + `fake-delete.mjs`: a fresh
  QA daemon on 7787, the fake model on 11540): 15 of 15. A chat with the Director deleted
  `papercuts/slow` at once: the count the Agents page reads went from 1 to 0, the page reads
  as gone, its history keeps revision 1 and ends with the delete by that chat, and the result
  says "deleted papercuts/slow; its history keeps revision 1". Its delete of `agents/old` waited
  in Needs you with the page still there, and the user's Allow deleted it. Every request offered
  `wiki_delete`.
- **Pushed** 2026-11-19 on your "Push and deploy": `456e16d..3932658` to `direct-providers`.
- **Deployed** 2026-11-19 05:59:14 UTC as director-0.1.0-3932658ab7 by `upgrade.sh` (snapshot
  pre-upgrade-20261119T055914Z.db; rollback: `upgrade.sh` with director-0.1.0-0a1382d2ef, no
  migrations in between). On the socket the new daemon listened 0.16 s after the old one
  stopped; no 5xx. The release's `directord` holds `wiki_delete` and the self-fix page. Its two
  `director-machine` builds are byte-identical to the ones TOWER (c34e1fe2…) and fedora
  (000a8772…) run, since no machine code changed, so both relinked within 1.1 s on their own
  builds and neither needs an update. Publicly, the page, its 10 assets, `/chats`, `/agents`,
  `/settings` and health answer 200; the box's other sites answer as on earlier deploys.
- **The `fix` worktree** is detached at 3932658 (`origin/direct-providers`), clean.
- **The type installed** by you on the live server: `agents/papercut-fixer` in Personal,
  revision 1, 2026-11-19 06:11 UTC, with TOWER, `C:\dev\Director-wt` and the 20 GB cap.
- **Step 7, the paid run, first try** (your "Do both", 2026-11-19 22:56 to about 23:00 UTC):
  **stopped on a gap in the type; nothing committed or pushed.**
  - Your wiki had no open papercut, so pick 6(a) couldn't apply. I filed
    `papercuts/kernel-py-crlf` (pick 6(b)): `kernel.py`, built into director-machine with
    `include_str!`, carries CRLF in a release built on Windows. It's the last such file after
    48a8c97.
  - A new Director chat (#14, the default model, Haiku 5.5 on OpenRouter): "Fix
    papercuts/kernel-py-crlf. Push the fix branch to origin and open a draft pull request. Give
    the papercut fixer a $2 budget."
  - The Director checked agents_overview and read the page. It then hired papercut-fixer #15 on
    TOWER, in `C:\dev\Director-wt`, with $2, on its own model (no tier is set).
  - The fixer:
    - claimed the page and found `fix` clean;
    - fetched, and switched to `fix/kernel-py-crlf` from `origin/direct-providers`;
    - ran `pnpm install` (0 s), and saw `kernel.py` as `i/lf w/crlf`;
    - hired worker #16 on its own model, with $1.50. A first try at $3 was refused as more
      than its own budget.

    TOWER offers Director no Claude Code (it was never added with `director-machine harness add
    claude`), so the type's "else on your model" ran.
  - **The gap:** the worker's first `files_edit` was refused, "files_edit is denied in this
    session's tool settings".
    - A hire's tools start from its hirer's, and a type only takes tools away
      (`agent_types::narrowed`, `chat/hiring.rs:232`).
    - The fixer's type leaves out `files_write` and `files_edit`, so both are denied for it, and
      so for every hire below it.
    - So "else on your model" can never edit. Nor could a Claude Code worker, which pick 4(a)
      assumed: Director answers a CLI's own file change by the chat's `files_write` policy, and
      refuses it when that's denied (`chat/harness_turn.rs:608-618`). The free check never hired
      through the type, so it didn't catch this.
  - **Nobody worked around it.**
    - The worker didn't write through the shell.
    - The fixer didn't hire another worker, and didn't write the files itself.
    - The Director asked you which way to go; its chat waits for your answer.
  - **Also found:**
    - A denied tool is still offered to the model: `tools::offered_specs` drops hidden toolsets
      only. So the fixer reported "I have files_edit on this chat's folders", and the Director
      offered you "let the manager make the edits itself". Neither is true.
    - The fixer measured `target` inside `fix` (0 GB), not the shared `C:\dev\Director-wt\target`
      (20.0 GB at the start). So the cap check didn't apply; the type should name the full path.
    - The claim went on the end of the page's last line, not on a line of its own.
    - Its first `shell_run` had no working folder, so it ran in `C:\dev\Director-wt`, which isn't
      a repository. It also listed `C:\dev`, outside its folder. The sentinel allowed both as low
      risk.
    - The Director's brief asked for "the tests and build for the affected crate". The type's
      full `pnpm check` still applied to the fixer.
  - **Spend,** from the Agents page (rounded): Director $0.02, fixer $0.02, worker $0.0041.
    About 4 minutes from the message to the fixer's stop.
  - **Your checkout is untouched.** `git status` is as before: the two untracked plans, with
    `plans/storage-limits.md` changed by its own refresh, not by the run. `target`'s newest entries
    were the same at 22:54 and at 23:14 UTC.
  - **Left as it is:**
    - `C:\dev\Director-wt\fix` is on the local branch `fix/kernel-py-crlf` at 9e7a0aa: clean, not
      pushed.
    - The papercut page has its "Fixing" line.
    - The Director chat waits for your answer.
- **Pick 4 changed, on your word** (2026-11-19: "It gets a subagent on that machine with Claude
  Code right? Or it can do it directly if it wants. Whatever the user prefers, but we should
  support both."):
  - **Both are supported.** Director's own harness (a model with Director's tools) and Claude Code
    are both supported.
  - **Who makes the change:** a worker on Claude Code, a worker on a model, or the fixer itself.
    The user's message says which, and the Director passes that into each brief.
  - **When it says none:** a Claude Code worker if the machine offers one, else the fixer itself.
  - In `docs/manual/self-fix.md`:
    - The type gains `files_write` and `files_edit`. That makes both worker kinds able to write in
      `fix`, and lets the fixer write itself. Its tools stay scoped to its one folder,
      `C:\dev\Director-wt`.
    - Step 5 offers the three ways, and steps 6 and 7 send failures and findings to whoever made
      the change.
    - The setup section names `director-machine harness add claude`, for workers on Claude Code.
    - The run's other findings, fixed in the type:
      - the claim goes on a line of its own;
      - the cap check names `<folder>/target`, beside `fix`;
      - every command runs with `fix` as its working folder.
    - Found while shipping it: step 1 sends a takeover to step 4 "on its branch", but step 4's
      `git switch -c` fails when the branch exists, as `fix/kernel-py-crlf` does. A takeover now
      runs `git switch fix/<name>`.
  - **Risk change:** "the fixer has no tools that write files" (Risks, prompt injection) no longer
    holds. What still limits a papercut's text:
    - the sentinel reads only your messages;
    - writes stay inside `C:\dev\Director-wt`;
    - the worktree holds no secrets;
    - you read every diff before it merges.
- **Shipped** (your "Ship it and continue to the next items", 2026-11-19):
  - Committed 416c27e (the type and its test), 8c97db2 and 21b6ce2 (plans), and pushed
    (9e7a0aa..21b6ce2).
  - Deployed 23:37 UTC as director-0.1.0-21b6ce2d75, schema 53:
    - the binary holds the new type;
    - health answers 200, with no warnings since the start;
    - both machines relinked within 2 seconds.
- **Resumed** (23:38 UTC): I answered Director chat 14. It should reinstall the type with the
  installed page's machine, folder and cap. Then it should hire a new fixer that takes
  `fix/kernel-py-crlf` over, with a $2 budget and the push and draft pull request stated again.
  - The Director's `wiki_write` of `agents/papercut-fixer` waits for your Allow. Its text is the
    new type, with TOWER, `C:\dev\Director-wt` and 20 GB filled in.
  - The message names nobody to make the change. TOWER offers no Claude Code harness, so the fixer
    makes it itself.
- **Step 7 passed, second try** (2026-11-19 23:45 UTC to 2026-11-20 00:03 UTC):
  - You allowed the write: `agents/papercut-fixer` is at revision 2.
  - The Director hired fixer #17, which took `fix/kernel-py-crlf` over:
    - It switched to the branch and fast-forwarded it to `origin/direct-providers`.
    - It made the change itself: a `.gitattributes` line, and the test
      `the_kernel_source_has_lf_line_ends` in `kernels.rs`. It watched the test fail on the CRLF
      copy, then pass once the file was checked out again.
    - It reports `cargo test -p director-machine` (152 passed) and `pnpm check` (exit 0).
    - Reviewer #18 found nothing blocking.
    - It committed 4e3761b, pushed, and opened draft pull request
      https://github.com/subashc2023/Director/pull/2.
    - It set the page's last line to "Fix proposed: <url>" and detached `fix` at
      `origin/direct-providers`.
  - **Spend** on the Agents page:
    - second try about $0.09: Director $0.05, fixer $0.04, reviewer $0.003;
    - both tries together about $0.12.
  - **Found** (none blocks the pull request):
    - **The test's failure message is wrong.** It says to run
      `git checkout -- crates/director-machine/src/kernel.py`. The fixer's own run showed that this
      leaves the file with CRLF (`i/lf w/crlf attr/text eol=lf`): git sees nothing changed, so it
      writes nothing. 48a8c97's messages say to delete the files first. The reviewer missed this.
    - **The PR body shows backslashes where its backticks should be.** The fixer wrote `` \` ``,
      a bash habit, inside a PowerShell string, and PowerShell kept the backslash.
    - **The Director briefed the fixer with its own steps again,** where the type says the page's
      path is enough. Those steps suggested the `git checkout --` that doesn't work.
    - **The first `shell_run` again had no working folder.** It failed, and the next call set one.
    - **The build folder is over the cap.** It was 20.0 GB before the run and is 26.3 GB after, so
      the next fix will run `cargo clean` first, as the type says.
    - **The repository has no CI,** so I ran `cargo test -p director-machine` on 4e3761b in a
      scratch worktree:
      - 152 passed, the new test among them;
      - `kernel.py` checks out as `i/lf w/lf`.
      I didn't run the rest of `pnpm check`.
  - **Change requested** (your "Yes, comment", 2026-11-20 00:06 UTC): I commented on pull
    request 2 (issuecomment-7025833181), asking for the test's message to say to delete the
    file and check it out again. The next pass makes the change on the same branch (the type's
    step 1); starting it is a paid run, and waits for your word.
- **The comment pass** (your "Yes, start it", 2026-11-20 00:07 to 00:16 UTC):
  - I asked the Director to brief the fixer with the page's path only. It did, hiring fixer #19
    with the brief `papercuts/kernel-py-crlf`.
  - The fixer read your comment through `gh pr view` (step 1) and made the change itself:
    - the test's message and doc comment now say to delete the file and check it out again, and
      to keep a copy of any local edits first;
    - it pushed 4d51853 to the branch, which updated pull request 2;
    - the page still ends "Fix proposed", which is right while the PR is open.
  - **Its checks:**
    - The first `pnpm check` failed 3 directord chat tests, on 10-second waits in
      `test_support.rs` (lines 257 and 956): the fanout and background tests. They pass alone, and
      the rerun on the same tree passed. TOWER may have been busy: this session and the
      denied-tools session were building there around then.
    - A reviewer found nothing blocking, and its two wording points were applied.
    - I checked 4d51853 in a scratch worktree: `cargo fmt --check` is clean, and
      `cargo test -p director-machine` passes all 152 tests.
  - **Spend:** about $0.065 — the fixer $0.03, the reviewer $0.005, the Director $0.03.
  - **Found:**
    - **The fixer couldn't file a papercut for the flaky tests.** The type has no `wiki_write`,
      so its hires are denied it. The Director filed it instead, as `papercuts/flaky-chat-tests`.
      Whether fixers should file papercuts is a choice for the type.
    - **The comment pass skips the build folder's cap check,** which is in step 4. The folder
      stays over 20 GB until the next new fix.
- **Merged, shipped and cleaned up** (your "merge it and push and ship everything and cleanup",
  2026-11-20 00:20 to 00:35 UTC):
  - **Merged into `direct-providers`** with merge commits, as the repo's earlier merges are:
    - pull request 2 (a652451); GitHub marked it merged on the push;
    - the denied-tools fix from the side session (4bab188, merge 868a02c). A model is offered
      only the tools its policies let it call, so a fixer's hires no longer see `wiki_write`.
  - **This checkout's `kernel.py` stayed CRLF after the merge** (`i/lf w/crlf`). Deleting it and
    checking it out again, as the new test's message says, made it LF.
  - **`pnpm check` passed on 868a02c** in 139 s: 909 directord tests, 152 + 22 + 1
    director-machine tests, and the web checks and build.
  - **Pushed** (e59a976..868a02c).
  - **Deployed:**
    - Release director-0.1.0-868a02ce87 was installed by `upgrade.sh` at 00:27:12 UTC.
    - The snapshot is `/var/backups/director/pre-upgrade-20261120T002712Z.db`. The schema
      stays 53, with no migration.
    - There have been no warnings or errors since it started. Both machines relinked within a
      second, and the public health check answers 200.
    - Rollback: `upgrade.sh` with `/root/director-0.1.0-21b6ce2d75-linux-x86_64.tar.gz`, since
      no migration lies between them.
  - **The machines are not updated;** both show Out of date:
    - This session's permission check refused my Update click on TOWER.
    - fedora is locked, and unlocking takes your passkey.
    - Pull request 2's change is in director-machine, so it reaches a machine only when that
      machine updates.
  - **Cleaned up:**
    - the branches `fix/kernel-py-crlf` (here and on origin), `lf-built-in-text`,
      `prompt-layers` and `claude/objective-cray-45d93d`;
    - the side session, archived, and its worktree (7.9 GB), removed.
  - **Left as they are:**
    - TOWER's `fix` worktree (detached at 17367ac) and its build folder, which the loop reuses;
    - the old release uploads in the box's `/root`;
    - the page `papercuts/kernel-py-crlf`, which the next pass deletes (the type's step 1:
      merged → `wiki_delete`).
- **The merged pass** (your "Run the pass", 2026-11-20 00:40 UTC):
  - I asked the Director in chat 14 to hire a fixer briefed with the page's path only, at a
    $1 budget. It hired fixer #21 with the brief `papercuts/kernel-py-crlf`.
  - The fixer ran `gh pr view`, saw pull request 2 merged, deleted the page with `wiki_delete`,
    and reported it fixed. It changed, committed and pushed nothing.
  - **Checked:**
    - the wiki lists no `papercuts/kernel-py-crlf`, and the Agents page shows one open
      papercut (`flaky-chat-tests`);
    - the merged `kernels.rs` (line 540) says to delete the file before checking it out.
  - **Spend:** about $0.008 — the fixer $0.0019, the Director $0.0062.
  - **Found:** the fixer raised your review comment as an open point, since `gh pr view`
    shows the comment but not that 4d51853 answered it. The Director answered from fixer #19's
    report. Harmless: the page is deleted only after the merge, which the user has already
    looked at.
  - The loop has now run each of its paths once: a new fix, a takeover, a comment pass and a
    merged pass.
