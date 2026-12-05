# The context

What a chat's model is told, when that is read again, and how a long conversation is compacted
and recalled. Part of the [architecture map](../ARCHITECTURE.md). The chat itself is in
[chat](chat.md); how prompts are cached per provider in
[providers](providers.md#prompt-caching).

Code: `context.rs` (the system entry), `compaction.rs`, `chat_store.rs` (checkpoints, recall),
`chat/engine/prompt.rs` (the tools offered, the frozen prompt), and `director-machine`'s
`context.rs` (reading instruction files, skills and types on a machine).

## The system entry

With a branch's first message comes a `system` entry: the system prompt, in four parts, most
stable first (`context::system_parts`). An empty part is left out.

| Part | What it holds | Shared by |
| --- | --- | --- |
| Director's | The base rules (held to a size by a test), the role (a hire's type text, then Director's own lines, which don't name the hirer; their report, short, names the wiki pages changed only for a chat offered `wiki_write`, and a hired manager's lines its project page) and the papercuts line | Every chat of its kind |
| The account's | The user's standing instructions (the agents note), their machines (the stored facts and each one's About line, `context::machines_block`), the other notes the chat is told ([wiki](wiki.md#the-directors-notes)) and, for a chat with the `notes` tools, the list of memory pages (`context::memory_block`, [wiki](wiki.md#memory)) | The account's chats of that kind |
| The project's | The folders' instruction files, and the skills and types read from them | Agents of one kind in one folder |
| The chat's | Its computer, OS, folders, scratch folder ([machines](machines.md#scratch-folders)), hirer and the date; a manager's notes (`.director/notes.md` in its first folder, read with `Op::ReadText`, or why they couldn't be read); its task list (`tasks::told`, as at the checkpoint, when it has one and is offered `tasks_update`); the wiki's index and the pages it follows ([wiki](wiki.md#pages-a-brief-links)); the team wiki's skills and the team's and built-in types it can hire | This chat |

- **Breaks.** The entry records where each part begins (`breaks`), which the calls send apart:
  on Claude, each part but the last is cached at its end.
- **Frozen tools.** The entry also freezes the tools offered then, word for word.
- **Append only.** Every call sends the entry and its tools as they were written, so the request
  only grows: the provider's cached prefix holds, and so does Claude's thinking.
- **What the user sees.** `GET /api/prompt?kind=&team=` shows what every new chat of a kind is
  told, built as its prompt is, for the web app's Prompt tab ([wiki](wiki.md#the-directors-notes)).

## Checkpoints

The prompt data (instruction files, skills, types, the notes, the memory pages' list, a manager's
notes, the wiki's index and followed pages, and the machines) is read only at a checkpoint (`chat_store::is_checkpoint`), which writes a fresh
system entry. A checkpoint is:

- a branch's first message;
- a compaction;
- a change the user made to the chat's role, computer or folders, or to the rules for its tree;
- a new revision of a wiki page it follows, or a brief that changes which ones
  ([wiki](wiki.md#pages-a-brief-links));
- a tool offered that the system entry didn't freeze: a toolset shown again, a tool no longer
  denied, a tool a new build adds. A build's new wording of a tool waits for one.

The entry's `reloaded` names what changed since the branch's last, shown on its folded row. A
changed file, note, index or About line is found by its SHA-256.

**Between checkpoints** a message or a wake reads nothing (no machine round trip). Only a new date
or frozen tools turned off come, as a `context` entry the model gets ahead of the message's text.
An edited `AGENTS.md`, note or About line waits; Compact loads it now. A branch from before system
entries, or from before frozen tools, gets them with its next message.

## Instruction files and skills

Read at a checkpoint, in one round trip to the computer holding the folders (`Op::LoadContext`):

- **Instruction files:** the first of `AGENTS.md` or `CLAUDE.md` in each folder and its parents
  within what that computer shares. At most 32,000 characters each and 64,000 in all, cuts marked.
  Never one that is, or links to, a name the file tools protect (a `.env` or a key, say), which is
  skipped with the reason.
- **Skills:** each folder's `.agents/skills/*/SKILL.md` and `.claude/skills/*/SKILL.md`, of which
  the model sees the name, description and path, as in pi.
- **The team's,** from the database, no machine needed:
  - for a chat offered the wiki, its team wiki's `skills/*` pages (the first 50 by path, in a
    `SKILL.md`'s format, read by the machine's own frontmatter reader) whose names its folders'
    skills don't take, listed with a `page` to read with `wiki_read`;
  - for an agent that hires, the team's agent types ([agents](agents.md#agent-types)).
- **When the folders can't be read** (an offline or older machine), the branch keeps the files,
  skills and types it had, the team's as they were then, and the system entry shows why.

## Compaction

`compaction.rs`, as in pi. Nothing is cut silently: every call sends the whole branch since its
last compaction.

**When.** Before a call whose context is past the account's share of the model's window
(`compaction::ContextLimits`, 75% by default) or its number of tokens (50,000 to 10 million; the
default, 10 million, leaves it to the share), or within the reply limit (at least 16,384 tokens)
of the window; once a turn when a provider refuses a call as too long; when the model asks
(`context_compact`, after the step's tool results are in); and by hand
(`POST /api/sessions/:id/compact`, with an optional focus).

**What.** All but the newest ~20,000 tokens (never parting a tool result from its call) are
summarized into a `compaction` entry, followed by a fresh system entry with the tools offered now
and the prompt data read again (a checkpoint). From then on the model is sent the summary, the
user message the cut fell inside of (word for word), and the entries kept.

**How** is the account's choice (`compaction::Compactor`, `director_settings.compaction`):

- **cached** (the default): the session's own model is sent the turn's next request, tools and
  options included, plus `CACHED_PROMPT`, so the provider reads all but the newest step from its
  cache. A reply that calls a tool is no summary. A request past the reply's room, or refused as
  too long, is summarized from the transcript instead, on the same model.
- **fast**: the account's fast tier is sent the transcript. With no fast tier it can call now, a
  notice says why and it goes cached.
- **The transcript** goes whole when it fits the summarizer. Else its longest tool results (over
  2,000 tokens) are summarized on their own first, 8 at a time, only as many as it takes; if it
  still doesn't fit, it goes in parts, each updating the last part's summary. Nothing is cut, and
  the entry says how it was made.
- **Ids.** Each line of the transcript starts with its entry's id (`#1234`, as the history tools
  show it), and the summarizer ends each point with the ids it came from, so the agent can open
  them without a search. It keeps each report from an agent the chat hired (`agents::REPORT`)
  as its agent, its finding and its id. A cached summary has none: its model never saw them.
- **Reply limit.** Every summary call may use up to 32,768 tokens, thinking included
  (`SUMMARY_REPLY_TOKENS`), or less: the model's own most, an eighth of its window, and never
  less than the chat's own limit. When the model's most isn't known, the chat's limit stands.
  A model that thinks first over a long conversation can spend 8,192 tokens before it writes.

**Limits.** A conversation compacting can't bring under the share still goes, up to the reply's
room. One whose compaction failed goes on too, and is tried again once it grows by a warning step
(`ContextLimits::retry_at`, a tenth of the window by default), since warnings stop at the share
and the model isn't told again; the notice says at about how many tokens. Past the room a failed
compaction stops the turn.

**The window** is the provider's (Anthropic's list, OpenRouter's catalog, the catalog entry
OpenAI's model is priced as), else assumed to be 128,000 tokens. Ollama cuts long prompts itself
at its own `num_ctx`, unseen.

**The estimate** is the newest call's reported tokens since the last compaction, plus characters
÷ 4 of what came after, plus its files' estimates ([chat](chat.md#files)). A reply that said and
called nothing doesn't count as that call: a summary call that wrote nothing is stored as one,
with the summarizer's prompt as its tokens (`chat_store::reported_since`).

**Spend.** Every call a compaction makes counts in the spend, and is held against the budget first
([spend](spend.md#budgets-and-the-hold)): the summary call on the `compaction` entry, the calls
before it as a tool's paid work (`tool_spend`, `compaction-<first kept>`). A summary call that
writes no summary is stored as an empty reply, which no request sends, so it counts too.

## Context warnings

At each of the account's warning levels (by default 300,000 tokens or half the window, whichever
comes first, then every tenth of the window), the first tool result of the step that reaches it
says how full the context is (`compaction::context_note`), once. The result keeps the level
(`context_note_tokens`), and a compaction starts the levels over; a result it kept is sent
without its note (`compaction::without_context_note`), whose count and advice it ended. Only a
chat that sends
`context_compact` and may run it is told.

Settings → Director sets the levels, the share that compacts and how.

## Recall

`tools.rs`, `chat_store.rs`. Compaction removes nothing from the store, so when the `history`
toolset is offered, the summary ends with a note saying the words before it can be found again,
and as which entries: from the branch's first, since each summary updates the last, to the newest
it summarized (`compaction::recall_note`).

- **`history_search`** runs a regex over the branch's user messages, replies (with their calls)
  and tool results from before the newest compaction, newest first. It lists each hit as `#id`,
  kind, minute and a line around the match.
- **`history_read`** reads the branch on screen from an id onward, each entry cut at 20,000
  characters and 40,000 in all, ending with where to read on.
- **`agent`.** Both take an agent below the caller (any the account hired, for a chat with the
  Director), whose whole branch they then read; anyone else's is "no such agent".
- **Reads.** Both run on the read connections ([database](database.md#read-connections)). A search
  reads in pages of 100 entries or about 2 MB, and stops after 64 MB, saying so.
- **A chat under way** gets these tools with its next message (a fresh system entry, as for any
  tool a new build adds), and the note with its next compaction.

## The context endpoint

`GET /api/sessions/:id/context` returns:

- the session's spend;
- an agent's budget: what its tree spent and holds, and what is left of it or of a budget above it
  that leaves less;
- the context window: the model's window (and whether it is assumed), where it is warned and where
  it compacts, and what the next call sends, split into system prompt, tool definitions and
  messages (the estimate above, split at characters ÷ 4);
- the latest 200 model calls, compactions included, each with its tools, tokens, prompt-cache hits
  and cost.

Plans: `plans/harness-core.md`, `plans/prompt-layers.md`, `plans/unified-director.md`,
`plans/append-only-requests.md`, `plans/cheap-compaction.md`, `plans/compaction-warnings.md`,
`plans/superagent.md`.
