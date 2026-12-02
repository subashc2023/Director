# Accounts, organizations, teams and keys

Who an account is, what it belongs to, whose keys pay, and how much it may store. Part of the
[architecture map](../ARCHITECTURE.md). Signing in is in [security](security.md); a team's spend
in [spend](spend.md).

## Accounts

`auth.rs`; the web app's `/setup`, `/signin` and `/account`.

- **The first account** is made at first-run sign-up, and is the server's owner (the operator).
- **Later ones** sign up with an invite link, `/invite#<token>` (the fragment keeps the token out
  of server logs), which joins its org in the same transaction. An invite works once, for 7 days.
  Where sign-up is open (`DIRECTOR_SIGNUP=open`), an account can also sign up without one, with a
  personal team of its own.
- **Deleting an account** (`DELETE /api/me`, with the password) is one transaction:
  1. its chats everywhere, shared teams' too (chats are the account's, and their spend goes with
     them);
  2. the orgs it alone is in, with their teams and keys;
  3. the account, with its logins, machines and memberships.

  The key store is reloaded after. It is refused for the server's owner (403), while a chat of the
  account runs a turn (the stored `turn`), and while it is the only owner of an org others are in
  (409, naming it).
- **The export** (`GET /api/me/export`, Settings → Profile) is JSON Lines: the account, each org
  it is in with its role and the teams it is in, then each of its chats as that chat's own export
  writes it ([chat](chat.md#what-was-sent)). No secret is in it: no password hash, login, saved
  key, token or machine.

## Organizations and teams

`teams.rs` finds a team; `orgs.rs` changes who is in what.

- **The personal org.** Every account has one, with one team, made at sign-up, which never
  changes.
- **An org made on purpose** has members with a role (owner, admin, member), teams, and invites.
  Owners and admins manage it; only owners delete it or make owners, and one owner always stays.
- **What belongs to a team:** saved keys and chats. A chat also stays its account's, private to
  it until its owner shares it with its team, which then reads it ([chat](chat.md#sharing)).
- **Which teams an account may use:** a team it is in, and every team of an org it owns or
  administers. Each query that finds a team for an account holds it to that.
- **The team a request works in** comes from the login and `?team=<id>`, else the personal team,
  and a route takes it as an argument (`Team`). A chat names its own team, and stops making model
  calls when its account may no longer use it. Deleting a team moves its chats to their accounts'
  personal teams.
- **Who paid.** Each model call records the team that paid (`chat_entries.team_id`); a team's
  spend sums them, for its managers (`GET /api/teams/:id/spend`).
- **The operator's org.** The first account's org is marked as the operator's. Its team uses the
  deployment's own keys (the environment, `Team::deployment_keys`), and only that account may use
  "This computer", the daemon's own disk. A server with a public URL offers that disk to nobody:
  `Machines` refuses everything asked of it there.

## Keys

`keys.rs`.

- **Slots.** Each key is a slot named by its environment variable: `OPENROUTER_API_KEY`,
  `OPENROUTER_MANAGEMENT_KEY`, `ANTHROPIC_API_KEY` and `OPENAI_API_KEY`. Ollama needs none. A
  service a tool calls has slots too (`providers::services`): `TAVILY_API_KEY`, for `web_search`,
  listed by `GET /api/providers/services`.
- **Values.** A key saved through `PUT /api/providers/keys/:name?team=<id>` is that team's, and
  wins over the environment (`.env` included). The environment's keys are the deployment's, used
  only by the operator's team.
- **Sealed.** Saved keys are sealed with AES-256-GCM in `provider_keys`: the slot name is the
  associated data, and the master key is `<data dir>/secret.key`.
- **Reads.** Every client reads the store on each request, so a saved key applies at once.
- **What clients see:** only a key's source and, if they manage its team, its last four
  characters. In memory a key is a `Secret`, which never prints.
- **Who changes them:** only a team's managers, the owners and admins of its org (a personal
  team's owner). Its members use the keys without seeing them.

## Storage limits

`storage.rs`. The counts themselves are kept by triggers ([database](database.md#triggers)).

- **Chats.** An account's chats, hires' included, are held to `DIRECTOR_CHAT_STORAGE_MB` (2 GB).
  At the limit, what the account starts answers 409, and a running turn stops at its next model
  call (`Turn::reserve`, compaction's calls included) or before a harness worker's CLI starts.
- **The wiki.** An org's wiki (all its teams' pages and their history) is held to
  `DIRECTOR_WIKI_STORAGE_MB` (128 MB) in `wiki::write`. A team's managers delete a page with its
  history to make room: a live one in the Wiki page, a deleted one in Settings → Usage.
- **Caps.** An account owns at most 5 orgs besides its personal one, and an org has at most 20
  teams, so one account's bound is the chat limit plus 6 wiki limits.
- **The operator** is counted, never limited: neither the limits nor the caps apply to its
  account and personal org.
- **Shown.** Settings → Usage shows both against their limits, with the 20 biggest chats and, for
  an org's owners and admins, its 20 biggest deleted pages (`GET /api/me/storage`). The account
  menu warns from 80% (`AuthState.storage`).
- **Deleting** frees room under the limit at once, not disk: SQLite reuses the pages, and
  nothing runs `VACUUM`.

Plans: `plans/organizations-and-machines.md`, `plans/workspace.md`,
`plans/providers-and-tool-policy.md`, `plans/storage-limits.md`, `plans/director-chats.md`.
