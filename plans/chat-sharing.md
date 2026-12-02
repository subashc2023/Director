# Sharing chats with a team: read-only, live

Status: approved 2026-12-02. Asked for when the user's cousin joined their server ("we should be
able to share chats … within the family").

## The problem

- **A chat is its account's alone.** `sessions::get` reads a chat only for its `user_id`, and every
  route on one chat takes `Mine` (`chat/owned.rs`, `plans/ownership-by-type.md`), so another
  account gets a 404. That holds inside a team too: a team shares its keys, its wiki and the
  machine models shared with it, never its chats (architecture/accounts.md).
- **So a family on one server can't show each other anything.** The only way is the Context tab's
  Export chat, a JSON Lines file to send by hand, which nobody can read as a chat.
- **Sharing a transcript as it is would leak more than the chat.** A chat's `system` entry holds
  the account's part of the prompt: the agents note, the other notes, the machines' facts and the
  memory pages' list (architecture/context.md). Its `context` entries hold what changed in them.

## Goal

1. **The owner of a chat can share it with the chat's team**, and stop sharing it, at any time.
2. **The team reads it live:** each member, and each owner or admin of the team's org (everyone who
   may use the team, `teams::usable`), sees the chat in a "Shared with you" group. It opens as the
   owner sees it, streaming as it runs, with its files and the agents it hired.
3. **Read only.** A viewer can't send, stop, approve, branch, compact, change or delete anything,
   and nothing a viewer does counts as the owner's attention.
4. **Only the chat.** System and context entries, the next request and the context estimate stay
   the owner's. A viewer sees what was said and what the tools did, as the owner chose to share.
5. **Phase 2, optional: Continue in my chat.** A viewer starts a chat of their own from a shared
   one, with its messages attached, on their own model, keys and budget.

## Not the goal

- **Replying in someone else's chat.** The chat's agent works with its owner's machines, notes and
  budget. A viewer's message would run commands on the owner's computer (Options that lost).
- **Every chat in a team, shown by default.** Each chat was started on the promise that it's
  private; sharing one is the owner's act, chat by chat.
- **Links for people without an account.** Everyone in a family has an account on the server.
- **Sharing with one person.** The team is already the unit that shares keys and a wiki. A family
  that wants a smaller group makes a team for it.
- **Notifications.** A shared chat appears in the viewer's list; no push or email says so.
- **Memory for viewers.** A shared chat is remembered for its owner, as now, never for a viewer.

## Design

### Who may read a chat

- **`shared_at`** on `chat_sessions`: when its owner shared it, or NULL. Only a root chat
  (`parent_id IS NULL`) is shared; its hires are read through it.
- **A chat is readable by an account** that owns it, or when its root's `shared_at` is set, the
  account may use the root's team (`teams::usable`), and the team isn't a personal one.
- **Checked on every read.** An account that leaves the team, or whose org role changes, loses the
  chat on its next request; nothing is copied to it.
- **Ends on its own** when the chat moves to another team (the owner shares it again there, if they
  want), and when it's deleted. Archiving it hides it from viewers' lists, and they can still open
  it by its address while it's shared.

### On the server

1. **`Readable`**, beside `Mine` in `chat/owned.rs`: the chat, the account reading it and whether
   it's the owner, made only by `Chat::readable`. `Mine` turns into a `Readable`, never the other
   way, so a write route still can't be reached without ownership.
2. **The read routes take `Readable`:**
   - `GET /sessions/{id}`, the chat and its entries;
   - `GET /sessions/{id}/events`;
   - `GET /sessions/{id}/files/{file}`;
   - `GET /sessions/{id}/team` and `.../team/events`;
   - `GET /sessions/{id}/export`.

   Every other route keeps `Mine`, including `.../request` and `.../context`, which show the
   prompt.
3. **What a viewer is sent.** The same entries without `system` and `context` ones, in pages and
   in the stream alike (`chat_store::entries` gains a filter). The `Session` they get leaves out
   the owner's settings that only the Config tab shows (tool policies, hidden toolsets), and says
   who shared it and that it's read only.
4. **Sharing.** `PATCH /sessions/{id}` takes `shared: true | false`, from the owner, for a root
   chat in a team that isn't personal (otherwise 400, "share a chat from a team, not your personal
   one"). Moving the chat to another team clears it in the same transaction.
5. **The list.** `GET /sessions/shared` gives the chats shared with the caller, not their own:
   each with its owner's name and team, newest first, archived ones left out. The session list
   stream sends it beside the account's own, re-read when it reads those (`Chat::list_changed`).

### The web app

- **The owner** finds Share with {team} in a chat's menu, with one line on what shows: everything
  said and every tool's result, not the notes. A shared chat has a small mark in their list.
- **The viewer** finds "Shared with you" in the chat list, by owner. A shared chat opens at
  `/chat/:id` as usual, read only:
  - the composer gives way to "Shared by {name}";
  - the message actions are gone;
  - the right sidebar shows only the tabs that read the chat;
  - the team view opens, without its controls.

### Phase 2: Continue in my chat

A viewer's Continue button starts a new chat of their own, in a team they choose. Its first
message carries the shared chat's messages and replies as a text file in Markdown
(`plans/chat-attachments.md`), with the tool results left out. It costs the viewer's budget and keys, and nothing links the two
chats afterwards.

### Schema

Migration 74: `chat_sessions.shared_at TEXT CHECK (shared_at IS NULL OR parent_id IS NULL)`, and an
index on `(team_id) WHERE shared_at IS NOT NULL` for the shared list.

## Options that lost

- **Replying in a shared chat.** It would need every message to say who wrote it, the owner's
  approval for each tool a viewer's message sets off, and spend split between two people. Even then
  the agent would act with the owner's machines and notes. Continue in my chat gives most of the
  value with none of that.
- **A team setting that shows all its chats.** Simpler to build, but it changes what existing chats
  promised. It could come later as a default for new chats in a team.
- **A copy at the moment of sharing.** No live view, and two versions to tell apart.
- **Public links.** An unguessable link is still a password in a URL, and nobody here needs one.
- **A list of people per chat.** More to manage than the team, which a family already has.

## Risks

- **Tool results show what the owner's machines read**: file contents, command output, paths, and
  sometimes a secret a command printed. The share line says so, and the owner can unshare at once.
- **A route forgotten on `Mine`'s side is merely unshared**, which is safe. The risk is the other
  way: a route given `Readable` that writes. Every write is a `POST`, `PATCH` or `DELETE`, and a
  test calls each of them as a viewer and expects a 404.
- **Entries filtered for a viewer** must stay filtered in each place that reads them: the page, the
  stream, the export and the team view. Each has a test with a system entry in the chat.
- **More events streams.** Each viewer holds one while a chat is open, counted like the owner's.

## Decided

Approved as written, 2026-12-02:

1. **Read only**, with Continue in my chat (Phase 2) for anything more.
2. **Chat by chat**, by the owner, rather than every chat in a team.
3. **The chat's team** as who sees it, its org's owners and admins included.

## Progress

- [x] Migration 74: `shared_at` and its index, and a trigger that ends it on a move
- [x] `Readable`, the read routes on it, and entries filtered for a viewer
- [x] Sharing and unsharing, and moving a chat ends it
- [x] `GET /sessions/shared` and the list stream
- [x] Web: share from a chat's menu, and its mark
- [x] Web: "Shared with you", and a chat read only
- [x] Phase 2: Continue in my chat
- [x] Docs: chat, accounts, security, database, turns, web app, README
- [ ] A live try on the server, with the cousin's account

### As built

- **A move ends sharing in a trigger** (`chat_sessions_unshare`), so a team's deletion, which moves
  its chats home, ends it too.
- **Its owner must still be able to use the team**, as well as the reader: a chat stops showing
  once its owner leaves.
- **A viewer isn't sent the queued messages** either, which are the owner's until a turn takes
  them.
- **"Shared with you" is one group**, newest first, each chat with its owner's name, rather than a
  group per owner: a family shares a few.
- **A viewer gets no right bar** rather than some of its tabs: Config and Tools are the owner's
  settings, and the team view shows the tasks.
- **Continue in my chat is in the web app alone:** it builds the file from the pages it reads and
  opens a draft with it attached, so nothing is sent until the viewer sends it.
