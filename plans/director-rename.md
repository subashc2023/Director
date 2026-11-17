# The foreman becomes the Director

Status: approved 2026-11-17 with option B and the base prompt change; built the same day.

## Goal

The account's top agent, the chat that hires managers and workers (`plans/foreman.md`), is called
the Director: it directs managers without being one. Every text a person or a model reads says
Director instead of foreman.

## What's there now (379 mentions in 34 files)

- Database: `chat_sessions.role` holds `'foreman'`. Two CHECKs name it, and so does the
  one-per-account index `chat_sessions_one_foreman` (migrations 29 and 30).
- API: `AgentRole` is `"foreman" | "manager" | "worker"`, in `Session.role` and `NewSession.role`.
- Model-facing:
  - `FOREMAN_PROMPT` ("You are the user's foreman").
  - Agent mentions ("Brief from foreman #1 (…)", built by `AgentRef`'s `Display` from
    `Role::as_str`).
  - The depth error "below the foreman".
  - `docs/manual/*.md`, which is built into the binary as the model's read-only manual.
- People-facing: the API errors ("you have a foreman already", "a foreman needs a budget", …), the
  web's labels and messages, README and ARCHITECTURE.
- Already taken: every chat's prompt opens "You are the Director, an agent that works for the
  user". Plain chats, managers and workers are all told they're the Director. The product, its
  crates (`directord`, `director-machine`), its `DIRECTOR_*` variables and `.director/notes.md`
  carry the name too.

## Options

**A. Rename everything, the stored value and the API too.**
- Migration 40 rebuilds `chat_sessions`, because SQLite can't change a CHECK in place. It turns
  `'foreman'` rows into `'director'` and renames the index.
- `AgentRole` becomes `"director" | …`. Code names follow: `Role::Director`, `make_director`,
  `SessionError::HasDirector`, `DIRECTOR_PROMPT`.
- Pros: one name everywhere.
- Cons:
  - It rebuilds the busiest table on the production database. That needs a backup and your OK
    to migrate shared data.
  - Migrations 29-31 still say `'foreman'`, because they're history.
  - "director" then means both the product and a role in code. `DIRECTOR_PROMPT` reads like an
    environment variable, and searching for "director" finds both.

**B. Rename what people and models read; keep `foreman` as the role's id. (My pick.)**
- The id stays `foreman` in the database, the API and code names, so there's no migration and
  no API change.
- Every text a person or a model reads says Director. `Role`'s doc comment, ARCHITECTURE and the
  `AgentRole` binding say so once: "the Director (`foreman` in the API and the database)".
- Pros: no production data touched, rollback is a revert, and "director" in code still means only
  the product.
- Cons: code says `foreman` where the UI says Director. New code has to follow the rule above.

The prompt change below goes with either option.

**The base prompt stops calling every chat the Director.**
- `BASE_PROMPT` opens "You are an agent that works for the user on their computers."
- Only the Director's role prompt names it: "You are the user's Director. …". The rest of that
  text is unchanged.
- Without this, a worker reads "You are the Director" and then "hired by director #1".

## Interfaces (B)

- No schema, API shape or binding type changes. `AgentRole` stays `"foreman" | "manager" | "worker"`.
- `Role::label(self) -> &'static str` is `"director"`, `"manager"` or `"worker"`. `AgentRef`'s
  `Display` uses it, so mentions read "director #1 (Plan the launch)", lowercase like
  "worker #12". `Role::as_str` stays the stored and API name.
- New text (model or API):
  - "you have a Director already: chat {id}"
  - "a Director needs a budget"
  - "only a Director is started here; managers and workers are hired by agents"
  - "a hired agent runs in its Director's team: move the Director, and its agents move with it"
  - "agents go at most 3 levels below the Director"
- Web:
  - The New chat choice reads Chat / Director / No memory.
  - The right sidebar's role reads Director.
  - Messages: "You have a Director already." and "Give your Director a budget of more than $0."
  - Code names (`foremanDraft`, `.foreman-budget`) stay, by the rule.

## Tests and the end-to-end check

**Fail on revert:** these chat.rs tests change their expected text, which is the agreed behavior
change:
- "Brief from director #1 (test)"
- "the budget of director #1"
- "you have a Director already"
- "a Director needs a budget"

**context.rs:** `a_foremans_prompt_says_its_role_after_the_base_prompt` also checks that a plain
chat's prompt doesn't name the Director.

**wiki.rs:** the manual-matches-limits test expects "below the Director", along with the manual.

**chat.rs:7650:** this test only checks that the system prompt was sent, by looking for "Director".
It looks for "works for the user" instead.

**Runs:**
1. `run-tests.ps1` (the time-limited test run), then clippy, the web checks and the build.
2. The free agent end to end (`e2e-foreman.mjs` on the fake model). Its expected strings get the
   new wording.
3. A browser pass on a QA daemon (7787):
   - the New chat choice, the budget and the "You have one" link;
   - the sidebar tree, the role in the right sidebar, a brief's heading and the error messages.

No paid check: the prompts change only in wording.

## Steps

0. Commit the pending work first, as two commits: the New chat kinds and the select width. The
   rename edits the same lines.
1. One commit for the rename (B), in one change:
   - the daemon's texts and doc comments, and the bindings regenerated;
   - the web's labels and messages;
   - README, ARCHITECTURE and `docs/manual`;
   - a one-line note atop `plans/foreman.md`. Other plans stay as written history, and
     `plans/shared-machine-models.md` stays untouched.
2. Push and deploy: each needs your separate OK.

With A, add before step 1:
- migration 40, its test, and the renamed code names and API value;
- a production backup at deploy.

## Risks, rollback, what you'll see

- Existing chats keep the system prompt frozen into them (`plans/harness-core.md`) until their
  next compaction. Your current Director still calls itself the foreman, and plain chats still
  say "You are the Director". New chats get the new prompts.
- Old briefs and reports keep their text ("Brief from foreman #1"); only new ones say director.
- The first chat after the change misses the provider's cache of the old prompt's opening, once.
- Rollback: revert the commit (B). With A, a reverse migration as well.

## Built (2026-11-17)

**Done:** option B and the base prompt change, as above.

**Also changed:** the browser pass found three more texts that called any chat's assistant "the
Director". They now say:
- the API's Busy error: "this chat is still working on the previous message";
- the message box's screen-reader label: "Message";
- the busy note on Edit, Retry and the version arrows: "Still answering."

**Left as they are:** these texts name the product's server, which is still Director:
- "outcome unknown: the Director stopped while this was running" and "not run: the Director
  stopped before this ran", which are tool results the model reads;
- `THIS_COMPUTER`, "the Director's own server", a machine name the model passes back to
  `agents_delegate`;
- a log line.

A worker could read "the Director stopped" as its boss stopping. That's a follow-up: "the server
stopped", and a new name for `THIS_COMPUTER` that still accepts the old one.

**Checks:**
- `run-tests.ps1`: 701 passed.
- With the old wording put back, the six tests above failed, plus the Busy test.
- clippy -D warnings, rustfmt, the web typecheck, its six check scripts and the build all pass.
- `e2e-foreman.mjs`: ALL PASS, with two new checks (the 409 says Director, and a worker's brief is
  "from director #N"). Its fake now finds the Director by "You are the user's Director." and its
  tool policy by `files_write`.
- Browser:
  - the choice reads Chat / Director / No memory;
  - "You have one:" links to the Director;
  - sending is refused with "You have a Director already." and no chat is made;
  - the sidebar shows the tree;
  - the Config role reads Director;
  - a worker's briefs are headed "Brief from director #1 (…)".

## Follow-up built (2026-11-17)

- The two tool results say "the server stopped".
- `context::THIS_COMPUTER`, the "Computer" line of a chat on no machine, says "the server". Nothing
  needs the old name: what `agents_delegate` takes is `agents::THIS_COMPUTER`, "this computer",
  which never named the Director.
- The startup log line and ARCHITECTURE's diagram say "the model new OpenRouter chats start with"
  and "the models".
- An existing chat on no machine is told once, on its next turn, that its computer is now "the
  server" (`context::change_text`).

**Checks:**
- `run-tests.ps1`: 701 passed. With the old texts put back, two tests failed for that reason: the
  repair test, and a plain chat's system entry naming the Director.
- clippy -D warnings, rustfmt and the web typecheck pass.
- `e2e-foreman.mjs`: ALL PASS, with two new checks: the Director's computer is "the server", and
  the startup log has the new line.
