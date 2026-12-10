# Turns

A turn is the agent loop's unit of work: from a message (or a wake) to an answer, a pause or a
limit. This page covers how a turn is stored, scheduled, followed, stopped and repaired. Part of
the [architecture map](../ARCHITECTURE.md) (principle 8, and the diagram of a turn's life).

Code: `chat/engine/` (`turns.rs`, `slots.rs`, `turn.rs`, `turn_call.rs`, `live.rs`),
`chat/api/streams.rs`, `chat_store.rs` (the queue and the repair).

## A durable log

- **Steps.** `POST /api/sessions/:id/messages` starts the turn on a background task and returns
  at once. Each model reply and tool result is committed to `chat_entries` as it happens.
- **Exactly once, or said to be unknown.** A file write or a shell command can't share a
  transaction with the disk, so the session marks it running before its machine runs it and
  clears the mark with its result. The repair at the next startup (and before each new turn)
  answers a call still marked running "outcome unknown", and every other unfinished call "not
  run".
- **No automatic resume,** since resuming on its own would spend money with nobody watching. A
  turn stopped to ask about a tool call resumes only on an allow. Some things do start turns
  unasked, each bounded by the team's pool and its most an hour ([spend](spend.md#the-pool)), and
  by the loop check (below):
  - an agent's report, a timer an agent set (`wake_after`), a background command's end
    (`shell_start`), and the pool having room again for a chat that waited for it;
  - a schedule, the user's own word written ahead, which only a full login may save
    ([agents](agents.md#scheduled-runs));
  - a ticket, once the machines it needs are free ([agents](agents.md#tickets)). An agent's
    ticket is told it isn't the user's word.
- **Untrusted output.** Model output, tool names and arguments included, is parsed into typed
  values before anything runs.
- *Rejected:* a blocking request per turn. Closing the tab would cancel a turn mid-step, and turns
  outlast HTTP timeouts.

## Slots

- One turn runs per session, at most `DIRECTOR_TEAM_TURNS` (4) per team, and at most
  `DIRECTOR_MAX_TURNS` (16) across the server (`chat::TurnSlots`).
- Of a team's, at most `DIRECTOR_AGENT_TURNS` (3) are turns an agent's message started (a hire, a
  brief, a report). The daemon refuses to start unless that is fewer than a team's, so the user's
  own never waits behind agents.
- A turn beyond them is started anyway and waits in its own task: an agent's for one of its team's
  agent slots first, then any turn for its team's slot, then the server's. They wait in the order
  they asked (tokio's fair semaphores), saying so in the events stream, and Stop ends the wait.
- So one team can't take every slot, and nothing is refused.

## The queue

- **Steering.** A message sent while a session's turn runs is queued for it. The turn stores what
  is queued before its next model call, and a turn that would end with an answer takes what is
  queued and goes on.
- A turn that ends otherwise leaves its queue for the next message, which stores it first.
  `DELETE /api/sessions/:id/queue/:id` takes one back.
- **A table.** The queue is `chat_queue`, so it outlives a restart. The session's `turn` says what
  kind of turn runs, set in the transaction that starts it.
- **No message lost.** Queuing, and a turn's "store what's queued or end", are each one
  transaction on the writer, so no message is queued for a turn that won't take it. Only a turn
  this process runs takes messages.

## Event streams

**A chat's events.** `GET /api/sessions/:id/events` is one response of server-sent events while the
turn runs:

- a `state` (the session and its new entries) whenever it changes;
- a `live` update as the call streams, from the call in flight, held in memory. It names the
  reply's entry once stored, so the client swaps the streamed copy for it.
- The call in flight wakes the stream when it streams, stores its reply or the next call starts,
  and a stored reply goes out before the next call replaces its live copy. A read every second
  covers the rest (tool results, notices, the queue).
- It ends after the turn, and a reconnect resumes from `Last-Event-ID`, the newest entry sent.

**The session list.** `GET /api/sessions/events` streams the list the same way, for agents that
start and stop with nobody on their page: a `sessions` event (the whole list, as
`GET /api/sessions`) at once, and again only when it changes; and a `shared` event, the chats
shared with the account (`GET /api/sessions/shared`, [chat](chat.md#sharing)), the same way. It
reads them as soon as any turn starts or ends, a chat pauses without one, or a chat is shared or
unshared, and every 5 s for the rest (chats made or renamed elsewhere).

**Both** end with a `renew` event after 15 minutes, and the client opens them again. A stream
checks the login only when it opens, so one outlives a sign-out or a revoked login by at most
that. Their reads run on the read connections ([database](database.md#read-connections)); the
team view's stream is in [agents](agents.md#the-team-view).

**Call time.** A reply and a compaction's summary keep how long their call took
(`chat_entries.call_ms`): from its first attempt to the reply, retries and their waits included,
the wait for a slot not. A harness turn's, and older ones', are NULL. The team view's timeline
draws them.

## Restarts and repair

- **At startup,** before serving, every session still marked as running is repaired and unmarked,
  so a chat a crash or a restart cut off says so without a message sent. One whose turn had just
  stopped to ask keeps its question.
- **A hired agent** among them queues its report ("…stopped without a final answer: The previous
  turn was interrupted…") for its parent. A turn a shutdown stopped has queued its report already.
- **Once the server listens,** every chat an agent's message waits in is woken, and a timer that
  came due meanwhile fires, saying how late it is.
- Holds left on the pools are let go ([spend](spend.md#before-each-call)).

## Stop

Stop cuts the model call in flight.

- It drops the request, which closes the connection: the provider's cue to stop generating.
- What had streamed is stored as the reply: its text and thinking, never tool calls or native
  content. Its cost isn't reported. A Claude call's is priced at least: the prompt as
  `message_start` said it came to, and about a token for every 4 characters that streamed
  (`Inference::cut_cost`). Any other paid provider's is unknown, so the spend counts the call as
  unpriced.
- A tool call in progress runs to its end, except a shell command, which Stop kills with
  everything it started. On Unix, what it started in a session of its own (`setsid`) escapes that,
  and its output is read for 2 s more at most, so the call still ends.
- A turn still starting (storing its message, or reading its folders' instructions) starts
  stopped.
- Stop on an agent stops and pauses its tree ([agents](agents.md#pausing)).

## Stopping the daemon

Ctrl+C, or SIGTERM on Unix:

1. New turns are refused with a 503, and running ones are stopped as Stop does, with up to 5 s to
   end. Their notices and skipped calls say the server shut down, as a hired agent's report then
   does.
2. The event streams and machines' links end.
3. Only then does it wait for open connections, which those streams would otherwise hold open for
   good. Before closing any, it stops accepting, and gives the open ones 100 ms to end after their
   next answer (`Connection: close`), so no request is cut.

On a server, systemd holds the listening socket (`deploy/directord.socket`) and passes it in, so
what arrives during a restart waits for the next daemon instead of being refused
([hosting.md](../hosting.md)).

## Tickets give way

A ticket runs on machines its owner also uses, so its work yields to theirs
(`plans/work-queue.md`, 5).

- **One lane.** A call from a ticket's tree to a machine's model server first takes that
  machine's ticket lane (`Chat::ticket_lanes`, `TICKET_LANES`: 1), so a ticket's agents have at
  most one call in flight there. The user's own chats never wait for it. Stop ends the wait.
- **Giving way.** Before each step, a chat working for a running ticket (`tickets::in_ticket`: its
  tree's top is a ticket's chat) checks the machines it works and calls its model on (`give_way`).
  While one isn't free, it starts nothing new: it says once why ("Waiting: TOWER isn't free (on
  battery). This ticket goes on when it is.") and looks again every 5 s. What already runs there
  finishes: a reply being written, a command, a background job. Stop ends the wait.

## Retries and limits

**A failed model call is tried again, visibly.** A network failure, rate limit, 5xx or overloaded
provider gets up to three retries, after 2, 4 and 8 s, or the provider's `Retry-After` (at most
60 s). Each retry writes a notice, and Stop cuts the wait. A timeout, refusal or missing key ends
the turn at once.

**Hard limits:**

- no most of model calls or time a turn. Before each call, a turn stops when it repeats itself:
  its newest 3 steps since the newest message each made the same tool calls, with the same
  arguments, and got the same results (`chat_store::repeats`). Its notice says so, and a message
  goes on. A harness worker's turn, whose steps are the CLI's own, has 2 hours;
- 64 tool calls per reply;
- per call, the session's reply length (unless it sets one, 32,768 output tokens or less by its
  model, [providers](providers.md#reply-length)), and 120 s per
  8,192 tokens of it, at most 30 minutes; a reply that reaches it was writing its last call, which
  doesn't run: its result says the arguments were cut off (`chat_store::cut_call`). One that
  reaches it while thinking, saying and doing nothing, isn't sent back on later calls; once a
  turn the chat is told so, as a message from itself, and goes on;
- the model's window, kept by compaction ([context](context.md#compaction)), never by cutting
  history silently;
- the account's storage, checked before each call: at the limit the turn ends with a notice
  ([accounts](accounts.md#storage-limits));
- the team's pool and its most an hour, checked before each paid call
  ([spend](spend.md#before-each-call)).

Plans: `plans/director-chat.md`, `plans/harness-core.md`, `plans/stop-cancels-the-call.md`,
`plans/restart-gap.md`, `plans/host-load-and-tenancy.md`, `plans/managed-deployment.md`,
`plans/scheduled-agents.md`, `plans/work-queue.md`.
