# http.rs's tests go to the files they test, and machines/ names its imports

Status: done. Approved 2026-11-28 as written (the 13 tests go where listed, and part B is in this
change), merged as `aaf3cb2` and deployed with director-0.1.0-7ef1364a16 the same day, though
nothing in it needed a deploy.

This is open question 4 of `plans/chat-split.md`, answered "a short plan of its own: each route
test moves to the file whose routes it tests, with no `lib.rs`". Part B gives `machines/` the
treatment that plan gave `chat/` ("Not the goal", `machines/`). Neither part changes what the
server does.

## The problem

- **`http.rs` holds other files' tests.** It is 6,588 lines. Its code ends at line 667, and its 75
  tests and 37 helpers and constants fill the rest. 21 tests test `http.rs` itself: hosts, origins, the public
  limit, headers, the CSP, caching, health and logging. The other 54 test other files' routes
  through the whole router: sign-up and sign-in, passkeys, sign-in approvals, provider keys,
  machines, orgs and invites. AGENTS.md says tests go in the file they test. So someone changing
  `auth.rs` has to know that half of its tests are in `http.rs`.
- **`machines/` still takes everything.** Each of its 6 files starts with `use super::*`, and
  `machines.rs` takes each file's items back whole with five more wildcards
  (`machines.rs:60-69`). They are the only wildcard imports left in the server outside test
  modules. I removed them in a scratch copy and compiled: 735 errors in `machines/`, a fifth of
  what the chat module had.

## Goal

1. Each of those 54 tests is in the `mod tests` of the file whose handlers it tests. `http.rs` keeps
   its own 21 and ends near 1,700 lines.
2. The shared helpers (`send`, `test_state`, `sign_up_as`, `signed_in`, `acme_with_invite` and 27
   more) are in `http/test_support.rs`, as chat's are in `chat/test_support.rs`.
3. Every `machines/` file lists what it uses, by name. A test fails if a wildcard import comes back
   anywhere in the server outside a test module.
4. Nothing behaves differently. No test body changes, only test imports. No change to the schema,
   the routes, the bindings or the manual.

Not the goal: a `lib.rs` and `tests/` (the "else" of chat-split's question 4); shorter files.
`auth.rs` grows from 1,842 lines to about 2,900, of which 1,636 are code.

## Where each test goes

Destination, then the number of tests and their lines:

| File | Tests | Lines | What they test |
| --- | --- | --- | --- |
| `http.rs` (stays) | 21 | 1,029 | hosts, origins, the public limit, headers, CSP, caching, health, logging, the public URL, OpenRouter's error statuses, one cross-account test |
| `auth.rs` | 18 | 1,050 | sign-up, sign-in, logins, passwords, the reset link, the profile, deleting an account |
| `orgs.rs` | 8 | 998 | invites, roles, teams, a team's spend and keys, the org and team limits |
| `passkeys.rs` | 8 | 444 | adding and removing passkeys, signing in with one |
| `machines/update.rs` | 4 | 410 | machine builds, downloads and updates |
| `machines/link.rs` | 1 | 361 | joining and linking |
| `providers.rs` | 7 | 329 | provider keys, a machine's models |
| `approval.rs` | 4 | 321 | approving a sign-in, in the browser and by email |
| `machines/sharing.rs` | 2 | 215 | sharing a machine's models |
| `chat/api/export.rs` | 1 | 138 | an account's export |
| `machines.rs` | 1 | 35 | a public server's join codes need a passkey |

13 tests touch more than one file. Each goes where most of what it checks is handled:

- **`auth.rs`:** the first account adopts the chats from before accounts; a limited login; changing
  the password ends sign-ins in progress; deleting an account.
- **`orgs.rs`:** a blank name is a 400; a member chats in a team without seeing its keys.
- **`passkeys.rs`:** signing in takes the passkey after the password.
- **`providers.rs`:** a machine's models are listed to its owner alone.
- **`machines/link.rs`:** a machine joins once and links with its token.
- **`machines/sharing.rs`:** a team's members see the machines shared with it.
- **`chat/api/export.rs`:** an account's export.
- **Stay in `http.rs`:** an unset OpenRouter key is a 503 (`http.rs` maps the error); another account
  sees and spends nothing of the operator's (machines, keys, chats and balance in one test).

Helpers used by one destination go with it: `add_passkey_fresh` to `passkeys.rs`, `ask_by_email`
to `approval.rs`, `api_key_info` to `providers.rs`, `all_builds` to `machines/update.rs`.

No test that moves uses a private item of `http.rs`. The four tests that do
(`is_loopback_host`, `content_security_policy`, `security_headers`, `HEALTH_DEADLINE`) stay.

## Steps

One commit each. Moves don't count toward the 200 lines; each step's own diff is import lines.
Every test passes at every commit.

1. **The helpers move to `http/test_support.rs`,** marked `pub(crate)` and only in test builds.
   `http.rs`'s tests import them by name.
2. **The 18 sign-up and sign-in tests move to `auth.rs`.**
3. **The passkey tests move to `passkeys.rs`, and the approval tests to `approval.rs`.**
4. **The provider tests move to `providers.rs`.**
5. **The org tests move to `orgs.rs`, and the export test to `chat/api/export.rs`.**
6. **The machine tests move to `machines.rs`, `update.rs`, `link.rs` and `sharing.rs`.**
7. **Each `machines/` file imports by name.** A script reads the compiler's errors and writes the
   imports, as chat-split's steps 1 to 4 did. If the import lines pass 200, it splits by file.
8. **`machines.rs` drops its five wildcards, and a test holds the rule:** no wildcard import outside
   a test module, anywhere in `crates/directord/src`.

## Checks

- **The bodies are the same.** A script collects every test function by name before step 1 and
  after step 6 and compares their text. All 75 must be there once, unchanged.
- **The count is the same:** 1,100 server tests before, 1,101 after step 8, which adds one.
- **`pnpm check`** at the end, and `cargo test -p directord` at each commit.

## Risks

- **Conflicts.** Any branch that changes `http.rs`'s tests or `machines/` conflicts with this one.
  Nothing else is in flight.
- **Rollback:** revert the commits. There is no schema, data or interface to undo.
- **Deploy:** nothing requires one. It can go out with the next deploy.
- **What you'll see:** nothing in the app. In the repo: a much shorter `http.rs`,
  `http/test_support.rs`, and `machines/` files that list their imports.

## Open questions (my pick first)

1. **The 13 tests that touch more than one file:** where listed above, or your call on any of them.
2. **Part B, `machines/`:** in this change as steps 7 and 8, or its own change later.

## Progress

- 2026-11-27: drafted on branch `http-tests`, from `main` at `f57a914`. Measured: the test map (a
  read of every test and the routes it calls) and the 735 errors (wildcards removed in a scratch
  copy, `cargo check -p directord --tests`).
- 2026-11-28: built in 8 commits, one per step; `machines/`'s imports (step 7) are one commit of about 215
  added lines. The server tests were 1,100 before and are 1,101 after (the added
  `no_wildcard_imports_outside_test_modules`, in `machines.rs`). All 75 tests moved out of `http.rs`'s
  `mod tests` (or kept there) with identical text, once each, by a script that compares every test
  function by name. `http.rs` is now 1,744 lines. `cargo test -p directord` passed at every commit.
- 2026-11-28: merged as `aaf3cb2` (pull request 18), after `scheduled-agents`. The two branches
  together passed `pnpm check` before either landed, so it was merged before its own CI run ended.
  `main`'s CI then failed on `aaf3cb2` from a bug in scheduled runs, not from this change; pull
  request 20 fixed it, and the release was built from that merge.
