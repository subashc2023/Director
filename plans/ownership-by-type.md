# Ownership by type: a checked id is a value only the check makes

Status: approved 2026-11-30 with every pick as written ("Approve all picks"). The user picked
"Ownership by type" from the follow-ups `plans/security-gaps.md` left ("Authorization by
convention", under Not in this plan). Done 2026-11-30: merged as #43 and #44 and deployed as
director-0.1.0-3807e674c2.

## The problem

Each route that takes a chat's id from the URL calls a `Chat` method with `(user, id)`, and each of
those methods begins with `self.owned(user, id).await?` (23 places), then goes on with the bare
`id`. Nothing makes a method begin that way: one that forgets compiles, runs, and reads or changes
another account's chat. None forgets today; the test `another_users_session_is_404_everywhere`
checks 6 of the 19 method-and-path pairs under `/sessions/{id}`.

The same shape is in three more places, found by a survey of every route and of the agent tools:

- **Agent tools that name an agent.** `history_read` checks `agent` with `unreadable`
  (`tool_calls.rs:921`), then `tools::history_read` reads that bare id. `brief` checks the parent
  inline (`hiring.rs:440`), `decide_for` with `agents::holds`. The id comes from the model, so it
  is input from outside as much as a URL is.
- **Machines.** 10 handlers call `Machines::find(user, id)` and go on. `find` returns an
  `OnMachine`, but `OnMachine` is no proof: four other places build one, for shared machines too.
  `update_program` checks, then passes the path's `id` on rather than the found machine's.
- **Teams by path.** `require_team` (`orgs.rs:858`) returns the caller's `Membership` in the
  team's org, which holds the org's id, not the team's; the 5 team handlers then use the path's
  id. Wiki's 5 handlers do the same after `as_member`.

Everything else is already safe by construction: its query filters by the user (`WHERE id = ?1
AND user_id = ?2`: logins, passkeys, devices, schedules, pins, tiers), or it uses a value only its
check makes (`orgs::Membership` for org ids, `teams::Team` for `?team=`).

## Goal

Where an id comes from outside (a URL or a model's tool call), the code past the check holds a
value that only the check can make, and the functions that act on it take that value. Forgetting
the check is then a compile error, not a leak.

No schema change, no new dependency, no change in what any route or tool answers.

## Not the goal

- **Store functions taking the type.** `chat_store` and `sessions` have about 380 call sites, and
  nearly all are the engine's: a turn's own session, a hire's parent, rows it read. Their ids
  never came from outside, so typing them would mean a second way to make the value (from a row),
  and that way would be open to a careless handler too. The value guards the doors; inside, ids
  stay `i64`.
- **The push-device endpoint.** `add_device` deletes any subscription with the same endpoint,
  another account's too (`notifications.rs:276`). That is how a browser moves from one account to
  the next, and the endpoint is a secret URL only that browser has. Not a gap; noted here.

## Design

Each proof is a struct in a module of its own with private fields, so nothing outside that module
can build one (a private field in `chat.rs` would be visible to all of `chat/`, so it goes in a
leaf module). Each has `id()` and whatever its check read.

1. **`chat::owned::Mine`**: one of the signed-in account's chats, holding its `Session`.
   - Only `Chat::owned` makes one, and it moves into `chat/owned.rs` to do so.
   - It is also an axum extractor: it reads the `UserId` and the path's `id` and runs the check,
     answering 404 "no such session" as today.
   - Every `Chat` method a route calls for a chat takes `&Mine` instead of `(user, id)`. Their
     owned-check lines go: the value is the check.
   - Engine methods that take a bare id (`settle`, `wake`, `report`) stay as they are. They're
     `pub(super)` inside `chat::engine`, so `chat::api` can't reach them.
2. **`agents::Below` and `agents::Hire`**: an agent somewhere below the caller, and one the
   caller hired itself.
   - Only `agents::below(conn, session, director, agent)` makes a `Below`: today's
     `agents::readable`, which `unreadable` runs, returning the value instead of a bool.
     `history_read` takes it.
   - Only `agents::hire(conn, session, agent)` makes a `Hire`: the parent check `brief` and
     `switch_model` each write inline today. Both take it, and `brief` still runs its check in
     the transaction that changes the hire.
   - `decide_for` keeps `agents::holds`: it proves a held ask, not a place in the tree. It gets a
     `Held` value of its own only if the open question says so.
3. **`machines::OwnMachine`**: the signed-in account's own machine.
   - Only `find` makes one. The lock, folder, update, remove and sharing handlers take it.
   - `update_program` uses its id.
   - `OnMachine` stays for machines an agent may use, shared ones included.
4. **`orgs::TeamPlace`**: the caller's `Membership` in a team's org, plus the team's id.
   - Only `require_team` makes one. The 5 team handlers use its id, and wiki's `as_member` returns
     one too.

Plus one test that doesn't depend on any type: every `/sessions/{id}…` route, read from
`routes()`'s source as gap 5's test reads the route table, answers 404 "no such session" to
another account and changes nothing. A route added later is in it without anyone listing it.

## Steps

One pull request for each group; one commit for each step, its test first where it adds one.

1. **Chats** (`Mine`):
   - (a) The every-route 404 test, passing on today's code.
   - (b) `chat/owned.rs` with `Mine` and the extractor.
   - (c) The chat methods and their routes, a file of `chat/api/` per commit if one is too big.
2. **Agent tools** (`Below`, `Hire`): `agents::below` and `history_read`, then `agents::hire`, `brief` and `switch_model`.
3. **Machines and teams** (`OwnMachine`, `TeamPlace`), if the open question keeps them.
4. **Docs**: ARCHITECTURE's Security and access says how an id from outside is checked, and the
   security-gaps plan's "Authorization by convention" points here.

## Checks

- `pnpm check` after each step.
- A step that drops an owned check also drops it from the test of that route.
- Before and after each pull request, the routes' tests pass unchanged. The every-route test runs
  on the old code first, so it shows today's behavior rather than the new.

## Risks

- **A big diff in `chat/api/`.** About 19 handlers and 20 methods change signature. The change is
  mechanical, and the compiler finds every caller. Tests that call `chat.state(user, id, …)`
  directly change too.
- **`Mine` holds a `Session` read at the check.** A method that then reads fields of it sees them
  as they were at the start of the request, as it does today with `owned`'s return value. Methods
  that need fresh state already read it again in their own transaction.
- **The extractor reads `id` by name.** A route whose chat id has another name wouldn't run the
  check. The every-route test catches that, since such a route would answer someone else's chat.

## Open questions (my pick first)

1. **How far.** (a) Chats and agent tools (steps 1, 2, 4): the two ways a chat id comes in from
   outside, which is what the follow-up named. (b) All four, machines and teams too (step 3 as
   well): the same shape, though there the check's value is already passed on in most handlers.
   (c) Chats only. **Pick (b),** as a separate pull request after (a), since `update_program`
   already shows the drift.
2. **`decide_for`'s `holds`.** (a) Leave it: the check and its use are in one transaction, ten
   lines apart. (b) A `Held` value too. **Pick (a).**
3. **The extractor or a call.** (a) The `Mine` extractor in each handler's arguments. (b) Handlers
   call `chat.owned(user, id).await?` and pass the value on. Both are compile-checked. **Pick (a):**
   a handler can't take the id without the check.

## Progress

**Steps 1, 2 and 4: built** on branch `ownership-by-type` (2026-11-30), a commit for each.

- **Step 1.** The every-route test came first and passed on the old code: it found 19 method and
  path pairs under `/sessions/{id}`, and each answered another account, and a chat that doesn't
  exist, with 404 "no such session". Then every `Chat` method a route calls took a `Mine`, as
  planned, with two differences:
  - **By value, not `&Mine`.** Several methods move the `Session` out (`into_session`), and
    `Session` isn't `Clone`.
  - **`state` reads the session again.** It reads whether a turn runs before the session, so a
    finished turn's `awaiting_approval` is final. `Mine` is read earlier, by the extractor, so
    `state` checks again after that read.

  Other places that need a `Mine` for a chat get one by running the check: the events stream on
  each read, the team stream on each tick, the account export for each chat, and a hire's model
  switch.
- **Step 2.** The plan's `Below` is named `Readable`: a chat with the Director reads any of its
  account's agents, not only those below it. `brief` checks with `agents::hire` before it switches
  the model, then again in the transaction that changes the hire, since the hire may be deleted
  meanwhile. `who_may_read_whose_history_and_who_hired_whom` tests both checks.
- **Step 4.** ARCHITECTURE's Security and access has "An id from outside".
- **Checks.** `cargo test -p directord` (1,143 tests) and clippy pass after each step.

**Step 3, machines and teams: built** on branch `ownership-by-type-machines` (2026-11-30), on top
of the first pull request's branch, a commit for each.

- **Machines.** `find` moved to `machines/own.rs` and returns an `OwnMachine`, which derefs to the
  `OnMachine` inside. The lock's ops take one. `remove`, `share_models` and `update_program` use
  the found machine's id. `unshare_models` keeps the path's: a team's manager may unshare a machine
  that isn't theirs, so the team is the proof there. Each machine route already had a test for
  another account's 404 in its own file except `/unlock/finish`, which the lock test now has.
- **Teams.** `TeamPlace` is made only in `orgs.rs`'s `place` module, and its `fixed`, `admin` and
  `manage` refuse as `Membership`'s do. Wiki's `as_member` hands its closure the id of the
  `teams::Team` that `teams::usable` found, not a `TeamPlace`: wiki checks a team's membership, not
  the org's.
- **Checks.** `cargo test -p directord` (1,143 tests) and clippy pass. The wildcard-imports test
  refused the `place` module's `use super::*`, so it names its imports.
