# Sharing a machine's models with a team

Status: **approved with the picks below** (2026-11-16); built on branch `shared-machine-models`
(steps 1-6, see Progress), merged into `direct-providers` as a fast-forward to 7fe2f88,
and pushed (c55f21b). Not deployed. Follows phase C
(`plans/machines-as-supply.md`), which left this out ("Not in this phase").

## Goal

The account that joined a machine can share that machine's models with a team it works in.
That team's members can then pick the models in their own chats and agents in that team. Their
calls go over the machine's link and cost nothing. The machine's folders, shell and lock stay the
owner's alone. The owner can stop sharing at any time, and so can the team's managers. Chats in
that team then stop calling the machine.

Example: you own the org Acme, which has a team Engineering. Your GPU box `gufo` is joined to
your account and offers `qwen3`. You share gufo's models with Engineering. Bob, a member of
Engineering, picks "qwen3 · gufo" for a chat in Engineering, and gufo serves it.

Baseline (2026-11-16, at 1a947a7; branch `shared-machine-models` starts at 168afd4, which only
adds `plans/superagent.md`): `cargo test --workspace` passes 724 tests (73 + 16 + 635 in the
three crates that have tests), 0 failed; fmt, clippy, typecheck and `check:picker` pass.

## Progress

- **Step 1** (ba4b6c5): `model_access`, owner-only; `Settings::model_machine` is a `Result`.
  `NotReady::NotShared` came in with it rather than in step 3, since `model_access` already
  tells a machine that isn't the chat's from one that's gone. The models route takes the `Team`
  extractor, so `?team=` is read already (the plan put it in step 4). 724 tests pass, unchanged.
- **Step 2:** removal checks the owner *before* changing any chat (it used to clear first, then
  delete `AND user_id`, so a non-owner's refused `DELETE` would have cleared everyone's chats
  once the clearing covered them), then clears every chat's model machine
  (`machines::clear_model_machine`); account deletion does the same for each of its machines.
  The reproducers extend two existing tests (a hand-made other account's chat on the machine).
  Mutants, each killed: clearing only the owner's chats (500), clearing before the owner check
  ("a refused removal changes no chat"), account deletion clearing nothing (500).
  - A flake seen once, unrelated: `a_request_logs_its_route_pattern_and_status_never_its_path`
    captured no lines in a full run, passed alone and in the next full run. It logs through a
    thread-local subscriber (`load::capture::logs`), which other test threads can race.
- **Step 3:** migration 34; `PUT`/`DELETE /api/machines/:id/model-teams/:team`;
  `Machine::model_teams`; `model_access` reads shares and also requires that the *caller* may use
  the team, not only the owner; the team-move check in `update` ("gufo's models aren't shared
  with that team; pick another model first"); `teams::is_personal`. Tests: `model_access` cases,
  migration 34, the share routes, and a teammate's chat end to end (runs at $0 on the owner's
  machine; unshared → `NotShared`, keeps the machine; shared again → runs; team move refused;
  team deleted → `NotShared` at home; machine removed → `NoMachine`). Nine mutants, all killed.
  728 tests pass; the log flake failed once more in the first full run and passed in the next.
  It predates this plan (`plans/machine-trust.md`, `plans/superagent.md` list it).
  - Agents moved along with their foreman (`sessions::move_agents`) aren't checked at the move;
    their next call is `NotShared` if their machine isn't shared with the new team.
- **Step 4:** `GET /api/teams/:id/machines` (`TeamMachine`, from `machines::shared_with`, which
  keeps only the shares `model_access` lets the caller use); `agents::shared_label`,
  `model_machine_named` (`on`: own by name first, then `gufo (Ana)`), `machine_label` (the hire's
  result names it so too). `overview` lists shared machines after the account's own, without
  their OS, marked `"models_only": true`, and lists them whether or not they offer models now,
  as it does the account's own (the plan said only those offering models; the flags already say
  which). The `overview` tool's description mentions them. Tests: the team list and `?team=` on
  the models route (exact keys; 404 for a team you may not use; models for the shared team only),
  and an agent test (overview shows `gufo (Test)`, both hires run on gufo, an unshared machine is
  "no machine named"). Seven mutants, all killed (one needed a new check: `shared_with` leaving
  out a share whose owner left). 731 tests pass.
- **Step 5:** `model-picker.ts`'s `modelMachines` (own first, then shared ones not `mine`) and
  `machineLabel` ("gufo · Ana"), tested by `check:picker` (20 checks; three mutants killed, and
  a fourth showed a redundant id check, now gone). `shell-state.tsx` loads
  `/teams/:id/machines` for the open chat's team and asks machines' models with `?team=`. The
  model menu, the Config tab and the chip use the merged list; a chat whose machine is gone or
  unshared reads "machine unavailable". Settings → Machines has **Share models with** (shown
  while the machine offers models or is shared already, so an offline machine's shares can still
  be stopped); each team row in Settings → Organizations lists "Models on gufo · Ana" with Stop
  sharing for the owner and managers. README documents sharing and its load ceiling.
- **Step 6, end to end (free):** QA daemon on 127.0.0.1:7787, fresh data dir, run from the
  scratchpad so it read no `.env`, every provider key cleared; a debug `director-machine` joined
  as Ana's gufo (`--no-lock`, config file in the scratchpad) offering a fake streaming server on
  11536. Ana in a browser tab at 127.0.0.1, Bob at localhost.
  1. Ana ticked Acme · Engineering under Share models with: ticked.
  2. Bob, Paid by Acme · Engineering, saw "On gufo · Ana" → qwen3:8b under More models; the chip
     read "qwen3:8b · gufo"; his message got "Hello from gufo, call 1.". The API: team 3, cost 0,
     and his ledger's supply row is Acme · Engineering on gufo, 1 call, $0.
  3. Ana unticked it: Bob's send was refused with "This chat's model machine isn't shared with
     its team; pick another model" (a 503, as a missing setup is) and his text stayed. Ana ticked
     it again: the same send got "Hello from gufo, call 2.". Settings → Organizations showed
     "Models on gufo · Ana" with Stop sharing under Engineering.
  4. Ana removed gufo (`DELETE /api/machines/1` as Ana, 204; the button's `confirm` can stall the
     pane): Bob's chat kept provider `machine` with no machine, his menu read "machine
     unavailable" and "This chat's model machine was removed or isn't shared with its team now;
     pick another.", and his ledger moved both calls to a removed machine. The daemon log has no
     500. The fake server saw one list and two completions.

## What the code does today

I re-checked all of this today:

- **One check decides who may use a machine:** `machines::find(conn, user, id)`
  (`machines.rs:595`), which matches the machine's id *and* `user_id`. It's used for folders
  and models alike:
  - creating a session (`chat.rs:1172`, again in its transaction at `:1212`);
  - updating one (`chat.rs:1297`, `:1382`);
  - `GET /api/machines/:id/models` (`providers.rs:466`).

  Hiring looks a machine up by name among the account's own (`agents.rs:60`), and `overview`
  lists only the account's own (`chat.rs:2459`).
- **Each model call re-reads `sessions::settings`** (`sessions.rs:950`). It joins the session's
  model machine without checking whose it is. Two things keep it the owner's today: the check at
  create and update, and machine removal clearing the column.
- **Model calls ignore the machine's lock** (`protocol.rs:472`). Serving models is already kept
  apart from files and the shell.
- **A latent foreign-key failure.** `chat_sessions.model_machine_id` references `machines(id)`
  with no `ON DELETE` clause, so a machine can't be deleted while any chat names it
  (`db.rs:1696`).
  - `DELETE /api/machines/:id` clears only the owner's chats (`machines.rs:1050`).
  - Account deletion clears none (`auth.rs:1014-1034`). It deletes the owner's chats, then the
    account, which cascades to its machines.
  - Once a teammate's chat names a machine, both paths would fail with a 500. This plan has to
    fix them.
- **`Machine` (`machines.rs:92`) carries the machine's shared folder paths and its lock state.**
  Teammates must not get that type.
- **The web app is half ready.** Model lists are already kept per team and source
  (`shell-state.tsx:311`). A machine's list is fetched as `/machines/{id}/models` with no team
  (`shell-state.tsx:339`), and the menu's machine sections come from `GET /api/machines`
  (`model-menu.tsx:330`). `check:picker` (`scripts/check-model-picker.mjs`) tests
  `model-picker.ts`.
- **The ledger needs nothing.** It records each call's `team_id` and `model_machine_id`, and
  joins machine names without filtering by owner (`ledger.rs:163`, `:195`). A teammate's calls
  on gufo would show under gufo as they are.
- **Load limits:**
  - at most 64 requests wait per machine, then `Busy` (`relay.rs:26`);
  - at most four turns run per team.
- **Words.** "Shares" already means a machine's folders (`Machine::shares`, `director-machine
  share`). So the code here says **model teams**, and the UI says **Share models with**.

## Questions (my pick first)

1. **Who shares:** the machine's owner, with any team they may use that isn't a personal team.
   - *Else:* the owner offers, and a manager of the team accepts. That means two steps and a
     pending state.
2. **Who stops sharing:** the owner, and the team's managers (the owners and admins of its org),
   since they already control the team's keys.
   - *Else:* only the owner.
3. **A share counts only while its owner may still use the team.** This is checked every time
   rather than stored: if the owner leaves the team, the share stops counting, and it counts
   again if they rejoin.
   - *Else:* delete the owner's shares when they leave. That means writes where someone is removed
     from an org (`orgs.rs:385-390`) or from a team (`orgs.rs:521`).
4. **Stopping a share leaves chats on the machine.** Their next call says the machine isn't shared
   with their team, and sharing again lets them continue.
   - *Else:* clear their model machine, as removal does, so they must pick another model even if
     the share comes back.
5. **A share covers the whole machine:** every model its server lists.
   - *Else:* share model by model, which means a list kept in step with what the server lists.
6. **No limit on how many calls a shared machine takes at once in this plan.**
   - The ceiling: Ollama queues calls beyond its parallel slots, and the queue's wait counts
     toward the call's timeout (120 s per 8,192 reply tokens). With more than a few people on one
     GPU at once, long replies time out and end their turns.
   - The upgrade path: `director-machine models --parallel N`, plus a queue per machine in
     directord whose wait doesn't count toward the timeout.
   - *Else:* build that here.
7. **Agents can use shared machines too.**
   - A hire inherits its hirer's shared model. That needs only the new access check.
   - `overview` lists the shared machines that offer models, each named `gufo (Ana)`, and
     `delegate`'s `on` accepts that name.
   - *Else:* inheritance only.
8. **What teammates see of a shared machine:** its name, its owner's name, whether it's online
   and whether it offers models. Never its OS, folders, lock or model server address.

Assumed, not asked:

- **Teammates' conversations go to the owner's machine and its model server, which can log
  them.** The menu names the owner ("On gufo · Ana") so a teammate knows whose machine it is.
  Director shows the owner nothing of teammates' chats.
- **The lock doesn't stop shared model calls,** just as it doesn't stop the owner's today.
- **Calls cost $0.** They count in the team's spend as calls with no cost, as the owner's
  already do.
- **No paid calls.** Every check uses the fake streaming model server.

## Options

**1. What a share is.**

1. **A row per machine and team (pick).** The owner adds and removes rows. Everything else stays
   the owner's: folders, the shell, the lock, renaming, removing.
2. **Machines owned by the org.** Rejected. The lock is pinned to the owner's passkeys, and the
   folders and shell would need org-wide permissions. That's much bigger, and models don't need
   it.
3. **A model server URL saved per team, which directord calls directly,** like a key. Rejected
   here, for two reasons:
   - A hosted server would need its own route to the GPU, such as a tailnet on the VPS.
   - Any team manager could then make directord fetch any host, loopback and cloud metadata
     addresses included (SSRF).

   A machine's link reaches only the one server its owner configured. Option 3 could be its own
   plan, for internet-facing model servers that take a key.
4. **Today's workaround, no code.** Each teammate joins their own `director-machine` with
   `models` pointing at the GPU box's URL. That's one setup per person, each needs a route to the
   box, and a copy joined on the box itself must have its folders unshared.

**2. Where access is decided.**

1. **One function, `machines::model_access`, called by every path (pick).** Each model call
   calls it too, through `sessions::settings`. Then all of these follow from data the server
   already has, with no extra writes:
   - stopping a share;
   - moving a chat to another team;
   - the owner leaving the team;
   - deleting the team.
2. **Check at create and update, and clear chats when a share stops.** Rejected. Each of the cases
   above would need its own write, and missing one leaves a chat calling a machine it no longer
   may.

## Interfaces

```sql
-- Migration 34: the teams whose chats may use a machine's models, chosen by the machine's owner
-- (plans/shared-machine-models.md). A row counts only while its owner may use the team
-- (`machines::model_access`). Only adds.
CREATE TABLE machine_model_teams (
    machine_id INTEGER NOT NULL REFERENCES machines(id) ON DELETE CASCADE,
    team_id    INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (machine_id, team_id)
) STRICT;
CREATE INDEX machine_model_teams_by_team ON machine_model_teams (team_id);
```

```rust
// machines.rs

/// Whether a chat of `user`'s in team `team` may run its model on machine `id`. Yes when the
/// machine is `user`'s own (in any team, as today), or when its owner shares its models with
/// `team` (`machine_model_teams`) and may still use `team` (`teams::usable`). This is the only
/// place that decides: every path that names a model machine calls it, and so does each model
/// call, through `sessions::settings`. Folders and the shell keep `find`, owner only.
pub fn model_access(conn: &Connection, user: UserId, team: i64, id: i64)
    -> rusqlite::Result<ModelAccess>;

pub enum ModelAccess {
    Usable(OnMachine),
    /// The machine exists, but it isn't `user`'s and isn't shared with `team` now.
    NotShared,
    /// No such machine.
    Gone,
}

pub struct Machine {
    // ...today's fields...
    /// The teams its models are shared with, by id. Only its owner gets `Machine`.
    pub model_teams: Vec<i64>,
}

/// `GET /api/teams/:id/machines`: the machines whose models team `id`'s chats may use because
/// their owners share them, the caller's own included. 404 for a team the caller may not use.
/// Ordered by name, then owner.
pub struct TeamMachine {
    pub id: i64,
    pub name: String,
    /// The owner's account name.
    pub owner: String,
    /// The caller owns it.
    pub mine: bool,
    pub online: bool,
    pub offers_models: bool,
}

// PUT /api/machines/:id/model-teams/:team -> 204.
//   Only the machine's owner: 404 for anyone else, as the other machine routes answer.
//   404 for a team the owner may not use; 400 for a personal team.
//   Sharing again with the same team is 204 and changes nothing.
// DELETE /api/machines/:id/model-teams/:team -> 204.
//   The machine's owner, or a manager of the team. 403 for a plain member of the team; 404 when
//   the caller may see neither the machine nor the team. Already not shared: 204.
// GET /api/machines/:id/models?team=<id>: `model_access` for the caller in that team. Without
//   `?team=` it is the caller's personal team, so the owner's calls today don't change.
//   404 for `NotShared` and `Gone`; otherwise the errors are today's.
// DELETE /api/machines/:id: clears `model_machine_id` on every chat that names the machine,
//   whoever's it is. Clearing folders stays scoped to the owner's chats, the only ones that can
//   have them.
```

```rust
// providers.rs
pub enum NotReady {
    // ...
    /// Provider `machine`, on a machine that isn't the chat's account's and isn't shared with the
    /// chat's team now.
    /// "This chat's model machine isn't shared with its team; pick another model"
    NotShared,
}

// sessions.rs
pub struct Settings {
    // ...
    /// `Ok(None)`: another provider. `Ok(Some)`: the chat may use the machine now
    /// (`machines::model_access`). `Err(NoMachine | NotShared)`: otherwise.
    pub model_machine: Result<Option<OnMachine>, NotReady>,
}
// `Route::machine` stays `Option<OnMachine>`. `check_ready` and the turn turn the `Err` into
// `SessionError::NotConfigured` and `ChatError::NotConfigured`, as `NoMachine` is today.
```

Changes in `chat.rs`:

- `model_machine(user, team, provider, id)` takes the session's team and calls `model_access`.
- **Create:** the access check runs after the team is resolved, and again in the transaction.
- **Update:** when the update changes the model machine or the team of a session on provider
  `machine`, access is checked for the team the session will be in. An update that fails it is
  refused with "gufo's models aren't shared with that team".
- **Hiring:** `on` first matches the account's own machines by name, then the tree's team's
  shared machines as `gufo (Ana)`.

Changes in `auth.rs`:

- `delete_account` clears `model_machine_id` on every chat that names one of the account's
  machines, before it deletes the account.

The web app:

- **Settings → Machines.** A machine that offers models gets **Share models with**, with a
  checkbox for each non-personal team you may use. The control is hidden when you have no such
  team.
- **Settings → Organizations, each team's row.** It lists the machines shared with the team as
  "gufo · Ana", with **Stop sharing** for the owner and the team's managers.
- **The model menu.** More models gets a section for each online shared machine that offers
  models, headed "On gufo · Ana", listed from `/machines/:id/models?team=<the chat's team>`.
  - Your own machine shows once, as today, even when it is shared.
  - The merge of the two lists goes in `model-picker.ts`, so that `check:picker` tests it.
- **The model chip** names the machine as today: "qwen3 · gufo".
- **A chat whose share stopped** shows the `NotShared` message when you send, as an offline
  machine does now.

## Tests

The tests go in the repo, beside their neighbors. I'll watch each one fail with its step
reverted, using a mutant script as in the earlier phases.

- **`model_access`, on an in-memory database:**
  - **the owner:** `Usable` in their personal team and in an org team, with no share;
  - **the teammate:** `Usable` in the shared team, `NotShared` in another team of the same org;
  - **an org admin** who isn't in the team but may use it: `Usable`;
  - **the owner leaving and rejoining:** `NotShared` once the owner has left the team, `Usable`
    again once they rejoin;
  - **a deleted machine:** `Gone`.
- **Migration 34:**
  - a duplicate row is refused;
  - deleting the machine or the team deletes its rows.
- **Routes:**
  - **sharing:** a non-owner gets 404, an unusable team 404, a personal team 400, sharing again
    204;
  - **stopping:** the team's manager gets 204, a plain member 403;
  - **`GET /api/teams/:id/machines`:** each JSON object has exactly `TeamMachine`'s keys (no
    shares, lock or OS), and a team you may not use is 404;
  - **`GET /api/machines/:id/models?team=`:** 200 for a teammate while shared, 404 otherwise.
- **Chats, on the fake model server through a machine served in process:**
  - **Bob's chat runs on Ana's machine:** in Engineering, it stores a reply at cost 0 with
    `model_machine_id` set.
  - **Ana stops sharing:** Bob's next message is refused with `NotShared`, and the session keeps
    its `model_machine_id`. When she shares again, his next message runs.
  - **Moving the chat:** moving Bob's chat to his personal team is a 400.
  - **Removing gufo** while Bob's chat names it: 204, and Bob's chat asks for another model.
    Today this is a foreign-key 500.
  - **Ana deleting her account** while Bob's chat names her machine: it succeeds, and Bob's chat
    is cleared. Today this is a foreign-key failure.
  - **Deleting Engineering:** Bob's chat moves to his personal team and is `NotShared` there.
  - **Ana's own chats:** unchanged in every team.
- **Agents:**
  - Bob's foreman on gufo hires a worker, which inherits the model and runs.
  - `overview` lists `gufo (Ana)`, and `on: "gufo (Ana)"` hires onto it.
  - A machine that isn't shared is refused with a readable result.
- **The web app:** `check:picker` covers the merge of your own and shared machines: no duplicate,
  and your own machine listed first.

**End to end, free.** A script in the scratchpad, against a fresh data directory:

- **Setup:**
  - the QA daemon on port 7787;
  - two accounts: Ana, the first, and Bob, who joins Ana's org Acme and its team Engineering by
    invite;
  - a release `director-machine` joined to Ana, with `models http://127.0.0.1:11536/v1 --window
    32768` pointing at the fake streaming model server.
- **Two logins in one browser.** Ana signs in at `http://127.0.0.1:7787` and Bob at
  `http://localhost:7787`. They're different origins, so their cookies don't mix, and both pass
  the `Host` check.
- **The checks, each with a screenshot:**
  1. Ana shares gufo with Engineering in Settings → Machines.
  2. Bob's model menu shows "On gufo · Ana". His chat streams a reply, stored at $0, and his
     Usage shows the call under gufo.
  3. Ana stops sharing. Bob's next send says gufo isn't shared with his team. Ana shares again,
     and Bob's chat goes on.
  4. Ana removes gufo. Bob's chat asks for another model, and the daemon log has no 500.

## Steps

Each step leaves `cargo test --workspace`, fmt, clippy and `pnpm check` green, and updates its
docs in the same step (`docs/ARCHITECTURE.md`, `README.md`).

1. **Structural.** Add `model_access`, owner-only for now, and route every model path through it
   in place of `find`. `Settings::model_machine` becomes a `Result`. Behavior doesn't change, and
   the existing tests stay as they are.
2. **Removal and account deletion clear every chat's model machine.** Without shares, no other
   account's chat can name a machine yet, so nothing changes in use. A test that inserts such a
   chat by hand shows the foreign-key failure fixed.
3. **Shares on the server:**
   - migration 34;
   - the share and stop-sharing routes;
   - `Machine::model_teams`;
   - `model_access` reading shares;
   - `NotShared`;
   - the team-move check.
4. **What teammates use:** `GET /api/teams/:id/machines`, `?team=` on the models route, and the
   agents changes (`overview`, `on`).
5. **The web app.**
6. **The end-to-end check,** with its results recorded here.

No new dependencies.

## Risks, rollback, observable changes

- **Teammates' conversations pass through the owner's computer and model server.** Seeing them is
  part of what sharing a box you control means, but members should know, so the menu names the
  owner.
- **Sharing makes the owner a model provider to the team.** Their server decides what "the model"
  says, prompt injection included. Replies are read as untrusted, as every provider's are, and the
  sentinel reviews shell calls as it does today. A team manager can stop a share.
- **Load.** One GPU shared by many people: see question 6.
- **Migration 34 makes the database unreadable to older builds,** as every migration does. Rolling
  back after a deploy means restoring the backup taken before it. Each step is otherwise one
  `git revert`. Deploying needs your approval.
- **Observable changes:**
  - new routes: `PUT` and `DELETE /api/machines/:id/model-teams/:team`, and `GET
    /api/teams/:id/machines`;
  - `GET /api/machines/:id/models` takes `?team=`;
  - TS bindings: `Machine` gains `model_teams`, and `TeamMachine` is new;
  - a new `NotReady` message;
  - removing a machine, or deleting its owner's account, now also clears teammates' chats on it;
  - `overview` lists shared machines, and `delegate`'s `on` accepts `name (owner)`.

## Not in this plan

- Sharing model by model (question 5).
- A limit on a machine's calls at once (question 6).
- Showing the owner who used their machine, and how much.
- Sharing a machine's folders or shell.
- Sharing with one account outside a team.
- A model server URL saved per team (option 1.3).
