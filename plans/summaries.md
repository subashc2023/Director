# Short summaries: chat titles and the rail's previews

Status: approved 2026-11-28 with every pick as written: on for every team with an OpenRouter key,
old messages summarized too, and a reserve of 10 free requests a day. Done 2026-11-28: merged in
pull request #29 as `b5c3361` and deployed as director-0.1.0-b5c3361db4; the live run's fix to the
prompt and the cut follows in its own pull request. Proposed 2026-11-13 and
refreshed 2026-11-28 against today's code (after the chat split, per-team keys, renaming and the
collapsed migrations). The rail (`apps/web/app/message-rail.tsx`) previews each user message's
first 120 characters. This plan makes the preview, and new chats' titles, a summary where the
message is long.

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

- **Titles.** A chat's title is set once, when `Chat::create_as` (`chat/api/settings.rs:282`)
  creates it:
  - `sessions::title_from` (`sessions.rs:763`), the first non-blank line cut to 80 characters;
  - the first file's name when the message is files alone;
  - a schedule's run gets its schedule's title (`schedules.rs:361`);
  - a hire is titled by its brief (`chat/calls/hiring.rs:125`).
- **Renaming exists now.** `SessionUpdate::title` (`sessions.rs:410`), checked by `check_title`,
  renames a chat nobody hired. `sessions::rename` leaves `updated_at`, so the chat keeps its place
  in the list.
- **Storing messages.** User messages are stored by `chat_store::insert_first` (a new chat,
  `chat_store.rs:442`), `begin_message_turn` (a message or an edit's new version, `:1168`) and
  `deliver_queued` (messages sent during a turn, `:1265`). A brief or report from another agent is
  a user entry too, with `from_session_id` set.
- **One model call.** `Inference::complete` (`inference.rs:303`) makes one call on a `Route` (team,
  provider, machine), finds that team's key, and prices the reply. Without the key it is
  `NotConfigured` and nothing is sent. Keys belong to teams now, so there is no daemon-wide
  OpenRouter key. The sentinel's reviewer also calls OpenRouter with the chat team's key, but
  through `chat_completions::structured`. That only routes to providers that take
  `response_format`, and Nemotron 3.5 Lightning doesn't, so the summarizer uses `complete`.
- **Free requests.** OpenRouter's `/key` reports `free_model_daily_requests` (`FreeModelRequests`,
  `openrouter.rs:98`). The OpenRouter panel in Settings → Providers shows it
  (`openrouter-panel.tsx:89`).
- **How the page hears about changes.** No new route or page polling is needed:
  - A chat's events stream reads the session every second (`EVENTS_CHECK`). It sends a `state`
    event whenever anything besides new entries changed (`chat/api/streams.rs:207`).
  - The sessions stream sends the list again on `Chat::list_changed`, and every 5 s.
- **Background tasks.** `Chat::run_timers` (`chat/engine/wake.rs:114`), `run_schedules` and
  `run_woken` are spawned in `main.rs:367`. The summarizer is one more task of that shape.
- **Migrations** were collapsed into a baseline at 67. `MIGRATIONS` in `db.rs` is empty, so this
  plan's migration is the first one after the baseline: 68. Tables are `STRICT`.
- **The free models.** OpenRouter's catalog lists 10 free models today (read 2026-11-28; 14 on
  2026-11-13). The candidates:
  - `nvidia/nemotron-3.5-lightning:free`: a 1M context, with reasoning optional;
  - `google/gemma-4-26b-a4b-it:free`: 4B active parameters, with reasoning optional;
  - `liquid/lfm-3-1.7b:free`: tiny.
- **The server's data** (read-only, 2026-11-28). There are 34 messages the user typed, across 13
  chats. 14 of them are over 60 characters, and none of those came in the last 7 days. Agents'
  briefs and reports add 42 more over 60 characters.

## Assumptions

- **One worker for the daemon.** Each call goes out on the chat's team's OpenRouter key, the way
  the sentinel's calls do. A team without an OpenRouter key gets no calls, and its chats work as
  they do today.
- **What gets summarized.** Only messages the user typed: user entries with no `from_session_id`.
  Agents' briefs and reports are left out, and so are replies. That leaves out a hire's chat
  entirely, since its messages come from other agents.
- **Short messages.** A message of at most 60 characters, once its whitespace is collapsed, is
  its own summary. No call is made for it. A chat whose first message is that short keeps its
  first-line title.
- **When a title changes.** It changes only while it is still exactly what `title_from` made of
  the first message. That leaves alone a chat the user renamed, a schedule's run, a chat started
  with files alone and a hire. The title is set once: editing the first message later doesn't
  re-title the chat.
- **Models.** Nemotron 3.5 Lightning first, then Gemma 4 26B A4B when Nemotron is unavailable.
  - `DIRECTOR_SUMMARY_MODEL` overrides the list. It takes comma-separated OpenRouter `:free` ids
    or `ollama:<model>`, or turns the summarizer off with `off`, the way `DIRECTOR_MODEL` sets the
    default chat model.
  - A paid model is refused when the daemon starts. So the summarizer never spends money, and it
    needs no budget, allowance or ledger entry.

## Open questions (my pick first; each answered 2026-11-28 with the pick)

1. **Where your text goes.** Free models are usually served by providers that may log prompts or
   train on them. OpenRouter routes to them only if the key's account allows it in its privacy
   settings; I haven't checked yours. Once you invite people, their long messages go out on
   their team's key too.
   - *Pick:* on for every team with an OpenRouter key, as you asked.
     `DIRECTOR_SUMMARY_MODEL=ollama:<model>` keeps text on the server, and `off` stops it.
   - *Else:* an opt-in switch per account in Settings: one more setting, column and screen.
2. **Messages from before this ships** (14 on the server, so 14 calls).
   - *Pick:* summarize them too, newest first, and always after any new message. Old chats whose
     first message is long are re-titled by the same rule as new ones. That's at most 13 titles,
     and only those still on their first line.
   - *Else:* only messages sent from now on, and old chats keep their titles.
3. **The free tier's daily limit.** OpenRouter caps free-model requests per day, per key. The
   cap is reportedly 50 a day without $10 of purchased credit and 1000 with it, and it's the
   `/key` `limit`. Free chat sessions on that key draw on the same cap.
   - *Pick:* the summarizer stops using a key for the day once 10 or fewer requests are left.
   - *Else:* no reserve.

## Options

- **A. A daemon worker that stores summaries (pick).** After a user message is stored, a
  background task summarizes it, one call at a time, and stores the result. The session's
  `state` carries the results, so every client sees them through the stream it already has. They
  survive restarts, and each message costs one call.
- **B. Summarize on hover.** The page asks for a summary when the pointer reaches a line. Every
  hover can spend a free request and wait 1 to 3 s, and titles would still need the daemon.
- **C. No model: a heuristic** (first sentence, filler dropped). Free and private, but it makes
  weak titles. It's today's behavior, and stays the fallback.
- **D. The chat model writes its own title** inside the turn. That spends the session's model,
  possibly a paid one, and the title would depend on the turn finishing.

## Interfaces

Migration 68, the first after the baseline:

```sql
-- One row per user message the summarizer handled. `summary` is NULL while it has failed;
-- `attempts`, `error` and `retry_at` say how often, why and when to try again. Gone with its
-- entry.
CREATE TABLE summaries (
    entry_id    INTEGER PRIMARY KEY REFERENCES chat_entries(id) ON DELETE CASCADE,
    summary     TEXT CHECK (summary IS NULL OR length(summary) BETWEEN 1 AND 60),
    model       TEXT NOT NULL,   -- `provider:model` of the last call made for it
    attempts    INTEGER NOT NULL CHECK (attempts >= 1),
    error       TEXT,
    retry_at    TEXT,            -- NULL once it has a summary or has been given up on
    updated_at  TEXT NOT NULL
) STRICT;
```

`crates/directord/src/summaries.rs`, new. It holds the parts with no `Chat` in them:

```rust
/// A model the summarizer may call, from `DIRECTOR_SUMMARY_MODEL` or the default list.
pub struct SummaryModel { pub provider: &'static ProviderDef, pub model: String }

/// `DIRECTOR_SUMMARY_MODEL`: `None` for `off`; an error for a paid OpenRouter model or an
/// unknown provider. Empty: the default list.
pub fn parse_models(raw: &str) -> Result<Option<Vec<SummaryModel>>, String>;

/// Whether `text` is too long to be its own label (over 60 characters, whitespace collapsed).
pub fn needs_summary(text: &str) -> bool;

/// A model's reply as a label: its first non-blank line, without wrapping quotes or a final
/// period, control characters removed, cut to 60 characters on a character boundary.
/// `None` when nothing is left.
fn label(reply: &str) -> Option<String>;

/// The newest message the user typed that needs a summary and is due: never tried, or failed
/// fewer than 3 times and past its `retry_at`. With its session's team and whether it is the
/// session's first user message.
pub fn next_waiting(conn: &Connection, now: &str) -> rusqlite::Result<Option<Waiting>>;

/// Stores a label, or a failure with its retry time. With a label, it also sets the session's
/// title in the same transaction when `retitle` (the entry is the first, and the title is
/// still `title_from` of its text), and leaves `updated_at` as `sessions::rename` does.
pub fn store(conn: &Connection, entry: i64, outcome: &Outcome) -> rusqlite::Result<Retitled>;

/// A session's labels, by entry id.
pub fn of_session(conn: &Connection, session: i64) -> rusqlite::Result<BTreeMap<i64, String>>;
```

The worker is `Chat::run_summaries` (`chat/engine/summaries.rs`, new), spawned in `main.rs` next
to `run_timers`. When `DIRECTOR_SUMMARY_MODEL=off`, it isn't spawned. `Chat` gets a
`summaries_wake: Notify`, poked after `insert_first`, `begin_message_turn` and `deliver_queued`
store a message the user typed.

The worker's loop:

- **The next message.** `next_waiting`; with nothing due, it sleeps until poked or the earliest
  `retry_at`.
- **The call.** `Inference::complete` on the session's team with the first model, sending a
  system prompt plus the message cut to 4,000 characters. No tools, `effort: none`, 100 output
  tokens and a 30 s limit.
- **Pacing.**
  - At least 3 s between calls (free models allow about 20 a minute).
  - `Unavailable` (a 429, a 5xx or the network) doesn't count as a failure. The worker waits
    60 s, doubling up to an hour.
  - A model that doesn't exist or refuses passes the message to the next model. After the last
    model, it counts one failure and retries in 10 minutes. After 3 failures it gives up, and
    the message keeps its first words.
  - `NotConfigured` (the team has no OpenRouter key) stores nothing. The worker skips that team's
    messages until it's poked again or an hour has passed.
  - The daily reserve per question 3, read from the key's `/key` at most once every 10 minutes.
- **The prompt.** "You write labels for a chat app's sidebar. Reply with only a label of at most
  8 words saying what the user's message is about, in the message's language. No quotes, no
  final period."
- **After a title changes,** `list_changed()` runs, so the sidebar updates at once and not on the
  next 5-second check.

`SessionState` (`sessions.rs:247`) gains:

```rust
/// Labels of the session's long user messages, by entry id (`plans/summaries.md`). A message
/// missing here shows its first words.
pub summaries: BTreeMap<i64, String>,
```

It's a `BTreeMap`, not a `HashMap`. The events stream compares each read's JSON with the last one
it sent, and a `HashMap`'s order would make it send `state` every second. When a label lands, the
next read differs, so the open page gets it within a second. The header's title comes in the same
`state`.

Web:

- `RailMessage` gains `summary: string | null`. The preview uses it when it's there.
- `conversation.tsx` keeps the latest `summaries` from each `state`.
- `Session.title`'s doc comment changes to say a summary replaces the first line.

No new dependency.

## Tests

In `summaries.rs` and `chat/engine/summaries.rs`, against the chat tests' scripted endpoint
(`chat/test_support.rs`):

- a long message is summarized once and comes back in the session's state; a short one is never
  sent; a brief from another agent is never sent;
- the first message's label becomes the title, and `updated_at` doesn't move. These keep their
  titles:
  - a later message's label;
  - a first message of 60 characters or fewer;
  - a chat renamed before the label lands;
  - a schedule's run;
- `label`: quotes, a final period, several lines, control characters, more than 60 characters
  (cut on a character boundary, emoji included), an empty reply;
- a 429 counts no attempt and is retried. A model error counts one, and after 3 the message
  keeps its first words. An unknown model passes to the next one;
- no key, or `off`: no call and no row. `parse_models` refuses a paid model;
- a restart picks up messages still waiting, and deleting a chat deletes its summaries;
- the events stream sends a new `state` when a label lands and none while nothing changes;
- the migration, like the baseline's tests in `db.rs`;
- web (`apps/web/test`): the rail's preview shows a label when there is one and first words
  otherwise.

## End-to-end check

On a QA daemon with a copy of the database:

- A new chat whose first message is long gets a label as its title within seconds, in the header
  and then the sidebar.
- The rail previews labels for long messages and first words for short ones.
- Stopping the daemon mid-backlog and starting it again resumes the backlog.
- Without a key, or with `off`, nothing changes.

The live part uses your OpenRouter key with made-up messages only. It spends about 10 free
requests and no money, and it needs your go when we get there.

## Steps (each leaves `pnpm check` green)

1. The migration, `parse_models`, `needs_summary` and `label`, with their tests. Nothing calls
   them yet.
2. The worker:
   - `next_waiting`, the call, `store`, the pacing and the retries;
   - spawned in `main.rs` and poked from the three places that store messages.
3. Titles from the first message's label, and `list_changed`.
4. `SessionState::summaries`, with regenerated bindings and the stream test.
5. The rail shows labels.
6. The end-to-end check. The README's environment variables gain `DIRECTOR_SUMMARY_MODEL`, and
   ARCHITECTURE's The chat says how titles and labels are made.

## Risks, rollback and observable changes

- The text of long user messages leaves the server for a free provider (question 1).
- Free daily requests are spent; the OpenRouter panel shows them (question 3).
- Migration 68 makes the database unreadable to older builds, like every migration. A rollback
  past it needs the pre-upgrade snapshot `upgrade.sh` takes (`/var/backups/director`).
- A new chat's title changes a few seconds after it starts.
- Rollback: `DIRECTOR_SUMMARY_MODEL=off` stops all calls once the daemon restarts. Reverting the
  code leaves an unused table.

## Follow-ups (not in this change)

- An open chat could read its labels again when one lands after its turn has ended.
- Choosing the summarizer's model in Settings rather than an environment variable.
- Summaries of replies, and of agents' briefs and reports for the team view.
- The sentinel could share the worker's pacing for its own calls to free models.

## Progress

- 2026-11-28: approved with every pick (`1f051d6`). Built on the branch `summaries`, one commit
  per step, each with `pnpm check` green.
- Step 1 (`a26c9e8`): migration 68 as written. `parse_models` also refuses an id that isn't
  valid, and `label` drops a markdown heading's `#`s and emphasis besides quotes.
- Step 2 (`59fdfbf`): as planned, with these choices, some made after the review below:
  - Every failure passes to the next model. Only when no model gave a label does the worker wait
    (one was limited or out) or count a failure (a refusal, an unusable reply, the 30 s limit, a
    reply with no label).
  - A key refused (401, 403, 402) passes its team over, as a missing one does, rather than
    giving up on each message.
  - The worker is poked wherever a message is stored: a new chat, a message, the queue
    delivered during a turn or a Claude Code or Codex turn, and a wake.
  - On `ollama:<model>`, the call goes out as the server owner's team would make it, so every
    team's messages are labeled on the owner's model server.
- Step 3 (`a42c2a2`): as planned. Breaking the title rule fails its test.
- Step 4 (`24dbf77`): as planned. The stream test waits a check and a half to see nothing sent,
  then sees the label within three checks.
- Step 5 (`577c651`): as planned. The chat keeps the same labels object while they don't change,
  so the rail doesn't measure again for nothing. Breaking the rail's use of labels fails its test.
- Step 6: the README's variable table and ARCHITECTURE's The chat (Titles and labels).
- A review of the branch found one bug, now fixed with a test: a failed message of a team passed
  over came due and woke the worker again and again until the team's skip ended. And three
  changes besides those in step 2: a message whose account has left its team fails alone instead
  of passing the whole team over; the free requests left are counted by key, since the owner's
  teams share the server's; a wait a provider asks for is capped at an hour.
- The end-to-end check, on a local daemon with a fresh database and the Ollama path pointed at a
  stand-in model, so nothing left this Mac and no key was used:
  - A new chat whose long first message took 4 s to answer had the label as its title within a
    second, in the header and the sidebar, while its turn ran.
  - The real page's rail named the two long messages by their labels and the short one by its
    words.
  - Four long messages stored while the daemon was down were labeled at its start, newest first,
    3 s apart.
  - With `off`, and with the default models and no OpenRouter key, nothing was stored or sent.
  - Not shown on an open page: a label that lands after its chat's turn has ended reaches the
    rail at the next load (the events stream closes with the turn). Titles don't wait: the
    header and the sidebar read the session list.
- 2026-11-28: merged in pull request #29 (`b5c3361`) once its CI passed, and deployed as
  director-0.1.0-b5c3361db4 (schema 68).
- The live run, on the server with the owner's OpenRouter key: the browser pane wasn't signed in,
  so no made-up chat; the backlog was the run. Within 40 s of the start, all 14 long messages the
  owner had typed were labeled, newest first, 3 s apart, by Nemotron on the first try, with no
  error and no limit reached. Five chats whose titles were still their first line took their
  label. What it showed:
  - Most labels fit ("Software test feedback", "Fix papercut TOWER", "Reviewing change
    request"), some flatly ("update progress", "deployed pull request").
  - Sent bare, the model did what a message asked: "now do 3 parallel tool calls 3 times…" came
    back as "Starting first tool call...", and 3,600 characters of steps for updating a machine
    as its third ("Start the swap process").
    A row of "a"s came back as "gibberish (this is the label)".
  - A reply that echoed the message's first sentence was cut mid-word ("…to the serv").
  - The fix (`56491c5`): the message goes between `<message>` tags and the prompt says it's only
    text to label; a label over 60 characters is cut before the word the limit falls in. Labels
    already stored stay as they are, and so do the titles they gave.
- 2026-11-29: the fix merged in pull request #30 (`3d66aee`) and deployed as
  director-0.1.0-3d66aee735. To try it on the same messages, the 14 stored labels were deleted on
  the server (the upgrade's snapshot kept them); a message sent later woke the worker, and
  Nemotron labeled all 14 again within 40 s, with no error. Titles stayed, as expected.
  - Fixed: none did what its message asked ("parallel tool calls repeated thrice",
    "director-machine update"), none echoed or was cut mid-word, and the row of "a"s became
    "filler text placeholder".
  - Worse: many read as lists of keywords ("deploy merge papercut budget", "install papercut fixer
    director self-fix tower dev director"), and an English message was labeled in Portuguese
    ("diretor atualizando máquina fedora").
  - The second fix: the prompt asks for a title a person would give, in sentence case and not a
    list of keywords, in the language the message is written in, and three example messages with
    their titles go before the message as earlier turns: a request not to follow, a log, and one
    in Spanish.
- 2026-11-29: the second fix merged in pull request #31 (`584bee6`) and deployed as
  director-0.1.0-584bee66ed. This time the labels were deleted in the same command as the upgrade,
  so the new daemon labeled all 14 at its start, by Nemotron on the first try.
  - Fixed: titles read as a person's ("Test the Director harness with subagents", "Fix papercut
    and open a draft PR"), with no lists of keywords, and the English message was titled in
    English. 7 of the 14 were good and 4 usable.
  - Still wrong: "now do 3 parallel tool calls 3 times…" was done again ("Running analysis pass
    one... Running analysis pass two..."), and the two long lists of steps for updating a machine
    were titled by a step ("1. Run step 1 now", "Run: export XDG_RUNTIME_DIR=…").
  - Each prompt so far fixed some labels and broke others on the same model, so the owner chose to
    try the bigger model: Gemma 4 26B A4B goes first and Nemotron is the fallback, and the model is
    sent the message's first 1,500 characters instead of 4,000, since a long message says what
    it's about at its start.
- 2026-11-29: that change merged in pull request #32 (`212a78c`) and deployed as
  director-0.1.0-212a78c486, with the labels deleted in the same command as the upgrade. Gemma
  labeled all 14 on the first try.
  - Fixed: the request to make tool calls was titled, not done ("Execute parallel tool calls three
    times"), and the two long lists of steps were titled by what they're for ("Update
    director-machine on Fedora"). 11 of the 14 were good.
  - Worse: three short English messages were titled in Spanish ("Texto sin sentido o ruido" for the
    row of "a"s), the language of the example sent just before the message.
  - The fix: the Spanish example is gone. The prompt still asks for the message's own language;
    the example was only there for Nemotron's one Portuguese title, and Nemotron is now the
    fallback.
