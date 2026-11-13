# Stop cancels the model call in flight

Status: **built 2026-11-13** on `direct-providers` (9c7b903, e54bc20, 1e2da67 and the docs
commit), approved with the picks below. See "Progress" at the end for what differs from the plan
and what is still unchecked. The user asked "Write the Stop plan" after the streaming work listed
it first under what's left (`plans/streaming-and-parity.md`, decision 6 and "Left").

## Goal

Pressing Stop ends the model call in flight within about a second instead of letting it run to the
end. What had streamed stays on screen and in the transcript. The transcript stays one that every
provider accepts, and the session's spend still says when a cost is unknown.

## How Stop works today

- `POST /api/sessions/:id/stop` sets the turn's `stop: Arc<AtomicBool>` (`chat.rs:690-702`).
- `drive_turn` checks it before each model call (`chat.rs:981`), and `answer_pending` checks it
  before each tool call (`chat.rs:1103`). A call already sent runs to the end, up to its timeout
  (2 to 30 minutes, `CallOptions::timeout`). The doc comment's reason: "it is already paid for".
- The finished reply is stored, its tool calls get "not run: stopped by the user", then the notice
  "Stopped.".
- `shutdown` sets the same flag, waits up to 5 s (`SHUTDOWN_GRACE`) for each turn to reach a
  checkpoint, then aborts the task. An aborted call loses what streamed; the next message's
  `repair` writes "The previous turn was interrupted before it finished."
- The UI shows "Stopping…" until the turn ends (`conversation.tsx:372-381`, `composer.tsx:142`).

## What the providers say (checked 2026-11-13)

- **OpenRouter** ([streaming docs](https://openrouter.ai/docs/api/reference/streaming)):
  - You cancel a stream by closing its connection.
  - For supported upstreams this stops processing and billing at once. Those include OpenAI,
    Azure, Anthropic, DeepSeek, xAI, Together, Fireworks and DeepInfra.
  - Unsupported upstreams keep generating and bill the whole reply: Google, Google AI Studio,
    AWS Bedrock, Groq, Mistral, Alibaba, Perplexity and about twenty more.
  - The generation id is in the `X-Generation-Id` response header.
  - `GET /api/v1/generation?id=` (free) reports `cancelled`, `total_cost`,
    `upstream_inference_cost` and `tokens_completion`.
- **OpenAI** ([background guide](https://developers.openai.com/api/docs/guides/background), Limits
  section):
  - Closing the connection is the documented way to cancel a synchronous response.
  - The docs don't say what a cancelled response is billed.
- **Anthropic**
  ([streaming guide](https://platform.claude.com/docs/en/build-with-claude/streaming), "Error
  recovery"):
  - No cancel endpoint is documented, and the docs don't say what a cut stream is billed.
  - The guide says tool-use and thinking blocks can't be partly recovered; text can.
  - For 4.6 and later models, a cut reply is continued through a user message, not by putting
    the partial text in a final assistant message.
- **Ollama**: not checked; it is local and free.
- **Every wire reports usage only at the end of the stream.** That's OpenRouter's last chunk,
  Anthropic's `message_delta`, OpenAI's terminal event and Ollama's usage chunk. Anthropic's
  `message_start` does carry the input usage. A cut reply has no usage, so its cost is unknown.

So "already paid for" holds only for what was generated before the cut, on every upstream except
OpenRouter's unsupported list.

## Assumptions

- Dropping reqwest's response future closes the request. On HTTP/1.1 the connection is dropped,
  because the body wasn't read to the end. On HTTP/2 (`http2` is enabled) the stream is reset.
  The fake endpoint is HTTP/1.1, so the tests check that case. The live check covers HTTP/2
  through OpenRouter's `cancelled` flag.
- A stopped reply is kept as the text and thinking that streamed: exactly what the user saw.
  - No tool calls, ever: a call's arguments may be half written, and a stored call would need a
    result. `Live` holds no tool calls, so none can leak in.
  - No native content: a thinking block without its signature and encrypted reasoning that was
    cut short can't be sent back.
  - Later turns send it as a text-only assistant message, the same way a reply from another
    provider is sent today, which all three APIs accept. It is never the last message: the next
    request ends with the user's new message, so it isn't a prefill.
- A stop that lands before the request has gone out counts as one unpriced call. That can only
  happen during the first call to a Claude model after a restart, which reads Anthropic's model
  list first. The count errs high, so the spend still shows "≥".

## Open questions (my pick first)

1. **Shutdown cuts calls in flight too.** (a) Yes, with one signal for Stop and shutdown. A reply
   that would have finished within the 5 s grace is cut, but every longer one keeps its streamed
   text; today those are lost to the abort. (b) Two signals: shutdown waits out the grace, then
   cuts. That saves replies finishing within 5 s, but adds a second flag and a second code path.
   **Pick (a).**
2. **What the model sees of a cut reply.** (a) Its text, as streamed. That is what chat apps do,
   and "continue" works. (b) Nothing: it is kept for the UI only. That needs a new column and a
   history filter. **Pick (a).**
3. **Pricing cut OpenRouter replies.** Their cost could be read back from
   `/api/v1/generation`. That means reading the `X-Generation-Id` header and a delayed second
   request. **Pick: a follow-up.** Here, every cut reply is unpriced (zero on Ollama).

## Options for the mechanism

- **(A) Race the call against the stop signal, inside `Inference::complete`.** **Picked.**
  - `tokio::select!`, biased toward the call: a reply that is complete when Stop arrives is kept
    whole.
  - The select wraps only the wire call. Pricing runs after it, outside the race, so a reply that
    has fully arrived is never thrown away while its price is looked up.
  - Dropping the losing future closes the request. No client changes: the three wires stay as
    they are.
  - `Inference` returns a typed outcome, so `drive_turn` can't treat a stop as a failure by
    accident.
- **(B) A cancellation token passed into each wire's stream loop.** Rejected.
  - Three clients would change instead of one caller.
  - It can only check between chunks, and a model reasoning without a summary can send nothing
    for minutes, so it would need the same select anyway.
- **(C) Abort the turn task (`JoinHandle::abort`).** Rejected.
  - It loses the streamed text, the notice and the turn's log line, and leaves the repair to the
    next message as "interrupted".
- **(D) Race in `drive_turn` around `inference.complete`.** Rejected.
  - It would also cut the price lookup that follows a finished reply. That's an OpenRouter
    catalog read of up to 20 s on the Anthropic and OpenAI paths, and cutting it would throw away
    a complete reply and its tool calls.

The flag becomes a `tokio::sync::watch` channel, so the turn can await it as well as read it. The
file already uses `watch` for `Live`. No new dependency.

## Interfaces

- `chat.rs`:
  - `TurnState::Running { stop: watch::Sender<bool>, .. }`; `run_turn`/`drive_turn` take
    `watch::Receiver<bool>`.
  - The checkpoints read `*stop.borrow()`. Awaiting it treats a dropped sender as a stop: only
    `shutdown` drops it, after sending `true`.
- `inference.rs`:

  ```rust
  /// How a call that was started ended.
  pub enum Ended {
      Replied(Completion),
      /// `stop` finished first. The request was dropped, which closes its connection: the
      /// provider's cue to stop generating. What had streamed went to `on_delta`. The provider
      /// reports no usage for it: `cost` is zero for a free provider, otherwise unknown.
      Stopped { cost: Option<UsdNanos> },
  }

  /// Makes `call` at `provider` unless `stop` finishes first. A reply that has arrived is
  /// priced whatever `stop` does.
  pub async fn complete(&self, provider: &ProviderDef, call: &Call<'_>,
                        stop: impl Future<Output = ()>) -> Result<Ended, ChatError>
  ```

- `chat.rs`, a pure function for the stored entry:

  ```rust
  /// The entry a stopped call leaves: what streamed (blank is None), no tool calls, no native
  /// content, no token counts, the session's model.
  fn cut_reply(live: &Live, model: &str, cost: Option<UsdNanos>) -> Completion
  ```

  - `drive_turn` stores it with `insert_assistant` and sets `live.entry`, so `/live` clients
    switch to the stored entry. Then it writes the notice "Stopped while the model was replying;
    the call's cost wasn't reported." (just "Stopped." on Ollama) and ends the turn.
  - The turn's log line counts the call, as unpriced unless the provider is free.
- `Chat::stop`'s doc comment: Stop ends a model call in flight at once, keeping what streamed.
  Tool calls still stop at the next checkpoint.
- Test support, `chat_completions::fake`: `FakeEndpoint::abandoned() -> usize`, the number of
  streamed replies whose client went away before the last part was sent.
- No schema change, no API shape change, no UI change.
  - The UI already renders a reply with no tool calls.
  - It shows "(no reply)" when a reply is empty.
  - A null cost shows as "–" per call and "≥" on the total.

## Tests

New tests, in `chat.rs` unless noted:

- Each one bounds its wait with `tokio::time::timeout`, so reverting the change makes it fail
  instead of hang.
- In each, the fake streams some events, then waits on a gate that stays closed until the test
  has checked the transcript.

1. **Stop during a streamed reply.** The fake streams thinking and "Hel", then waits.
   - Stop ends the turn while the gate is still closed.
   - The transcript is user, assistant (text "Hel", the streamed thinking, no calls, null cost),
     then the notice.
   - Once the gate opens, `abandoned() == 1`.
   - The next message's request carries "Hel" as an assistant message, and its reply is stored.
2. **Stop while a tool call is streaming.** The fake streams the text "Let me check" and the
   first fragment of a `create_project` call.
   - The stored reply has the text and no tool calls.
   - There are no tool results, and no project was created.
3. **Stop before anything streamed** (the reply's `gate`).
   - An empty assistant entry with a null cost, then the notice.
   - The spend counts one unpriced call.
   - The next request leaves the empty entry out.
4. **A reply that has arrived is kept whole**, in `inference.rs`, on an Anthropic session.
   - The fake catalog read is gated, so Stop lands while the reply is being priced.
   - `complete` returns `Replied`, with the tool calls and the cost.
   - In `chat.rs`, the same case stores that reply whole, answers its calls "not run: stopped by
     the user", and ends with "Stopped.".
5. **Shutdown during a streamed reply** ends the turn long before `SHUTDOWN_GRACE`, with the
   streamed text stored.
6. **Ollama**: a cut reply's cost is zero, and the notice is "Stopped.".

Existing tests whose expected results change (the agreed behavior change):

- `stop_during_a_model_call_leaves_not_run_results_and_the_next_message_works`.
  - It stops while its request is being answered, so the call is now cut.
  - The transcript is user, an empty unpriced assistant entry, then the notice, with no tool
    results. That replaces assistant, two "not run" results, then "Stopped.".
  - It's renamed `stop_during_a_model_call_cuts_it_and_the_next_message_works`. The "not run"
    coverage moves to test 4.
- `stopping_one_session_leaves_another_session_running`.
  - The stopped session's transcript loses its "not run" result.
  - The other session's expectations stay the same.
- `shutdown_stops_the_turn_at_its_next_checkpoint_instead_of_abandoning_a_paid_reply`.
  - Replaced by test 5, per open question 1.

After the tests, `pnpm check` (fmt, clippy, every test, typecheck, themes, model visibility,
build). Then a mutation pass over the new branches:

- never racing;
- an unbiased select;
- racing the pricing too;
- storing the tool calls;
- storing the native content;
- the wrong cost for a free provider;
- no `live.entry`.

## End-to-end check

**Free, in the browser pane**, on the QA copy (port 7787):

- Point a session at a model that answers slowly.
- Press Stop mid-reply. The button comes back within about a second, the cut text stays, and the
  notice is under it.
- Send "continue", and the model goes on from the cut.

**Paid: under a cent, run only after you approve it at that time.** For each of OpenRouter
(Claude Haiku 5.5), Anthropic (Haiku 5.5) and OpenAI (gpt-6-luna):

- Ask for a 600-word answer, and call `/stop` once `/live` shows about 100 characters.
- Check:
  - the turn ends less than 2 s after the stop;
  - the stored text equals what `/live` last served;
  - the next message is accepted with the cut reply in its history.
- OpenRouter only: a scratch script makes the same streamed request directly, closes it after
  the first text, and reads `/api/v1/generation` for that id. It should show `cancelled: true`
  and `tokens_completion` far below a full answer.
- Billing after a cut can't be checked per call on Anthropic or OpenAI. That stays "not
  verified".

## Steps (each leaves `pnpm check` green)

1. **Structural.** `stop` becomes a `watch` channel. The checkpoints read it, and the existing
   tests are unchanged.
2. **Test support.** `FakeEndpoint::abandoned`.
3. **Behavior.** `Inference::complete` races the call (`Ended`), and `drive_turn` stores the cut
   reply and its notice. This step adds tests 1 to 6 and changes the three existing tests above.
4. **Docs.** Update these:
   - `docs/ARCHITECTURE.md` §8 (a Stop bullet);
   - `Chat::stop`'s and `shutdown`'s doc comments;
   - `plans/streaming-and-parity.md` decision 6, pointing here.
5. **Checks.** The browser check, then the paid check if you approve it.

## Risks, rollback and observable changes

- **Upstreams that don't stop on a closed connection.** These are OpenRouter's unsupported list
  (Google, Bedrock, Groq, Mistral, ...) and possibly OpenAI and Anthropic directly, whose docs
  don't say. On those, Stop drops the rest of a reply that is billed in full anyway. The notice
  says the cost is unknown; nothing else changes.
- **A cut reply in the history.** The model sees a half sentence as its own earlier reply. That's
  the trade-off of open question 2.
- **Rollback.** Revert the commits. Stored cut replies are ordinary text-only assistant entries,
  which the old code reads as it does any reply.
- **Observable changes:**
  - Stop ends a call in flight at once; before, it waited up to the call's timeout.
  - A cut reply keeps what streamed, unpriced, and the session total shows "≥".
  - A call whose tool calls were still streaming leaves none. Before, the whole reply was stored
    and its calls answered "not run".
  - Shutdown cuts calls in flight instead of waiting up to 5 s for them.
  - There is a new notice text.
  - Three tests' expected results change.

## Follow-ups (not in this change)

- Pricing cut OpenRouter replies from `/api/v1/generation` (open question 3).
- A lower bound for a cut Anthropic call from `message_start`'s input usage.
- Stop doesn't cut a tool call in progress. Only `get_budget` makes a network call; it runs
  until its own timeout.
- A model call that times out is also unpriced, but leaves only a notice, so the spend doesn't
  count it. That gap was already there.

## Progress

Built as planned, with the three picks: one signal for Stop and shutdown, the cut text sent back,
pricing cut OpenRouter replies left for later. Steps 1 to 4 are committed, each with `cargo fmt`,
clippy and every daemon test green.

Where the build differs from the plan:

- **A fourth existing test changed.** `shutdown_stops_every_running_turn` also expected "not run"
  results. Under open question 1 both sessions now end with a cut reply and the notice, and the
  test no longer releases the replies.
- **Test 3 is the renamed existing test.** "Stop before anything streamed" was the same case as
  `stop_during_a_model_call_cuts_it_and_the_next_message_works`, so its checks went there: the
  empty unpriced entry, one unpriced call in the spend, and a next request without the entry. That
  test's reply is now held back, so the cut doesn't depend on timing.
- **`abandoned()` doesn't need the gate opened.** The fake's streamed body owns a guard that counts
  the reply when the server drops the body before the last part was sent, which it does once it
  sees the connection close. `dropping_a_call_mid_stream_closes_its_connection` in
  `chat_completions.rs` pins the HTTP/1.1 assumption on its own.
- **One more test:** `a_cut_reply_keeps_only_streamed_text_that_isnt_blank`, since blank text is
  dropped the way `anthropic::message_from` drops a whole reply's.
- **`ChatEntry`'s docs** say what a cut reply holds (the session's model, a null cost). This
  regenerated `bindings/ChatEntry.ts`. The doc text changed; the shape didn't.

Mutation pass (each mutant applied, the daemon tests run, then reverted):

- never racing: the 7 cut tests fail, each on its time limit;
- racing the pricing too: both "reply has arrived" tests fail;
- a free provider's cut reply unpriced: the Ollama test fails;
- the notice always "Stopped.": 4 tests fail; always the unpriced notice: the Ollama test fails;
- the cut not ending the turn: 6 tests fail;
- blank streamed text kept: the blank-text test fails;
- **unbiased select: survives.** It differs only when the reply ends in the same poll as Stop
  lands. A black-box test can't place both there without timing tricks, so the bias rests on its
  comment.
- Storing tool calls or native content, and skipping `live.entry`, have no separate code to
  mutate: `Live` holds no tool calls or native content, and a cut reply is stored through the
  same path as a finished one.

Found while testing, not changed: `openrouter::tests::a_dead_server_is_unavailable` binds a port
and drops it, and on Windows another test's fake can be given that port. It failed once in six
full runs, together with `a_key_saved_in_the_app_is_sent_from_the_next_call_and_beats_the_environment`,
whose fake received the stray request. Using a port nothing listens on, as `keyless_openrouter` in
the chat tests does (127.0.0.1:9), would remove the race.

**Free browser check, done 2026-11-13** on the QA copy (port 7787), with
`google/gemma-4-31b-it:free` on OpenRouter and the daemon logging `h2=debug`:

- Asked for a 600-word story. Pressed Stop with about 1,400 characters of text streamed. The
  composer's Send button came back 49 ms after the click.
- The cut reply stayed on screen and in the transcript, ending mid-sentence ("The handwriting
  was"). It had the session's model, a null cost, no token counts, no tool calls, and its 2,168
  characters of thinking. The notice "Stopped while the model was replying; the call's cost wasn't
  reported." was under it. The spend showed 2 calls, 1 unpriced, after the next turn.
- The client sent `Reset { stream_id: StreamId(1), error_code: CANCEL }` on its HTTP/2 connection
  to OpenRouter 1.5 ms before the turn finished. That confirms the HTTP/2 assumption for reqwest.
  h2 logs frame kinds and stream ids only, not header fields or data.
- "continue" was answered from the cut: the next reply began "elegant, a looping cursive…".

**Paid check, done 2026-11-13** with the user's approval, on the QA copy. A script asked each
route for a 600-word story at effort low (no tools, replies capped at 2000 tokens) and called
`/stop` once `/live` had shown 100 characters of text:

| Route | Stop after | Turn ended after the stop call | `/live` vs stored text | Follow-up quoted the cut |
|---|---|---|---|---|
| OpenRouter `anthropic/claude-haiku-5.5` | 1.4 s, 140 chars | 6 ms | equal (140) | "loo" |
| Anthropic `claude-haiku-5-5` | 2.0 s, 311 chars | 6 ms | 311 of 320 (see below) | "wedged beh" |
| Anthropic, again | 2.1 s, 280 chars | 5 ms | equal (280) | "The lens room smelled of br" |
| OpenAI `gpt-6-luna` | 4.5 s, 123 chars | 4 ms | a prefix: 123 of 127 | "between the sea and" |

- Each cut reply kept its thinking exactly as `/live` served it, had the session's model, no
  cost, no token counts and no tool calls. Each had the unpriced notice under it, and each
  session's spend showed 2 calls, 1 unpriced.
- When `/live` showed less than was stored, the extra text had streamed after the script's last
  poll and before the cut. The turn had ended by the next poll, so that text reached the client
  only through the stored entry, as `LiveUpdate::running` documents. On the OpenAI run the
  script checked that what `/live` served is a prefix of the stored text; the extra was " and".
  The first Anthropic run predates that check.
- All three providers were reached over HTTP/2, and each cut sent
  `Reset { error_code: CANCEL }` 1.4 to 2.3 ms before the turn finished.
- The follow-ups show that a cut reply sent back as plain text works on all three wires,
  Anthropic's included (a cut reply has no `native` content, so `anthropic::request_body`
  rebuilds it as text).
- **OpenRouter's generation record.** A scratch script streamed the same request straight to
  OpenRouter over HTTP/2 and closed it after 106 characters (2.2 s). The record for that id said
  `cancelled: true`, `tokens_completion: 41`, `total_cost: 0.0000247` (41 tokens, against about
  800 for a whole 600-word story). That is, billing stopped at the cut. The upstream was "Claude
  Platform on AWS", not BYOK. The record took 48 s to appear, which bounds how soon a follow-up
  could price a cut reply.
- Two false starts, both the script's: at its default effort (medium) Haiku 5.5 spent all 1000
  tokens thinking and wrote no text, so nothing was cut; and the first `/stop` call had no JSON
  body and got a 400, so that turn ran to its end ($0.00064).
- Spend: $0.0016 reported across the priced calls, plus the four cut calls, which report
  nothing. At this price ($0.50 per million output tokens) even four whole 2000-token replies
  would add only $0.004.
- Not verified: what Anthropic and OpenAI bill for a cut call. Their APIs report no usage for
  it, and per-call billing isn't visible without an admin key.
