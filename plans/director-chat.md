# Slice: Director chat (agent loop, tool calling, chat page)

Status: **built and merged** (97a925e, 2026-11-12, with `plans/openrouter-supply.md`). The user asked on 2026-11-12 to build this in parallel with
`plans/openrouter-supply.md`, so it was started without a separate approval round.
Branch: `director-chat`, off `f692570`, merged with `openrouter-supply` at the end.

## Goal

You talk to the Director in the web UI and the desktop app. The Director is an LLM agent with
tools. It answers, lists and creates projects, and (once the supply slice is merged) checks
OpenRouter balance and spend. Every model call's cost is recorded and shown. The transcript
survives restarts.

"Basic stuff" in this slice means:

- one persistent Director conversation;
- a tool-calling loop with hard limits;
- a Stop button;
- per-call cost and tokens;
- the model set by an environment variable.

Managers, workers, tickets and the broker come later.

## Assumptions

- **Inference goes through OpenRouter.** It uses `OPENROUTER_API_KEY` and OpenAI-compatible
  `POST /chat/completions`, non-streaming.
- **The model comes from `DIRECTOR_MODEL`**, default `anthropic/claude-haiku-5.5`, which costs
  $0.10/M input and $0.50/M output and supports tools.
  - Development and end-to-end runs use `nvidia/nemotron-3.5-lightning:free`, which costs $0.
  - A paid model is never called during development without the user's approval.
- **One conversation.** There's no `agent_id` yet. When managers get their own transcripts,
  a migration adds that column, defaulting to the Director.
- **The permission model is unchanged:** whoever can reach the loopback socket.
  - POST routes take JSON through axum's `Json` extractor. That is what rejects cross-site form
    posts, with 415, and it's the same defense `POST /api/projects` relies on.

## Decisions

**1. How a turn runs.**

- **A. A background task owned by a `Chat` service.** `POST /api/chat` stores the user's message,
  starts the turn and answers 202 at once. The task appends each step to SQLite as it happens.
  The UI polls for new entries every second while a turn is running.
- **B. A blocking POST that returns when the turn ends.** A turn can take minutes, longer than the
  UI's 10 s timeout. A closed tab would also drop the handler future and cancel the turn
  mid-step.
- **C. Server-sent events with token streaming.** This needs streamed completions and piecing
  tool calls together from deltas. It's a follow-up once the loop is proven.

*Pick A.* All state is in the database, so a reload or a second client sees the same
transcript.

**2. Storage.** Migration 2 adds `chat_entries`, one row per transcript entry:

- columns for what gets queried or summed: kind, cost, tokens, model;
- JSON text only for an assistant message's tool calls.

Kinds:

- `user`;
- `assistant`: text and/or tool calls, plus model, cost and tokens;
- `tool_result`: the output of one tool call;
- `notice`: written by the daemon, never sent to the model. Errors, stops, limits and
  interruptions go here.

CHECK constraints tie each kind to its columns, e.g. a `tool_call_id` exactly when
`kind = 'tool_result'`. *Rejected:* one JSON blob per row, because spend couldn't be summed in SQL.

**3. Crash safety and exactly-once tools.**

- **A tool's effects and its `tool_result` row commit in one SQLite transaction.** So after a
  crash, a tool call either has its result or never ran.
- **Repair before a turn starts.** Any assistant tool call still missing a result gets one saying
  "not run: …", with `is_error`. A `notice` says the earlier turn was interrupted. That keeps the
  transcript valid for the API, which requires a result for every tool call.
- **Turns are never resumed automatically.** That would spend money with nobody watching. To go
  on, you send another message.
- **A model call cut off mid-flight has an unknown outcome.** It may have been billed, but there
  is no row for it. That's stated, not hidden.

**4. Limits. Every one is a constant, and hitting one writes a `notice`.**

| Limit                          | Value                                    |
| ------------------------------ | ---------------------------------------- |
| Model calls per turn           | 10                                       |
| `max_tokens` per call          | 8,192                                    |
| Model call timeout             | 120 s, including reading the body        |
| Model response body            | 4 MiB                                    |
| User message                   | 20,000 characters                        |
| Tool output                    | 20,000 characters, truncated with a note |
| History sent to the model      | newest-first up to 200,000 characters    |

- **History rules.** The window starts at a `user` entry, never separates an assistant tool-call
  message from its results, and always includes the current turn.
- **Choosing the window is a pure function with tests.**

**5. One turn at a time.**

- `Chat` holds the running turn's `JoinHandle` and a stop flag behind one `std::sync::Mutex`.
- Starting a turn checks and spawns while holding that lock, so two POSTs can't both start one.
  The second gets 409.
- The lock is never held across an `.await`.
- **Stopping.** The stop flag is checked before each model call and each tool call. So stopping
  never abandons a model response we've already paid for, and unrun tool calls get "not run:
  stopped" results.
- **Shutdown.** It sets the flag, waits up to 5 s, then aborts.
- **Panics.** A panic in the turn task is a bug. Tokio's panic hook prints it, and the next turn's
  repair fixes the transcript.

**6. Where model calls live.**

- `chat_completions.rs` is a client for any OpenAI-compatible chat-completions endpoint. Its
  first use is OpenRouter's, at `https://openrouter.ai/api/v1/chat/completions`.
  - It parses OpenRouter's extras when present: `usage.cost` and the model that actually
    answered.
  - The same client can later point at Ollama or a direct provider.
- `openrouter.rs`, from the supply slice, stays the client for OpenRouter's account and catalog
  API.
- *Rejected:* putting inference in `openrouter.rs`. That would tie the generic adapter, which
  `docs/ARCHITECTURE.md` plans for, to one vendor's account API.

**7. Tools in this slice.**

| Tool             | Arguments          | Effect                                                                        |
| ---------------- | ------------------ | ----------------------------------------------------------------------------- |
| `list_projects`  | none               | Returns the projects as JSON.                                                 |
| `create_project` | `{ name: string }` | Validates the name with the same rules as `POST /api/projects`. Inserts the project in the same transaction as its result. |

Arguments come from the model, so they're untrusted:

- They're parsed with serde into typed structs that use `deny_unknown_fields`.
- A parse error, an unknown tool or a validation failure comes back to the model as an
  `is_error` result, so it can correct itself. None of them is a turn failure.

After the merge, `get_budget` is added: the balance, this key's spend and limits, read through
the supply slice's `OpenRouter` client.

**8. System prompt.** A constant. It says:

- who the Director is;
- what each tool does;
- never to claim an action without a tool result;
- to keep replies short;
- today's UTC date, filled in at the start of each turn.

## Interfaces

### Routes

| Route                   | Body         | Answers                                                                                                                                                         |
| ----------------------- | ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /api/chat?after=N` | none         | `ChatState`. Entries with `id > N`, oldest first, at most 500. Without `after`, the newest 500, oldest first.                                                   |
| `POST /api/chat`        | `NewChatMessage { text }` | 202 with the stored user `ChatEntry`. 400 if the text is blank or over the limit. 409 if a turn is running. 503 if `OPENROUTER_API_KEY` is unset, checked before anything is stored. |
| `POST /api/chat/stop`   | `{}`         | 204. Does nothing when no turn is running.                                                                                                                      |

### API types (ts-rs)

```rust
pub struct ChatState { pub entries: Vec<ChatEntry>, pub running: bool, pub model: String }
pub struct NewChatMessage { pub text: String }
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatEntry {
    User { id: i64, text: String, created_at: String },
    Assistant { id: i64, text: Option<String>, tool_calls: Vec<ToolCall>, model: String,
                cost: Option<UsdNanos>, prompt_tokens: Option<u32>, completion_tokens: Option<u32>,
                created_at: String },
    ToolResult { id: i64, tool_call_id: String, tool_name: String, output: String,
                 is_error: bool, created_at: String },
    Notice { id: i64, text: String, created_at: String },
}
pub struct ToolCall { pub id: String, pub name: String, pub arguments: String } // raw JSON text from the model
```

### Daemon

- **`chat_completions.rs`.**
  - `ChatCompletions::new(base: Url, key: Option<Secret>, model: String)`.
  - `async fn complete(&self, messages, tools) -> Result<Completion, ChatError>`.
  - `ChatError` separates these cases: not configured; rejected key (401/403); out of credits
    or over a limit (402); unavailable (network, 429, 5xx); timeout; bad response.
  - OpenRouter's error message is passed through, truncated to 300 characters.
- **`chat.rs`.** The `Chat` service:
  - `start_turn`, `stop`, `state` and `shutdown`;
  - the turn task, the repair step and the routes.
- **Tools.** The Director's tools, behind one dispatch function. A new tool is one enum variant
  plus its handler.
- **`projects.rs`.** It exposes `parse_name` and an `insert(conn, name)` that runs inside a
  caller's transaction. The route and the tool share both.
- **`AppState`.** It gains `chat: Arc<Chat>`. `main` reads `OPENROUTER_API_KEY` and
  `DIRECTOR_MODEL`, logs the model and whether the key is set, and calls `chat.shutdown()` after
  the server stops.

### UI

- **`/chat`** is the first nav item.
- **Transcript.**
  - User messages.
  - Assistant text, shown as pre-wrapped plain text. Markdown rendering would need a dependency;
    it's a follow-up.
  - Each tool call is a collapsible row, with its name, arguments and result.
  - Notices are styled apart.
  - Model and cost on each assistant message, plus a total for each turn.
- **Composer.**
  - A textarea with `maxLength` 20000. Enter sends; Shift+Enter adds a new line.
  - Send is disabled while a turn runs, and Stop shows then.
  - Errors appear inline: 409, 503, 400.
- **Updates.**
  - The first load comes from the `clientLoader`.
  - While running, it polls `?after=<last id>` every second and appends what comes back.
  - It never refetches the whole transcript each second.
  - It scrolls to the newest entry.
- **Money.** `money.ts`'s `formatUsd` shows costs.

## Tests

- **`chat_completions`, against a fake server on `127.0.0.1:0`.**
  - The request shape: model, messages including tool messages, tool schemas, `max_tokens`, and
    the bearer key.
  - Parsing text, tool calls, `usage.cost` and tokens.
  - 401 becomes Rejected, naming the variable. 402 passes the message through. 500 becomes
    Unavailable.
  - An oversized body becomes BadResponse.
- **The loop, against a fake model server with scripted responses.**
  - A plain answer.
  - A `create_project` call: the project row exists, the result is stored, and the model gets a
    final answer.
  - Malformed arguments and an unknown tool both become `is_error` results, and the loop goes on.
  - The 10-call limit writes a notice.
  - Stop between steps leaves "not run" results.
  - A model error writes a notice, and the transcript stays valid.
  - Repair fills in a dangling tool call.
  - Costs are stored as nanodollars.
- **History window (pure).** Empty, one entry, many entries, an oversized single turn, and never
  splitting a tool-call group.
- **Routes.**
  - Blank text gives 400.
  - A second POST while running gives 409.
  - With no key: 503, and nothing stored.
  - `after` paging.
  - Stop when idle gives 204.
- **Migration.** Two rows that break the CHECK constraints are rejected.
- **Mutation pass.** Break the window, the limit check, the transaction scope and the repair,
  and check that a test fails for each.

## End-to-end check

Free model only: `DIRECTOR_MODEL=nvidia/nemotron-3.5-lightning:free`.

1. `pnpm check` exits 0.
2. Ask the Director to "create a project called E2E check, then list the projects". The tool
   calls appear in `/chat`, the project appears in `/projects`, and the cost reads $0.00.
3. Restart the daemon. The transcript is still there.
4. Press Stop during a turn. A "stopped" notice appears, and the next message works.
5. Unset `OPENROUTER_API_KEY`. Sending shows the 503 message inline.
6. The desktop app shows `/chat`.

## Steps

1. `money.rs` and `secret.rs`, the shared files, plus `projects.rs` exposing `parse_name` and
   `insert`. That part is structural, and the existing tests still pass.
2. `chat_completions.rs` and its tests.
3. Migration 2, the `Chat` service, tools, the loop, routes and their tests.
4. The `/chat` UI, the nav entry and the bindings.
5. After the merge with supply: the `get_budget` tool and docs.

## Risks and rollback

- **Spend.** Each turn makes at most 10 calls of at most 8,192 output tokens. At the default
  model's prices, that's under $0.05 a turn. OpenRouter's key limit is the hard cap; set one on
  the key.
- **Prompt injection.** Tool output, such as project names, goes back to the model. The tools are
  low-impact (list and create), and nothing deletes or spends.
- **A cross-site POST could start a paid turn** if the `Json` content-type check were removed.
  Keep it. Origin checks come with authentication.
- **Rollback.** Revert the commits. Migration 2 only adds a table, but the daemon refuses a
  database migrated by a newer build. So after a revert, delete `data/director.db` or restore
  a copy.

## Not in this slice

- Token streaming over server-sent events.
- Markdown rendering.
- Several conversations.
- Managers and workers.
- Tickets and the broker.
- Per-project OpenRouter keys.
- Channels: Discord, SMS.
- Authentication.

## Progress

- 2026-11-12: plan written; base commits `b54f6df` (AppState) and `f692570` (dependencies).
- 2026-11-13: steps 1 to 4 built on the `director-chat` worktree branch. Step 5 (`get_budget`, docs)
  is left for after the merge with supply.
  - Live check with `nvidia/nemotron-3.5-lightning:free` through the browser pane and the HTTP API:
    create and list tool calls, the cost reading $0.00, the transcript surviving a daemon restart,
    Stop leaving a "not run" result and a "Stopped." notice with the next message working, and the 503
    message inline without a key. The desktop app (end-to-end step 6) was not run.
  - The default model `anthropic/claude-haiku-5.5` was never called.
- 2026-11-13: merged with `openrouter-supply` (`97a925e`); the `expect(dead_code)` on `mod money`
  is gone. Step 5 done:
  - `775bf5e`: a BYOK call's cost is OpenRouter's fee plus `cost_details.upstream_inference_cost`
    (what the provider billed the user's own key). `usage.cost` alone would have understated the
    default model's spend, which runs on this user's Anthropic BYOK key.
  - `7f98062`: the `get_budget` tool. It reads OpenRouter and stores its result after, outside a
    transaction, because it only reads; `Tool` is now `Db(DbTool) | GetBudget`.
  - Live check on the merged build, free model: one turn called `get_budget`, `create_project` and
    `list_projects`; all 12 `get_budget` figures matched `/api/openrouter/balance` and `/key` to the
    nanodollar; the transcript survived a restart. Stop and the no-key 503 were checked before the
    merge only. The desktop app was not run.

### Deviations from the plan

- **`max_completion_tokens`, not `max_tokens`.** OpenRouter's current docs mark `max_tokens` deprecated.
  The limit is still 8,192.
- **`reasoning_details` is stored and passed back.** The docs require unchanged `reasoning_details`
  on the assistant message when a reasoning model continues after a tool call. Migration 2 has a
  `reasoning_details` column (a JSON array, assistant rows only). The API type `ChatEntry` doesn't
  carry it. The free model returns it (`format: "unknown"`) and accepted it back.
- **Tool-call arguments that aren't a JSON object are echoed to the model as `{}`.** The stored call
  keeps what the model wrote and the daemon still answers it with an error. Some providers refuse
  such arguments, which would otherwise wedge the conversation until the call left the window.
- **A reply with no text and no tool calls is stored as an assistant entry** (cost kept) plus a
  notice, and is left out of what the model sees. A reply cut off at the token limit gets a notice.
- **An extra limit: 16 tool calls run per model reply.** The rest get "not run" results. Without it,
  one reply could carry thousands of calls.
- **`ChatError` has a `Refused { status, message }` variant** for 4xx other than 401, 402, 403, 408
  and 429 (an unknown model, a model without tool support, a bad request).
- **Errors inside a 200 body count as errors.** OpenRouter can send them there, as a top-level
  `error` or with `finish_reason: "error"`.
- **Repair also runs when a turn was cut off before any dangling call exists** (the transcript ends
  in a user message or a tool result), and it runs in the same transaction that stores the new user
  message, so its notice sorts before it.
- **`Starting` turn state.** Storing the user message is an await, and the lock is never held across
  one. A turn is `Idle`, `Starting` or `Running`; a guard resets `Starting` if the request is dropped.
- **`projects::all(conn)`** joins `parse_name` and `insert` as shared functions, so the tool lists
  inside its transaction.
- **`#[cfg_attr(not(test), expect(dead_code))]` on `mod money`.** The shared `money.rs` must stay
  byte-identical, and `checked_sub` is only used by the supply slice. Remove the attribute at the
  merge; the compiler reports it as unfulfilled once `checked_sub` is used.
- **`api.ts` resolves a 204** (the stop route has no body).
