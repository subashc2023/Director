# Phase A: the harness core

Status: **built 2026-11-14.** Approved the same day ("Approve the plan"). Deployed to TOWER's
7777 on 2026-11-15.

| Step | Commit |
|---|---|
| 1. Turn limits | 9393b47 |
| 2. Retries | 6f054ba |
| 3. Migration 24 | 2a560ab |
| 4. The frozen system prompt | 258b550 |
| 5. Instruction files and skills | c160bd6 (machine op), 40df100 |
| 6. Compaction | e5608b8, 101aa39 (calls table label), e6dc57c and 3a31ef0 (paid-check fixes) |
| 7. Steering | ddbce9c |
| 8. Visibility | cdf47b5 |

Changes from the plan, found while building:
- **Where a refresh goes.** A `system` or `context` entry is written right *after* the user
  message it comes with, as that message's child, not before it. Before it, an edit's versions
  would stop being siblings.
- **Delivery is unchanged.** The model still gets the change ahead of the message's text.
- **Branches.** A branch with no system entry (an edit of a first message, or an older session)
  gets its own with its next message.
- **No tool names in the base prompt.** The approved text named `edit_file` and `write_file`, but a
  chat may have no file tools, so the rule is worded without them.
- **Test fixtures.** The chat tests' transcript helper leaves out `system` and `context` entries;
  the context tests read the full transcript.
- **Separators.** The machine read skill folders with a mixed-separator path on Windows. That is
  fixed in 40df100.

**Paid check, 2026-11-14** (approved: "go ahead and run the paid check"). Each run was a tool
loop of five `read_file` calls, a manual compaction, a turn with a tool call, and a one-call
turn. The runs were Claude Haiku 5.5 at high effort (twice) and gpt-5.4-mini at medium. The
cost was $0.0752 in all ($0.0079 + $0.0099 + $0.0575), as estimated from OpenRouter's price list.
- No signature or reasoning errors, and no retry without thinking. After the cut, Claude's next
  call carried the thinking from the call before it, and OpenAI accepted the kept replies'
  encrypted reasoning items.
- Cache reads: every call after the first in a turn read the cache, and so did the first call of
  a turn without a compaction before it.
- **Two bugs found, fixed and checked again live:**
  - e6dc57c: after a manual compaction, the next message was reported as an interruption.
  - 3a31ef0: the summarizer took the 2,000-character cut of a tool result for what the agent
    saw. It wrote that the code words were never seen, and the agent disowned its own correct
    answer.
- **Found after the check:**
  - Earlier turns' Claude thinking was stripped, so a new turn's cache stopped at the previous
    turn's first tool call. Turn 3 re-wrote 8,829 tokens it could have read. Fixed in d125de3:
    thinking goes back in every turn since the last compaction, and the same turn then read
    12,601 of 12,937 tokens. A tools change still breaks the cache and the thinking; the plan
    for that is `plans/append-only-requests.md`.
  - Haiku 5.5 enforces its thinking-history check only on accounts created on or after
    2026-08-31, and on an older account a stale block passes silently. "No errors" therefore
    proves the between-turn case only by construction: thinking is replayed only within the
    turn after the cut, and that history only grows. A compaction in the middle of a turn
    (which needs a near-full window) was not reached.

Parent plan: `plans/v1-roadmap.md`. You approved its six picks on 2026-11-14 ("let's go ahead
and get started").

## Goal

Make the chat loop good enough to do ordinary coding work, as pi, Claude Code and Codex do:
- finish long tasks;
- keep going past the model's window without losing anything silently;
- know the repository's rules;
- accept direction while it works;
- survive transient provider errors;
- show exactly what it sends.

The foreman, managers and workers of phase D all run this same loop.

## What the code does today (checked 2026-11-14)

- **Turn limits.**
  - A turn stops after 10 model calls (`chat.rs:64`).
  - Tool calls past the 16th in one reply aren't run (`chat.rs:69`).
- **History.**
  - Each call sends at most 200,000 characters of history (`chat_store.rs:28`).
  - Older turns are dropped without telling anyone (`window_start`, `chat_store.rs:487`).
  - No model's context window is used anywhere. Anthropic's list (`max_input_tokens`) and
    OpenRouter's catalog (`context_length`) are read only for the model picker.
- **The system prompt.**
  - It is rebuilt for every call (`chat.rs:172`) from an intro, the tool list (repeating the
    tools array) and today's UTC date.
  - It names no folder or OS, and it describes a "chief of staff", not a coding agent.
- **Busy sessions.** A message sent while a turn runs gets 409 (`chat.rs:341`). The web client
  keeps the text in the box (`conversation.tsx:376`).
- **Errors.**
  - `chat_completions::complete` makes one attempt by design: "a retry could be billed twice,
    and the caller decides".
  - 408, 429, 5xx and in-stream errors all become `ChatError::Unavailable(String)`.
  - `Retry-After` is never read.
  - The turn writes "The model call failed: …" and ends (`chat.rs:1325`).
- **No visibility or export.** `/context` estimates sizes. There is no view of the request and no
  export.
- **Machines.** An older `director-machine` answers an op it can't read with
  `Refused("… update director-machine there")` at once (`director-machine/src/main.rs:446`). A
  new op therefore degrades cleanly on machines that haven't been updated.

## Decisions

### Where the system prompt and context live

**Pick: transcript entries.** Two new entry kinds, both visible in the transcript:

- **`system`:** the full system prompt from that point on. It holds:
  - a short base prompt;
  - the environment (computer, OS, folders, date);
  - the folders' `AGENTS.md` or `CLAUDE.md` files;
  - the list of skills.

  It is written before a session's first message, and again right after each compaction.
- **`context`:** what changed since then (a folder, the date, an instruction file, the skills).
  - It is written just before the user message that follows the change.
  - It is sent to the model inside that user message, ahead of the user's text, so nothing is
    rewritten and the cached prefix holds.

Each of these entries also stores the snapshot it describes (JSON, with a hash per instruction
file), which is how the next change is detected.

Why this design:
- **Append-only, so the prompt cache holds.** A change appends text instead of rewriting the
  prefix.
- **Visible.** The user sees exactly what the model was told, and when.
- **Same layout as pi.** Instructions sit in the system prompt, so compaction never summarizes
  them away; compaction writes a fresh `system` entry instead.

| Alternative | Why not |
|---|---|
| Freeze the prompt on the session row | A change would still need an appended entry, so this adds state without removing any. |
| Keep rebuilding the prompt per call (today) | It breaks the cache at midnight and on every folder change, and nobody can see what was sent. |

**When context is refreshed.**
- The snapshot is rebuilt only when a user message is stored (create, send, Run anyway), not
  before each model call. Rebuilding per call would mean a machine round trip per call.
- A folder changed mid-turn is still enforced by the folder fence. The model learns of it at the
  next message.
- If the folders can't be read (an offline or older machine), the previous instructions are kept
  and the problem shows on the entry. A failed read never counts as "instructions removed".

### The base prompt

This exact text is up for your approval:

```
You are the Director, an agent that works for the user on their computers. You act only through
your tools: you read, write and edit files and run shell commands in the folders this chat holds.

Rules:
- Look before you change: read the files involved and the code around a change.
- Change existing files with edit_file; use write_file for new files or full rewrites.
- Never say you did something unless a tool result in this conversation shows it. If a tool
  returns an error, say so.
- When a wrong guess would be costly or hard to undo, ask first; otherwise act.
- Keep replies short and plain, and show file paths in full.
```

It is followed by these blocks; any block that is empty is left out.

```
Environment:
- Computer: TOWER (windows)            | the Director's own server (linux)
- Folders: C:\dev\Director (shell commands start here), D:\notes
                                       | none: without a folder you can't work on files
- Tools: none in this chat; you can only talk      (only when no tool is offered)
- Date: 2026-11-14

Project instructions, from the chat's folders. Follow them:
<instructions path="C:\dev\Director\AGENTS.md">
…
</instructions>

Skills give instructions for one kind of task. When a task matches a skill's description, read
its file with read_file before you start.
<skill name="release" path="C:\dev\Director\.agents\skills\release\SKILL.md">How to cut a
release.</skill>
```

- The tool descriptions are no longer repeated: the tools array carries them.
- Toggling a toolset still changes the tools array; that change is the user's own doing.

### Instruction files and skills

- **Which instruction files are read.**
  - In each chat folder and each parent up to its shared root, the first of `AGENTS.md` or
    `CLAUDE.md` that exists.
  - They are ordered outermost first and de-duplicated by path, as pi does.
- **Size limits.**
  - Each file is capped at 32,000 characters, and all of them together at 64,000.
  - A cut is marked in the text the model sees.
- **Where skills are found.** Each chat folder's `.agents/skills/*/SKILL.md` and
  `.claude/skills/*/SKILL.md`.
- **How a skill is read.**
  - Only its frontmatter `name` and `description` are read. Block-scalar descriptions are
    supported.
  - A skill without both is skipped, and the skip is shown on the entry (not to the model).
  - The model reads the skill's file with `read_file` when it needs it.
- **No new dependency.** The frontmatter reader handles only those two keys.
- **Read in one round trip** by a new machine op, `Op::LoadContext { folders }`. It is served by
  `protocol::serve`, so this computer and every machine share one implementation.
- **Not read: global instruction files** (`~/.agents`, `~/.claude`). They often sit outside the
  shared roots. They can be added later as an account setting.

### Turn limits (step 1)

- 200 model calls and 2 hours per turn, with no spend cap under BYOK. These are the roadmap's
  defaults.
- The 2-hour limit is checked before each model call. Tool calls already have their own timeouts.
- Up to 64 tool calls are run per reply.
- **Change from the roadmap:** there is no per-chat setting to raise a limit. A turn that hits a
  limit says so and ends; sending a message starts a new turn with fresh limits, as a resumed
  turn already gets. Per-agent limits come with phase D's budgets, where the foreman sets them
  for its children. A per-chat setting now would be a second mechanism for the same thing.

### Retries (step 2)

- **What is retried:** `Unavailable` errors, meaning network failures, 408, 429, 5xx and errors
  the provider reports mid-stream (such as overloaded).
- **What isn't:** timeouts (the call already ran for up to its 30-minute limit), refusals, bad
  responses, missing keys and payment errors.
- **How:** up to 3 retries, 4 attempts in all.
  - The waits are 2 s, 4 s and 8 s, or the provider's `Retry-After` when it sends one, capped at
    60 s.
  - Each retry writes a notice. Notices are never sent to the model.
  - Stop cancels a wait at once.
- **Retry-After:** `error_for_status` gains a `retry_after` for 429 and 503, read from the
  response header. `ChatError::Unavailable` becomes
  `Unavailable { message, retry_after: Option<Duration> }`.
- **Billing:** a failure after tokens had streamed may have been billed, and its cost is unknown,
  as today. The retry notice says so whenever text had streamed.
- **Where:** the retry loop is in the turn (`drive_turn`), not in the wire modules. That keeps
  the wire modules' one-attempt rule and lets Stop and notices work.

### Compaction (step 6)

- **The window.** `Inference::context_window(team, provider, model)` returns:
  - OpenRouter: the catalog's `context_length`;
  - Anthropic: `max_input_tokens`, cached with the adaptive-thinking flag, which already reads
    that list;
  - OpenAI: the context length of the catalog entry it is priced as;
  - Ollama: unknown.

  An unknown window is taken as 128,000 tokens, and the context panel says it is assumed.
- **Known limit, Ollama:** Ollama cuts long prompts itself, silently, at its own `num_ctx`
  (often 4,096 to 8,192). Its OpenAI-compatible API can't change that per request. This stays
  documented until phase C runs local models on machines, where `/api/show` can be read.
- **When it runs.**
  - Before each model call, if the estimated context is more than the window minus the reserve.
    The reserve is the session's output limit, and at least 16,384 tokens.
  - The estimate is pi's: the newest call's `prompt_tokens + completion_tokens` (every provider
    counts cached tokens in `prompt_tokens`), plus characters ÷ 4 of each entry after it. With
    no call yet, it is characters ÷ 4 of everything.
  - Also, once per turn, when a call is refused for being too long (`Refused` 400 or 413 with
    "prompt is too long", "context_length_exceeded", "maximum context length" or "context
    window"). It compacts, then retries that call.
  - By hand: `POST /api/sessions/:id/compact`, from a Compact button in the context panel.
- **What is kept.** The most recent ~20,000 tokens of entries, cut at a user or assistant entry,
  never at a tool result, so a call and its result stay together. If the cut falls inside a turn,
  that turn's user message is also kept, word for word, ahead of the kept entries.
  - **Change from pi:** pi writes a separate "original request" summary for a split turn.
    Keeping the user's own words is exact and costs at most 20,000 characters (`MAX_USER_CHARS`).
- **What is summarized.** Everything since the previous compaction's cut, plus that compaction's
  summary.
  - It is serialized as text: `[User]`, `[Assistant]`, `[Tool call] name(args)`, and
    `[Tool result] name: …` (each result cut to 2,000 characters). Thinking is left out.
  - It is sent to the session's own model, with no tools and the session's thinking level and
    output limit.
  - The summary's headings are pi's: Goal, Constraints and preferences, Progress (Done, In
    progress, Blocked), Key decisions, Next steps, Critical context.
  - The files that read and write tool calls touched are appended as two lists, as pi does.
  - If the serialized text doesn't fit the model (after a switch to a smaller model), its oldest
    part is cut, and the summary entry says how much was left out.
- **What is stored.** A `compaction` entry holding:
  - the summary, `first_kept_id` and `tokens_before`;
  - the summary call's model, provider, team, cost and tokens. It counts in spend: the spend
    queries change from `kind = 'assistant'` to `kind IN ('assistant', 'compaction')`.

  A fresh `system` entry follows it, re-rendered from the newest snapshot without reading the
  disk. Every earlier entry stays in the transcript and on screen.
- **What the model sees afterwards:**
  1. the newest `system` entry;
  2. a user message reading "The conversation before this point was compacted into this summary:
     <summary>…</summary>";
  3. the kept user message, if any;
  4. the entries from `first_kept_id` on.

  `context` entries older than the newest `system` entry are left out, since it already holds
  them.
- **The silent cut goes.** `HISTORY_CHAR_BUDGET` and `window_start` are deleted. If compaction
  fails, the turn ends with a notice saying why. Nothing is dropped instead.

### Steering (step 7)

- **Pick: an in-memory queue, under the turn lock.** Enqueueing, draining and a turn's decision
  to end are each a single hold of that lock, so a queued message can never be stranded by a
  turn that is just ending.
- **Durability:** queued messages are lost if the daemon restarts. Phase B7 (durable turn state)
  moves them into rows.
- **Rejected: a table now.** A table needs a second synchronization point between the database
  and the in-memory turn map, which is the B7 work itself.
- **Delivery:**
  - At each step boundary (before each model call), every queued message is stored as a user
    entry, oldest first.
  - A turn that would end with a final answer instead delivers them and goes on, with fresh
    limits, since that is a new request.
  - A turn that ends otherwise (Stop, a limit, an error, an approval wait, or sentinel denials)
    leaves them queued. They are stored ahead of the user's next message, or at the first step
    after an approval.
- **Edits:** an edit (`version_of`) while a turn runs is still 409. A fork can't be queued.

### Visibility (step 8)

- **Change from the roadmap:** no request bodies are stored. The arithmetic: a 200-call turn at
  about 300 KB per request is 60 MB uncompressed, or roughly 6 to 10 MB compressed, per turn per
  user. That is the wrong cost for a host that must stay light.
- **What replaces them:**
  - Requests are append-only after step 4, and every input is now a stored entry (the system
    prompt included), so the transcript already is the record of what each call saw.
  - `GET /api/sessions/:id/request` returns the exact body the next call would send. It is
    built by the same function the turn uses, so it can't drift.
  - `GET /api/sessions/:id/export` returns JSONL: a header line, then every entry on every
    branch with its `parent_id`. Provider-native blobs (thinking signatures) are left out:
    they mean nothing elsewhere.

## Interfaces

```rust
// chat_store.rs: ChatEntry gains three kinds (tagged by `kind`, as now).
System { id: i64, text: String, snapshot: ContextSnapshot, created_at: String },
Context { id: i64, text: String, snapshot: ContextSnapshot, created_at: String },
Compaction {
    id: i64,
    summary: String,
    first_kept_id: i64,
    /// The estimate that triggered it.
    tokens_before: u32,
    model: String,
    cost: Option<UsdNanos>,
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
    created_at: String,
},

/// What a system or context entry describes. Stored as JSON on the entry; the API shows it
/// without file contents (the entry's text has them).
pub struct ContextSnapshot {
    pub computer: String,        // "TOWER" | "the Director's own server"
    pub os: String,
    pub folders: Vec<String>,
    pub tools: bool,             // false: no tool offered
    pub date: String,            // YYYY-MM-DD, UTC
    pub instructions: Vec<InstructionFile>, // { path, chars, sha256, cut: bool }
    pub skills: Vec<SkillRef>,   // { name, description, path }
    /// Why something couldn't be read; shown to the user, not the model.
    pub problems: Vec<String>,
}

// director-machine protocol.rs
Op::LoadContext { folders: Vec<String> }
Answer::Context(Result<LoadedContext, String>)
pub struct LoadedContext {
    pub instructions: Vec<LoadedFile>,
    pub skills: Vec<SkillRef>,
    pub skipped: Vec<String>,
}
pub struct LoadedFile { pub path: String, pub text: String, pub cut: bool }

// chat.rs
struct TurnLimits { model_calls: usize, time: Duration } // 200, 2 h
enum Start { Message, Approved(String), Compact(Option<String>) } // replaces `approved`
POST   /api/sessions/:id/messages  -> 202 SendReply
       // enum SendReply { Started { entry: ChatEntry }, Queued { message: QueuedMessage } }
POST   /api/sessions/:id/compact   { instructions?: string (≤ 2,000 chars) } -> 202 | 409
DELETE /api/sessions/:id/queue/:queued_id -> 204 | 404
GET    /api/sessions/:id/request   -> { provider, model, body } // the next call's exact body
GET    /api/sessions/:id/export    -> application/x-ndjson, attachment

// sessions.rs
SessionState { …, queued: Vec<QueuedMessage> }   // QueuedMessage { id: u64, text, queued_at }
SessionContext {
    …,
    window_tokens: u32,
    window_known: bool,
    compact_at_tokens: u32,
}
// message_budget_tokens goes; the web client reads the window from here, not the catalog.

// inference.rs
pub async fn context_window(&self, team: Team, provider: &ProviderDef, model: &str)
    -> Option<u32>;
pub async fn request_body(&self, team: Team, provider: &ProviderDef, call: &Call<'_>)
    -> Result<Value, ChatError>; // what `complete` sends, minus headers

// chat_completions.rs
ChatError::Unavailable { message: String, retry_after: Option<Duration> }
```

**Migration 24** rebuilds `chat_entries`, because SQLite can't alter a CHECK.

- It adds the kinds `system`, `context` and `compaction`, and the columns `context_json`,
  `first_kept_id` (referencing `chat_entries`) and `tokens_before`.
- The existing kinds keep their CHECK rules unchanged.
- Inside the migration's transaction, with foreign keys on, the order is:
  1. create the new table and copy every row;
  2. save each session's `head_id` to a temp table and set them to NULL;
  3. drop the old table and rename the new one;
  4. restore the heads;
  5. recreate the three indexes and the head trigger.
- Nothing else references `chat_entries`; I checked every migration.

## Steps

Each step leaves `pnpm check` green and is one commit. A structural change is never in the same
commit as a behavior change.

1. **Turn limits.** 200 calls, 2 h and 64 tool calls per reply, with notices that say how to go
   on. The constants become a `TurnLimits` field on `Chat` so tests can shorten them.
2. **Retries.** Add `Retry-After` and `Unavailable { message, retry_after }` to the wire errors,
   and put the retry loop with notices in `drive_turn`.
3. **Migration 24 (structural).** The rebuild above, and reading the new kinds into `ChatEntry`.
   Nothing writes them yet.
4. **The frozen system prompt.**
   - The base prompt and environment.
   - `system` and `context` entries, written by create, send and Run anyway.
   - History is built from them, with the date taken out of the per-call prompt.
   - `/context` reads the newest `system` entry.
   - The web client renders both kinds as collapsible rows and adds an exhaustive `never` check
     to `EntryView`.
5. **Instruction files and skills.** `Op::LoadContext` in `director-machine`, used by step 4's
   snapshot. The web row lists the files, the skills and any problems.
6. **Compaction.**
   - The window lookup, the estimate, the cut, the summary call and the `compaction` entry.
   - Automatic, manual and overflow-triggered compaction.
   - Spend queries include compaction calls.
   - `HISTORY_CHAR_BUDGET` is deleted.
   - The web client gets a compaction card with its summary, the window from `/context`, and the
     Compact button.
7. **Steering.** The queue, `SendReply`, `DELETE …/queue/:id`, and `SessionState.queued`. In the
   web client, Enter queues while a turn runs, queued messages show above the composer with a
   remove button, and Stop stays.
8. **Visibility.** `request_body` for each wire, `GET …/request`, and `GET …/export`. The context
   panel gets "View next request" and "Export".

## Tests

Rust tests, in the files' own test modules, sized like their neighbors:

| Step | Test |
|---|---|
| 1 | The 200th call is the last, with a notice (adjusts the 10-call tests, which is the agreed change). A shortened time limit ends the turn with its notice. The 65th tool call gets "not run". |
| 2 | A 429 with `Retry-After: 0`, then a reply: one notice, the reply stored, 2 requests seen. Four 503s: four failures and a final failure notice. Stop during the wait: "Stopped.", no further request. A 400: no retry. A mid-stream error is retried. |
| 3 | A version-23 database with every kind, branches, a head and a review migrates to 24 with identical rows, the heads restored, the trigger working and `PRAGMA foreign_key_check` empty. The new kinds accept their shape and refuse others. |
| 4 | The first message writes a `system` entry before it, and the request's system prompt is that text, identical across every call of the turn. No change means no `context` entry. A folder change writes one, which arrives inside the next user message. A new date writes one. An old session gets a `system` entry with its next message. |
| 5 | `serve` in `director-machine`: root and parent `AGENTS.md`, the `CLAUDE.md` fallback, de-duplication, the size-cap marker, skills with a block-scalar description, and a skill without a description skipped. In `chat`, a `Refused` load (an older machine) leaves a problem on the entry and the earlier instructions in place. |
| 6 | The cut never lands at a tool result, and the turn's user message is kept. History after compaction is what's listed above. Manual compaction through the API. Automatic compaction when the fake reports high usage. Overflow compacts and retries once; a second overflow ends with a notice. Spend includes the compaction call. An oversized input is cut, with the note. |
| 7 | A send while a turn runs comes back queued, then arrives after the tool results. A queued message at the turn's end starts the next round. Stop leaves the queue, and the next send stores it first. A removed message is never sent. An edit while running is 409. |
| 8 | The export parses and holds every branch. `GET …/request` equals the body the fake receives on the next call. |

**End to end, free.** A QA daemon on 7787 with scripted Ollama stand-ins, checked in the browser
with screenshots:
- a 30-call tool loop finishes;
- a 429 then a reply shows one notice;
- a folder with an `AGENTS.md` shows it in the `system` row and in the logged request;
- high usage reported by the stand-in triggers a compaction card;
- a message queued mid-turn is delivered;
- the export downloads.

**Paid, with your approval at the time (estimated under $0.10).** Claude Haiku 5.5 with thinking,
and an OpenAI mini model, each through a tool loop, a manual compaction, and two more calls.
Checks:
- no thinking-signature or reasoning errors after the cut;
- cache reads on the calls after the prompt froze.

## Risks

- **Migration 24 rebuilds your largest table** when 7777 next starts on a new build.
  - It runs in one transaction, so a failure leaves version 23 intact.
  - I'll run it first on a copy of your database and compare row counts.
  - Copy `director.db` first. Upgrading 7777 is your call.
- **Instruction files are prompt-injection surface,** as in every harness that reads them. The
  sentinel and tool policies still apply to what the model does with them.
- **Compaction loses detail by nature.** It is visible and explicit, the entries stay readable,
  and the user's current request is kept word for word.
- **Retries can double-bill** a call that failed mid-stream. The notice says so. A failure before
  any token arrives isn't billed by any of the four providers.
- **Queued messages die with the daemon** until phase B7.
- **Ollama still cuts silently** at its own `num_ctx`, outside our control until phase C.

## Rollback

- Each step is a separate commit.
- Steps 1, 2, 4 to 8: `git revert`.
- Step 3's migration is forward-only, like every migration here. To go back past it, restore the
  database copy.

## Observable changes

- Turns run much longer (200 calls and 2 hours instead of 10 calls), so they can cost more per
  turn. That is the roadmap's approved trade.
- The prompt the model sees changes on every chat (step 4).
- New entries in the transcript: system, context, compaction, and retry notices.
- `POST …/messages` returns `SendReply` instead of a bare entry.
- `/context` drops `message_budget_tokens` and adds the window fields.
- Schema 23 → 24.
- `director-machine` should be updated on each machine for instruction files. Older ones keep
  working without them.
