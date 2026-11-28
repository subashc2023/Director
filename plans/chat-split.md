# Splitting the chat module: each file says what it uses

Status: done 2026-11-27: steps 1 to 10 built on branch `chat-split`. Not deployed, and nothing
requires one. Progress says where the work differs from what is written below.

This is the "Split the chat module" item from the Next plans list in `plans/repo-cleanup.md:254`
("the turn engine, the agent tree and the API, with explicit imports"). `plans/tool-definitions.md`
left the code that runs tools to it. It changes where code lives and what each file can see. It
changes nothing the server does.

## The problem

The chat module is `crates/directord/src/chat.rs` and the 22 files in `chat/`: 29,455 lines, of
which 11,186 are code and 18,269 are tests. Most of the server's work happens here.

- **Every file sees everything.** 21 of the 22 files start with `use super::*`, a wildcard: "give
  me every name `chat.rs` has". `chat.rs` has a lot: 62 lines of imports from the rest of the
  server (`chat.rs:29-90`), and every item of 11 of its files, re-exported with 11 more wildcards
  (`chat.rs:115-127`). So a file's first lines say nothing about what it depends on.
- **How much hides behind it.** I removed the 21 wildcard lines and compiled, then put them back.
  The compiler reported 3,700 errors. Counted per file, the files were taking 373 names from the
  rest of the server, 51 from `chat.rs` and about 104 from each other, none of it written down.
- **One name, two meanings.** With wildcards, which item a name means depends on rules a reader
  can't see. Three names have two meanings inside the module:
  - `Team`: a team of an org (`teams.rs:28`) and the team view's answer (`chat/team.rs:22`).
  - `Turn`: `chat/turn_call.rs:86` and `chat/harness_turn.rs:403`.
  - `Called`: `chat/turn_call.rs:99` and `chat/fanout.rs:11`.
- **Nothing holds a boundary.** `Chat` has 94 methods in 15 files, and 139 of the module's items
  are marked "visible to the whole module". The code that runs a turn can call the code that
  answers HTTP requests, and the compiler won't object. Today the turn and tool-call code reaches
  into the file that creates and updates chats for five functions (below).
- **Some code sits in the wrong file,** because any file could reach it anywhere:
  - `notice`, which writes a notice into a chat, is in `chat/tool_calls.rs:1017`. `turn.rs` uses
    it 27 times, `harness_turn.rs` 16, `turn_call.rs` 5, and `tool_calls.rs` itself 3.
  - The checks on a chat's folders are in `chat/settings.rs:135-282`, beside creating and
    updating a chat. The prompt code and the hiring code use them.
  - `chat/live.rs` holds both the call in flight, which the turn writes, and the event streams
    the browser reads (`live.rs:95-327`).

What it costs: to change one file safely, a person or an agent has to search the whole folder to
learn what the file uses and what uses it.

## Goal

1. **Each file lists what it uses** at its top, by name. No wildcards outside test modules.
2. **Three areas, each a folder:** how a turn runs, what a tool call does, and what a request
   does. Each area has a short list of what the others may use, and the compiler holds that list.
3. **The first two areas don't depend on the third,** with one exception that is written down.
4. **Nothing behaves differently.** No test body changes, only test imports. No change to the
   schema, the routes, the bindings or the manual.

Not the goal:

- **Splitting `Chat` into several objects.** One struct with methods in several files is ordinary
  Rust. Splitting it means redesigning how turns start, which is a behavior risk for no feature.
- **Shorter files.** Tests stay in the file they test (AGENTS.md), so `hiring.rs` stays about
  3,500 lines, of which 1,281 are code. See open question 3.
- **`machines/`,** whose 6 files use the same wildcard. It gets the same treatment in its own
  change, once this one has shown the method.
- **A `lib.rs`, `http.rs`'s tests, `read_capped`, the migrations.** See "Left for their own
  change".

## What's there now

Lines are code, then tests. "Area" is where the file goes in this plan.

| File | Code | Tests | Holds | Area |
| --- | --- | --- | --- | --- |
| `chat.rs` | 362 | 23 | `Chat`, its limits and constants | shared |
| `error.rs` | 145 | 0 | `SessionError` and its texts | shared |
| `test_support.rs` | 0 | 1,096 | the tests' fakes and helpers | shared |
| `turns.rs` | 450 | 328 | the running turns: claim, launch, stop, delete, shut down | engine |
| `slots.rs` | 100 | 231 | how many turns run at once | engine |
| `turn.rs` | 591 | 211 | the turn task and its loop | engine |
| `turn_call.rs` | 978 | 1,823 | one model call: budget, estimate, compaction, retries | engine |
| `harness_turn.rs` | 756 | 932 | a turn run by Claude Code or Codex | engine |
| `prompt.rs` | 342 | 1,127 | what the model is told and offered | engine |
| `live.rs` | 327 | 297 | the call in flight; the event streams | engine; streams to api |
| `wake.rs` | 223 | 715 | waking a chat: messages, timers, reports | engine |
| `finished.rs` | 109 | 109 | telling the notifier a chat's work is done | engine |
| `tool_calls.rs` | 1,022 | 2,514 | answering a reply's tool calls: gate, review, run | calls |
| `hiring.rs` | 1,281 | 2,277 | `agents_delegate`, `agents_overview`, `agents_decide` | calls |
| `fanout.rs` | 456 | 232 | `llm_map` | calls |
| `picking.rs` | 403 | 338 | `models_pick` | calls |
| `background.rs` | 271 | 331 | `shell_start`, `shell_stop` | calls |
| `routes.rs` | 446 | 239 | the HTTP handlers | api |
| `messages.rs` | 597 | 1,836 | send, unqueue, decide, run anyway, compact, branch | api |
| `settings.rs` | 764 | 2,294 | create and update a chat; folder checks | api; folders to engine |
| `export.rs` | 349 | 376 | a chat's state, next request and exports | api |
| `prompt_view.rs` | 329 | 204 | the Prompt tab | api |
| `team.rs` | 885 | 736 | the team view and its stream | api |

- **Two files already do goal 1.** `chat/harness_turn.rs:11-40` lists its imports in 30 lines.
  The four files of `notifications/`, written this week, have no wildcard.
- **What the rest of the server uses:** `Chat`, `routes`, `Finished` and three constants
  (`main.rs`, `http.rs:133`, `load.rs`, `wiki.rs`, `notifications/deliver.rs`). Nine comments
  elsewhere name a chat file or path, and `docs/ARCHITECTURE.md` names chat files 16 times.
- **Nothing depends on the files' paths at run time.** No chat file reads a file by a relative
  path, and nothing in the repo filters logs by module path (searched for `directord::chat`).
- **Compiling:** `cargo check -p directord --tests` takes 27 s on this Mac after a change in
  `chat/`. This plan doesn't change that; the module stays in one crate.

## How it works

### The three areas

| Area | Folder | What it is | Code |
| --- | --- | --- | --- |
| engine | `chat/engine/` | How a turn runs: claiming a chat, the loop, a model call, the prompt, waking | about 3,800 |
| calls | `chat/calls/` | What a tool call does: the gate and review, then hiring, `llm_map`, `models_pick`, background commands | about 3,400 |
| api | `chat/api/` | What a request does: the routes, messages, settings, views and streams | about 3,500 |
| shared | `chat/` itself | `Chat`, the constants, `SessionError`, the tests' helpers | about 500 |

The names `tools` and `agents` are taken: `tools.rs` and `agents.rs` are modules of the server,
and the chat files import both.

### Who may use whom

- **api** uses the engine (about 23 names: starting and stopping turns, reading the next request,
  the prompt) and calls (about 4 names).
- **calls** uses the engine (about 11 names: claim and launch a turn, wake, the stop signal).
- **engine** uses calls at two points, and no others:
  - `answer_pending`: the loop hands a reply's tool calls over (`turn.rs:483`, `turn.rs:541`).
  - `cancel_jobs`: stopping a chat stops its background commands (`turns.rs:139`).
- **Nothing uses api,** with one exception: when an agent switches a hire's model, `hiring.rs:582`
  calls `Chat::update`, the same checked path as the user's own change. That is one code path
  for one rule, so it stays, and `update` is the one item api marks for the other areas.

The engine and calls can't be fully separated: a tool call (`agents_delegate`) starts another
agent's turn, and a turn runs tool calls. The plan names the points where they meet instead.

The counts above come from a text search, so they are close, not exact. The compiler gives the
exact lists during the work.

### Four moves first

Today's files don't match the areas in four places. Each is a move, with its tests:

1. `live.rs:95-327`, the event streams (`OpenStream`, `Follow`, `SessionsFollow`), becomes
   `streams.rs` in api. `Live`, the call in flight, stays in the engine.
2. `settings.rs:135-282`, the folder checks (`check_folders`, `make_folder`, `load_folders`,
   `read_manager_notes`), becomes `folders.rs` in the engine. That removes the engine's two uses
   of api (`prompt.rs`) and two of the hiring code's three.
3. `notice` (`tool_calls.rs:1017`) moves to `turn.rs`.
4. `resolve_choice` (`hiring.rs:604`), which works out the model a choice names, moves to the
   engine: `turn_call.rs:524` and `fanout.rs:206` use it too.

### How the compiler holds it

In Rust an item marked `pub(super)` is visible in the folder its file is in. Almost every item
here already has that mark. So:

- Moving a file into `chat/engine/` narrows its items to the engine, with no edit.
- The compiler then reports each use from another area. Each is fixed at the item, by marking it
  `pub(in crate::chat)`: "the other areas may use this".
- Those marks are the area's interface, and `grep 'pub(in crate::chat)' chat/engine` lists it:
  about 35 items in the engine, about 6 in calls, and `update` in api.

One thing the marks can't say is direction, so one test does. It reads the files in
`chat/engine/` and `chat/calls/` and fails if one imports from `chat/api/`, or if any chat file
has a wildcard import outside its test module. The test sits in `chat.rs`, like the repo's other
checks of its own shape (`tools.rs:2880`, `every_tool_is_in_exactly_one_toolset_in_offer_order`).

The limit: an item the rest of the server uses has to be public to everyone, the other areas
included. In api those are the request and answer types and some of `Chat`'s methods. The test
catches an import of them; nothing catches the engine calling one of those methods.

## Options

| Question | Pick | Lost |
| --- | --- | --- |
| How a file shows what it uses | Imports by name | Wildcards plus a written list (it goes stale); a shared "prelude" per area (still hides which names) |
| What holds the areas | Folders and visibility marks, plus one test | Separate crates (the engine and calls call each other, and both need `Chat`'s private fields); a script that greps (no help from the compiler); leaving it flat |
| `Chat` | One struct, as now | Several objects (a redesign of how turns start) |
| Order | Imports, then moves, then folders | Folders first (each folder would need its own wildcard block until the imports are done) |
| Area names | `engine`, `calls`, `api` | `tools`, `agents` (taken by `tools.rs` and `agents.rs`) |
| Constants | Stay in `chat.rs`, one list of every limit | Each beside its one user (the manual's limits test reads them together, `chat.rs:369`) |

## Interfaces

- **No change** to the schema, the HTTP routes, the bindings, the manual or any text a user sees.
- **Paths the rest of the server uses stay:** `chat::Chat`, `chat::routes`, `chat::Finished`,
  `chat::DEFAULT_MAX_TURNS`, `chat::MAX_USER_CHARS`, `chat::SHUTDOWN_GRACE`.
- **Test paths change:** `chat::hiring::tests::…` becomes `chat::calls::hiring::tests::…`.
  `cargo test -p directord <test name>` works as before.
- **Log lines** carry the new module path (`directord::chat::engine::turn`).
- **Docs:** `docs/ARCHITECTURE.md`'s chat file names; AGENTS.md's map line stays true as written.

## Steps

Every commit compiles and passes `cargo test -p directord` (about 920 tests today). Each is about
200 lines of diff or less, moves not counted; a step that passes that is split by file.

How an import step is done: delete the wildcard line of one file, let the compiler list the
names it can no longer find, import each from the file that defines it, and let `cargo fmt` sort
them. Where a name has two meanings, import the one the wildcard gave: `chat.rs`'s own imports
win over its re-exports, so `Team` is `teams::Team`. A wrong pick doesn't compile, since the
three pairs have different shapes.

1. **Imports: the api files** (`routes`, `messages`, `settings`, `export`, `prompt_view`,
   `team`). About 195 names.
2. **Imports: the calls files** (`tool_calls`, `hiring`, `fanout`, `picking`, `background`).
   About 145 names.
3. **Imports: the engine files and `error.rs`** (`turns`, `slots`, `turn`, `turn_call`,
   `prompt`, `live`, `wake`, `finished`). About 190 names.
4. **`test_support.rs` and `chat.rs`.** The tests' helpers import by name. `chat.rs` drops its 11
   re-export wildcards and the imports only its files used. From here, a name used in a file is
   imported in that file.
5. **The four moves** above. Moves only.
6. **`chat/engine/`.** Move the files; mark what other areas use.
7. **`chat/calls/`.** The same.
8. **`chat/api/`, and the test** of direction and of wildcards.
9. **Docs,** then `pnpm check`.
10. **Try it** on a QA daemon (port 7791, its own data folder): send a message, let a tool call
    run, stop a turn, open the team view and an export. A real turn needs a provider key there;
    if there is none I'll say so, and the tests stand alone.

## Risks, rollback and what you'll see

- **A change in behavior slips in.** The guard is that no test body changes: each commit's diff
  in a test module is import lines only, and the 18,269 lines of chat tests pass at every commit.
- **History is harder to follow.** Files move with `git mv`, so `git log --follow` and
  `git blame -C` still trace a line.
- **Other work conflicts with it.** Every chat file changes. Today only `main` exists, so nothing
  conflicts; the work should land in one run, with no other chat change in flight.
- **Imports need upkeep.** A new use needs a new import line. The compiler names it.
- **Not counted yet:** traits a file needs in scope for their methods (the compiler lists those
  only once the names resolve), so steps 1 to 3 may each be a little larger than estimated.
- **Rollback:** revert the commits. There is no schema, data or interface to undo.
- **Deploy:** nothing requires one. My pick is to deploy this by itself, with your OK, before the
  next feature, so that if anything behaves differently it has one cause.
- **What you'll see:** nothing in the app. In the repo: `chat/engine/`, `chat/calls/` and
  `chat/api/`; each file's imports at its top; and a test that fails when the engine starts to
  depend on the API or a wildcard comes back.

## Left for their own change

- **`http.rs`'s tests, and a `lib.rs`.** `http.rs` is 6,588 lines; its code ends at line 667 and
  its 75 tests fill the rest. About 20 test `http.rs` itself (hosts, origins, the public limit,
  headers, the CSP, health, logging). The others test other files' routes through the whole
  router: sign-up and sign-in, passkeys, provider keys, machines, orgs and invites. AGENTS.md's
  rule already says where those belong: in the file they test, with the shared helpers (`send`,
  `test_state`, `signed_in`) in a test-support file, as chat has. That needs no `lib.rs`. Moving
  them to `tests/` instead would break that rule, and would need many items made `pub`, which
  turns off the compiler's unused-code warnings for them. See open question 4.
- **`read_capped`: nothing to merge.** The three readers that refuse an oversized body already
  share the rule, `CappedBody` (`chat_completions.rs:977`). Each `read_capped` is a 7-line
  wrapper that words the failure in its own error type (`openrouter.rs:408`, `arena.rs:604`,
  `chat_completions.rs:962`). `web.rs:405` does something else on purpose: it keeps the start of
  a page and says there was more. director-machine's (`main.rs:144`) is in the other crate.
  When I listed what's next I called these five copies; that overstated it.
- **Merging the old migrations.** It waits on question 9 of `plans/repo-cleanup.md`: is the
  Debian server's database the only Director database? This plan doesn't need the answer.

## Open questions (my pick first)

Answered 2026-11-27: all four as picked.

1. **How far?** *Pick:* all ten steps. *Else:* stop after step 4. Every file then lists what it
   uses and the three double names are gone, for about a third of the work, but the folder stays
   flat and nothing holds the areas apart.
2. **The area names?** *Pick:* `engine`, `calls`, `api`. *Else:* yours.
3. **Do tests stay inside their files?** *Pick:* yes; AGENTS.md's rule stands, and this plan
   moves no test away from its code. *Else:* the five files whose tests pass 1,800 lines
   (`hiring`, `tool_calls`, `settings`, `turn_call`, `messages`) keep them in a file beside
   them, so reading the code doesn't mean loading the tests. That rewords AGENTS.md's rule.
4. **`http.rs`'s tests next?** *Pick:* a short plan of its own after this one: each route test
   moves to the file whose routes it tests, with no `lib.rs`. *Else:* a `lib.rs` and `tests/`,
   with AGENTS.md's rule changed.

## Progress

- 2026-11-27: drafted on branch `chat-split-plan`, from `main` at `fc2def0`. Measured, not
  estimated: the line counts (a script that splits each file at its `mod tests`); the 3,700
  errors and the names per file (the wildcard lines removed, `cargo check -p directord --tests`,
  then restored with `git checkout`); the baseline check, clean in 27 s. Estimated from a text
  search: which file uses which, and so the size of each area's interface.
- 2026-11-27: approved as written. Built on branch `chat-split`.
- 2026-11-27: built, steps 1 to 10.
  - **Tests.** The server has 1,099 tests, not "about 920". All passed at every commit, and
    1,100 from step 8, which adds one. No test body changed: test modules differ from `main` in
    import lines only, apart from the four stream tests that moved with their code. `pnpm check`
    passes.
  - **Steps 1 to 4** were done by a script that read the compiler's errors and imported each
    name from where `chat.rs` had it. `engine/turns.rs` imports `TEST_TURN_LIMIT` under
    `#[cfg(test)]`: only its test helpers use it.
  - **Step 5, where it differs.** `Chat::live_receiver` stayed in `live.rs`: it reads the
    running turn, and the streams call it. The folder checks had no tests of their own to
    move. `resolve_choice` went to `turn_call.rs`, beside `callable`; it had sat in the middle
    of `decide_for`'s doc comment, which is whole again.
  - **A third meeting point.** The plan says the engine uses calls at two points. There are
    three: compaction's shortening runs its calls through `fanout::run_calls`
    (`engine/turn_call.rs`). The text search missed it because the code names the module, not
    the function. It is named in `engine.rs`, in ARCHITECTURE.md and in the test's list. Moving
    `run_calls` into the engine would make it two again; that is a fifth move, not done here.
  - **The marks, counted.** `engine` has 57 `pub(in crate::chat)` marks (23 items, 23 methods,
    11 fields), `calls` 12, `api` none: `Chat::update` was already `pub`. The plan's "about 35,
    6 and 1" counted items only.
  - **The test** reads each import as the full paths it names, so a grouped import can't hide
    one. Six planted violations each fail it: a wildcard, a nested wildcard, `api` imported
    plainly, in a group and by `super::super`, a path to `api` written in place, and a new
    import of `calls` in the engine.
  - **Step 10.** A QA daemon on port 7791 with a new data folder, and a stand-in model server
    behind the Ollama provider, so no provider key: a reply streamed and was stored; a
    `history_search` call ran; Stop cut a streaming turn, kept its text and wrote "Stopped.",
    and the next message worked; the team view, the export and the request view answered; the
    chat page showed all of it. Nothing at error level in the daemon's log. Not tried there: a
    machine's tools, hiring, a harness turn. The tests cover those.
  - **Review.** A second reviewer compared what every import names with `main`, the four moves
    token by token, and the set of tests, and found no change in behavior. Its four findings
    were in the test and the docs, and are fixed: grouped imports in the test, three module
    comments that still said "a child of `chat`", what `calls` uses of `engine`, and a claim in
    `api.rs` the test doesn't hold.
