# Short summaries: chat titles and the rail's previews

Status: **deferred.** Proposed 2026-11-13 and never approved. Nothing here is built. The rail itself
(`apps/web/app/message-rail.tsx`) is built, uncommitted, and previews each message's first words.
This plan makes the preview, and new chats' titles, a summary where the message is long.

## Goal

In the user's words: "On hover, it can even preview the first few words of the user message or a
short summary we are going to need short summaries for a few other things, like the titling of
the chat should be based on a summarizer. Let's use Openrouter free models for this, or Nvidia
Nemotron or something along those lines."

1. Each user message that is too long to be its own label gets a summary of at most 60
   characters. The rail's preview shows it; a short message shows its own text, as now.
2. A new chat's title is the summary of its first message, not that message's first line.
3. Made by OpenRouter's free models, Nemotron first.

## What exists today

- A session's title is set once, at creation: `sessions::title_from` (the first non-blank line,
  cut to 80 characters) in `Chat::create` (`chat.rs`, next to `check_workspace`). There is no way
  to rename a session (`SessionUpdate` has no title).
- User messages are stored by `chat_store::insert_user` (`chat_store.rs:182`), from
  `Chat::create` and `Chat::send` (`chat.rs:602`). An edit or retry is a new entry, a version.
- `Inference::complete` (`inference.rs:136`) already makes one call to any provider with the
  right key and wire and prices it. `effort: Some(Effort::None)` turns OpenRouter's reasoning
  off. A 429 comes back as `ChatError::Unavailable`, without its Retry-After.
- OpenRouter's `/key` reports `free_model_daily_requests {used, limit}` (`FreeModelRequests`,
  `openrouter.rs:108`), and the Usage page shows it.
- OpenRouter's catalog lists 14 free models today (read 2026-11-13). The candidates:
  - `nvidia/nemotron-3.5-lightning:free`: reasoning optional. Earlier live checks on this key used it.
  - `google/gemma-4-26b-a4b-it:free`: 4B active parameters, reasoning optional.
  - `liquid/lfm-3-1.7b:free`: tiny, but its reasoning is mandatory, which costs latency for a label.
- **Another session is building `plans/workspaces-and-tools.md` in this checkout right now.** It
  edits `chat.rs`, `sessions.rs`, `db.rs` (its migration is 16), `http.rs` and `main.rs`. This
  plan touches the same files, so it starts once that work is committed, and takes the next
  migration number.

## Assumptions

- One summarizer for the daemon, not one per account. Only user messages are summarized, not
  replies.
- A message of at most 60 characters, once its whitespace is collapsed, is its own summary: no
  call is made for it. A chat whose first message is that short keeps its first-line title.
- The title is set once, from the very first user message. Editing that message later doesn't
  re-title the chat.
- Without the summarizer's provider key (no OpenRouter key), nothing changes: first words and
  first-line titles, as today.
- Models in order: Nemotron 3.5 Lightning, then Gemma 4 26B A4B when Nemotron is unavailable.
  `DIRECTOR_SUMMARY_MODEL` overrides the list (`provider:model`, comma-separated), or turns the
  summarizer off with `off`, like `DIRECTOR_MODEL` sets the default chat model.

## Open questions (my pick first)

1. **Where your text goes.** Free variants are usually served by providers that may log prompts
   or train on them. OpenRouter only routes to them if your account's privacy settings allow
   it. Check those settings; I haven't. This sends the text of every long user message there.
   *Pick:* OpenRouter free, as you asked, with `DIRECTOR_SUMMARY_MODEL=ollama:<model>` as the way to
   keep text on this machine. *Else:* a local Ollama model by default, with OpenRouter as the
   opt-in.
2. **Messages from before this ships.** *Pick:* summarize them too, newest first, and always
   after any new message. *Else:* only messages sent from now on.
3. **The free tier's daily limit.** OpenRouter caps free-model requests per day (the `/key`
   `limit`; reportedly 50 without $10 of purchased credit, 1000 with). Free chat sessions draw
   on the same cap. *Pick:* the summarizer pauses for the day once 10 or fewer requests are left.
   *Else:* no reserve.

## Options

- **A. A daemon worker that stores summaries (pick).** After a user message is stored, a
  background task summarizes it, one call at a time, and stores the result. The page reads the
  results. Every client sees them, they survive restarts, and each message costs one call.
- **B. Summarize on hover.** The page asks for a summary when the pointer reaches a line. Every
  hover can spend a free request and waits 1 to 3 s, and titles would still need the daemon.
- **C. No model: a heuristic** (first sentence, filler dropped). Free and private, but it makes
  weak titles. It is today's behavior, and stays the fallback.
- **D. The chat model writes its own title** inside the turn. That spends the session's model,
  possibly a paid one, and a title would depend on the turn finishing.

## Interfaces

Migration (17, or the next free number):

```sql
-- One row per user message the summarizer handled. `summary` is NULL while it has failed;
-- `attempts` and `error` say how often and why. Gone with its entry.
CREATE TABLE summaries (
    entry_id    INTEGER PRIMARY KEY REFERENCES chat_entries(id) ON DELETE CASCADE,
    summary     TEXT CHECK (summary IS NULL OR length(summary) BETWEEN 1 AND 60),
    model       TEXT NOT NULL,   -- `provider:model` of the last call made for it
    cost_nanos  INTEGER,         -- as Inference priced it; 0 for a free model, NULL if unknown
    attempts    INTEGER NOT NULL CHECK (attempts >= 1),
    error       TEXT,
    updated_at  TEXT NOT NULL
);
```

`crates/directord/src/summaries.rs`, new:

```rust
/// Labels long user messages and titles new chats with the first one's label: one model call at
/// a time, in the background, newest message first.
pub struct Summarizer { /* db, inference, models, wake */ }

/// What `Chat` holds to tell the summarizer a user message was stored.
#[derive(Clone)]
pub struct SummarizerHandle { wake: Arc<tokio::sync::Notify> }

impl Summarizer {
    /// Starts the worker; `None` models (`DIRECTOR_SUMMARY_MODEL=off`) starts nothing.
    pub fn spawn(db: Db, inference: Arc<Inference>, models: Vec<SummaryModel>) -> SummarizerHandle;
}
impl SummarizerHandle {
    pub fn wake(&self);
}

/// Whether `text` is too long to be its own label (over 60 characters, whitespace collapsed).
pub fn needs_summary(text: &str) -> bool;

/// A model's reply as a label: its first non-blank line, without wrapping quotes or a final
/// period, control characters removed, cut to 60 characters on a character boundary.
/// `None` when nothing is left.
fn label(reply: &str) -> Option<String>;
```

The worker's loop:

- **Next message.** The newest user entry that needs a summary and has none. Skip a failed
  entry until its retry time; give up on it after 3 failures.
- **The call.** A system prompt plus the message, cut to 4,000 characters. No tools, `effort: none`,
  100 output tokens, a 30 s limit.
- **Pacing.**
  - At least 3 s between calls (free models allow about 20 a minute).
  - `Unavailable` (429, 5xx, network) doesn't count as a failure. The worker waits 60 s,
    doubling up to an hour.
  - A model that doesn't exist or refuses passes the message to the next model.
  - The worker pauses for the day per question 3.
- **The prompt.** "You write labels for a chat app's sidebar. Reply with only a label of at most
  8 words saying what the user's message is about, in the message's language. No quotes, no
  final period."
- **The title.** When the entry is its session's first user message and the session's title is
  still `title_from(text)`, the title becomes the label. `updated_at` doesn't move.

HTTP, `GET /api/sessions/:id/summaries` (owner only, like the other session routes):

```rust
#[derive(Serialize, TS)]
pub struct Summaries {
    /// Finished labels, by user entry id. A message missing here shows its first words.
    pub summaries: HashMap<i64, String>,
}
```

Web:

- `RailMessage` gains `summary: string | null`; the preview and the line's label use it when
  it's there.
- `Conversation` reads `/summaries` when the chat opens and each time a turn ends.
- The chat's header and the sidebar already show `Session.title`. The header updates on the next
  poll, the sidebar on its next refresh.
- `Session.title`'s doc comment changes to say a summary replaces the first line.

No new dependency: `tokio::sync::Notify` and the existing `Inference`.

## Tests

In `summaries.rs`, against the fake endpoint the chat tests use:

- a long message is summarized once and comes back from `/summaries`; a short one is never sent;
- the first message's label becomes the title; a later message's doesn't; a first message of 60
  characters or fewer keeps the first-line title;
- `label`: quotes, final period, several lines, control characters, more than 60 characters
  (cut on a character boundary, emoji included), an empty reply;
- 429 counts no attempt and is retried; a 500-class model error counts one, and after 3 the
  message keeps its first words; an unknown model passes to the next one;
- no key, or `off`: no call, no row;
- a restart picks up messages still waiting; deleting a session deletes its summaries;
- the migration, like its neighbours in `db.rs`.

## End-to-end check

On a QA daemon with a copy of the database:

- A new chat whose first message is long gets a label as its title within seconds, in the header
  and then the sidebar.
- The rail previews labels for long messages and first words for short ones.
- Stopping the daemon mid-backlog and starting it again resumes the backlog.
- Without a key, nothing changes.

The live part uses your OpenRouter key, with made-up messages only. It spends about 10 free
requests and no money, and it needs your go when we get there.

## Steps (each leaves `pnpm check` green)

1. The migration, `needs_summary` and `label`, with their tests (nothing calls them yet).
2. The worker: the waiting-message query, the call, storing, pacing, retries. Spawned in
   `main.rs` and woken from `create` and `send`.
3. Titles from the first message's label.
4. `GET /api/sessions/:id/summaries`, plus regenerated bindings.
5. The rail shows labels.
6. The end-to-end check. The README's environment variables gain `DIRECTOR_SUMMARY_MODEL`.

## Risks, rollback and observable changes

- The text of long user messages leaves this machine for a free provider (question 1).
- Free daily requests are spent; the Usage page shows them (question 3).
- The migration makes the database unreadable to older builds, like every migration.
- A new chat's title changes a few seconds after it starts.
- Rollback: `DIRECTOR_SUMMARY_MODEL=off` stops all calls at once. Reverting the code leaves an
  unused table.

## Follow-ups (not in this change)

- Choosing the summarizer's model in Settings rather than an environment variable.
- Renaming a chat by hand (nothing does today); a renamed chat must never be re-titled.
- Summaries of replies (context compaction). The workspaces plan's sentinel, which summarizes
  denied commands, could share the worker's call path.
