# The chat

A chat (a session) is one conversation with an agent: its transcript, its branches, the files
sent in it, and what a user can do to it. Part of the [architecture map](../ARCHITECTURE.md).
What the model is told is in [context](context.md); how a turn runs in [turns](turns.md); agents
and their trees in [agents](agents.md).

Code: `chat.rs` and `chat/` (the agent loop, mapped in [the code](../ARCHITECTURE.md#the-code)),
`sessions.rs` (the API types and their SQL), `chat_store.rs` (the transcript), `files.rs`; the web
app's `/chat`.

## Sessions

- Each user has many sessions. Every chat the user starts is a chat with their Director, or with
  a project's manager when it has folders ([agents](agents.md#roles)).
- A session belongs to one account, private to it until its owner shares it ([Sharing](#sharing)),
  and runs in one team, whose keys pay ([accounts](accounts.md)).
- It has its own provider, model and options ([providers](providers.md)), its own tool settings
  ([tools](tools.md)), and at most one running turn.
- Its transcript is the `chat_entries` rows that carry its id: user messages, replies, tool
  results, notices, system and context entries, compactions.

## Versions and branches

- A session's entries form a tree (`parent_id`).
- Editing or retrying a user message stores a new version of it (`version_of`), which follows the
  same entry, and the turn continues from there. An edit is never queued, since it forks what a
  running turn works on.
- The session's `head_id` is the newest entry of the branch on screen (a trigger keeps it,
  [database](database.md#triggers)). Everything that reads "the transcript" (the page, the
  model's history, repairs, the context) reads the path from the head back.
- `POST /api/sessions/:id/branch` moves the head to another version's newest entry.
- Spend counts every branch.

## Files

`files.rs`. A user message, a new chat's first included, may carry files.

- **Limits:** images (PNG, JPEG, GIF, WebP) 5 MB each, PDFs 20 MB, UTF-8 text files 256 KB; at
  most 10 files and 25 MB together. They come as base64 in the message's JSON (`files`, under a
  36 MB body limit), and the message's text may then be blank.
- **Kinds.** The kind comes from the bytes, never the name; an SVG is refused. Claude Code and
  Codex chats take text only.
- **`keep`** attaches files of the chat again: a retry keeps its message's, an edit some.
- **Stored once.**
  - A file's bytes are `<data dir>/files/<2 hex>/<sha256>`, written durably before the row that
    names it (`chat_files`, never updated) is committed, and only once nothing else can refuse the
    message.
  - A link (`chat_message_files`) puts it on a message or a queued one, in order, and moves to the
    entry when the queue is delivered. A message's versions link the same row, so a file counts
    once into its chat's storage: 200, plus its name, plus its bytes.
  - The startup sweep removes the files no row names: a crash's leftovers and deleted chats'.
    Backups copy each file once ([hosting.md](../hosting.md)).
- **In every call.** `history` names a branch's files, and each call reads them off the database
  (`turn_call::with_files`): the newest first, up to 100 files and 32 MB. An older one is sent as
  a line (`[a.pdf: not sent, past the 32.0 MB a call carries]`), and so is a file of a kind the
  chat's model, changed since, is known not to read (a new one is refused). How each wire carries
  them is in [providers](providers.md#files-in-a-call).
- **The context estimate** counts an image as 1,600 tokens, a PDF as its bytes ÷ 25 (at least
  4,000) and text as its characters ÷ 4.
- **Elsewhere.** The compaction's transcript and the history tools name a message's files
  (`Attached: a.png, b.pdf`). A hire is told none of them, so a brief must carry what it needs.
- **Served** from the UI's origin, sandboxed ([security](security.md#what-the-server-serves)).

## What the user sees

In a chat nobody hired (the Director's, a manager the user started, a scheduled run), the agents'
work is folded away (`plans/shared-pages.md`), so the user reads what was said to them.

- **The end of the work.** A reply with text that ends its turn while nothing in the chat's tree
  works or waits (`finished::ends_work`, from `idle_tree`) is marked as it is stored
  (`chat_entries.to_user`, in the insert's transaction), since the events stream sends each entry
  once. The chat shows it whatever started the turn.
- **`user_tell`** (the `user` toolset, the Director's alone): a message to the user while agents
  still work, a question only they can answer or news they must have now. It shows as the
  Director's message and goes to the notifier as finished work does (`Chat::tell_user`).
- **The fold** (`transcript.tsx`). Each run of turns that agents' messages started (reports, asks,
  wakes) is one row, "Working · 3 agents" while it runs and "14 min · 2 reports" after, which opens
  in place and links to the team view. Under it show only the marked reply, each `user_tell`,
  notices, and a call waiting for the user.
- **Asks held below.** An ask the user holds anywhere in the tree shows as a card under the
  transcript (`AskCard`, from `/agents`), answered as on the Agents page.
- The Director's prompt says the same: while work goes on, end a turn on an agent's message without
  text, and say what came back in the reply that ends the work.

## What was sent

No request body is stored. Every input of a call is an entry (the system prompt included), so the
transcript is the record.

- **`GET /api/sessions/:id/request`** returns the exact body the next call would send, built by
  the same code the turn uses, without the headers, a file's bytes shown as its type and size.
- **`GET /api/sessions/:id/export`** downloads the session as JSON Lines (format 2): a header,
  then every entry of every branch with its `parent_id`, without providers' native content. A
  user entry lists its files without their bytes.
- **The context endpoint** (the window, what the next call sends, the latest calls) is in
  [context](context.md#the-context-endpoint).

## Titles and labels

`summaries.rs`, `chat/engine/summaries.rs`.

- **A new chat's title** is its first message's first line (`sessions::title_from`).
- **Labels.** A message the user typed that runs past 60 characters, whitespace collapsed, gets a
  label of at most 60 from a free model, cut at a word when the model's reply is longer. Agents'
  briefs and reports get none.
- **The first message's label** becomes the title while the title is still that first line, so a
  renamed, scheduled or hired chat keeps its own, and `updated_at` stays.
- **The rail** previews labels, which `SessionState::summaries` carries (a `BTreeMap`, so an open
  chat's events stream sends `state` again only when one lands).

**The worker.** `Chat::run_summaries` is one task for the server, started unless
`DIRECTOR_SUMMARY_MODEL` is `off`.

- It labels the newest message due first, one call at a time and at least 3 s apart, on the chat
  team's key.
- **Models:** Gemma 4 26B A4B, then Nemotron 3.5 Lightning, unless the variable names others. Only
  `:free` OpenRouter ids or `ollama:<model>` are taken, so it never spends; a paid model stops the
  daemon from starting.
- **The call:** a short prompt, two example messages with their titles as earlier turns, then the
  message's first 1,500 characters between `<message>` tags, as text to title rather than a
  request. No tools and no thinking, at most 100 tokens within 30 s. What led there:
  - sent bare, a small model did what the message asked;
  - told only the rules, it wrote lists of keywords;
  - sent 4,000 characters of steps, it titled them by one step;
  - shown an example in Spanish, Gemma titled short English messages in Spanish, so the examples
    are in English only.
- **When:** a user message stored anywhere pokes it (`summaries_due`); otherwise it looks again
  within an hour.
- **Failures.** Each passes to the next model.
  - When none gave a label and one was limited (429) or out, the worker waits 60 s, doubling to an
    hour, and counts nothing.
  - Otherwise the message is tried again in 10 minutes, and after 3 failures keeps its first
    words. So does a message whose account has left its team.
  - A team without the key, or whose key was refused (401, 403, 402), is passed over for an hour
    or until a message comes.
  - A key with 10 or fewer free requests left today (OpenRouter's `/key`, read at most every 10
    minutes, counted by key, since the owner's teams share the server's) is kept for its chats.
- **Stored** in `summaries`, one row per message tried: the label (NULL while it fails), the
  `provider:model` last called, attempts, the last error and when to retry. It goes with its
  entry.

## Star, rename, archive and delete

`PATCH /api/sessions/:id` stars, archives or renames (`starred_at`, `archived_at`; `title`,
trimmed, one line of 1 to 80 characters). None moves `updated_at`. The list puts starred chats
first and archived ones last.

| Action | For |
| --- | --- |
| Star, rename, delete | A chat nobody hired (400 on a hire) |
| Archive | Any agent |

Why not a hire: a hire's spend counts against every budget above it, so deleting one would hand
that money back unseen, and its hirer named it and finds it by that name.

- **Archive** stops the agent and every agent below it as Stop does: a running turn ends and
  reports "stopped" to its hirer. Only the agent itself is marked.
  - It comes back on Unarchive, on the user's next word in it or in any agent below it
    (`sessions::attended` clears the mark up the chain), and on a brief from its hirer.
  - `agents_overview` says "archived by the user" on its line, and `BoardAgent` has `archived`.
  - `agents::held_asks` (the Agents page's "Needs you") leaves out the asks of an archived agent
    and of the agents below it (`sessions::archived_in_chain`).
- **Delete** (`DELETE /api/sessions/:id`) takes the chat's hires with it.
  1. It stops the tree, and claims each of its chats as its turn ends (at most 10 s, else 409).
  2. In one transaction it keeps the tree's calls and reviews as `deleted_spend` (by team,
     account, day, source, provider, machine and model), and deletes the tree. Its entries, queue
     and reviews go by `ON DELETE CASCADE`.

  A team's spend and the ledger add `deleted_spend`, so a delete lowers neither
  ([spend](spend.md)). Stop, archive and delete also cancel the tree's timers and stop its
  background commands ([agents](agents.md#waking-later)).

## Sharing

An owner shares a chat nobody hired with its team, which then reads it and its hires, live and
read only (`plans/chat-sharing.md`).

- **Sharing.** `PATCH /api/sessions/:id` takes `shared` (`chat_sessions.shared_at`), from the
  owner, without moving `updated_at`. 400 on a hire, and on a chat in a personal team.
- **Who reads it** (`sessions::shared_with`): every account that may use its team
  ([accounts](accounts.md#organizations-and-teams)), an org's owners and admins included, while
  its owner still may. Checked on every read, and the same 404 as a missing chat otherwise.
- **It ends** when the chat moves to another team (a trigger clears `shared_at`, so deleting a
  team ends it too, [database](database.md#triggers)), when it is deleted, and on Stop sharing. A
  change that moves it and shares it shares it with the team it moves to.
- **What a viewer is sent.** The read routes take a `Readable` ([security](security.md)): the chat
  and its pages, its events, its files, its team view and stream, and its export. A viewer isn't
  sent the system and context entries, which hold the owner's notes, machines and memory pages
  (`chat_store::Reader`), nor the queued messages or the tool settings; `Session::shared_by` names
  the owner. The next request and the context estimate stay the owner's.
- **The list.** `GET /api/sessions/shared` lists the chats shared with the account, newest first,
  archived ones left out; the session list stream sends it as `shared`
  ([turns](turns.md#event-streams)).
- **Tool results** show what the owner's machines read, as they are. The share asks first and
  says so.

Plans: `plans/director-chat.md`, `plans/message-actions.md`, `plans/chat-attachments.md`,
`plans/summaries.md`, `plans/director-chats.md`, `plans/team-view.md`, `plans/workspace.md`,
`plans/chat-sharing.md`.
