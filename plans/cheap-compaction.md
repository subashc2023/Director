# Cheap compaction: a cache hit on the chat's model, or the fast tier, and nothing cut

Status: approved 2026-11-19 with the four picks as written; built on branch `compaction-warnings`
(steps 1-6), so both merge into `direct-providers` together. See Progress.

## Goal

In your words (2026-11-19):
- Compaction should cost little, in one of two ways: a model that is 20+ times cheaper, or a cache
  hit on the same model, which is about as much cheaper.
- No naive trimming: shorten or summarize long tool results on their own first, then summarize
  the whole.
- You choose which of the two happens.
- Then merge.

Done means:
- an account picks how its chats compact: **cached** (the chat's own model, sent the chat's own
  request plus one message) or **fast** (the account's fast tier, sent the transcript);
- no compaction leaves anything out. A transcript that doesn't fit the summarizing model is first
  made smaller by summarizing its longest tool results one by one. If it still doesn't fit, it is
  summarized in parts, each part updating the last part's summary;
- every call a compaction makes is counted in the spend and held against the budget.

## What exists today

- **One kind of call** (`Turn::compact`, [chat/turn_call.rs:223](../crates/directord/src/chat/turn_call.rs)):
  - The chat's own model, with `SUMMARY_PROMPT` as the system prompt and the older part flattened
    to text as one user message.
  - Each tool result is cut to 2,000 characters (`compaction::RESULT_CHARS`), and the oldest part
    is cut to fit the window (`compaction::request`, `omitted`).
  - Nothing is cached, so the whole request is paid at the full input price.
- **What caching needs** (Anthropic's docs, read 2026-11-19):
  - **Same prefix:** the cache covers a request's prefix in the order tools, system, messages.
  - **Same `tool_choice`:** changing it throws away the cached messages.
  - **Same thinking settings:** changing them does too.
  - **How the cache is found:** automatic caching (`cache_control` at the top, as
    [anthropic.rs:424](../crates/directord/src/anthropic.rs) sends it) looks back up to 20 blocks
    for an earlier entry. One more message is well within that.
  - **How long it lives:** 5 minutes, renewed on each read.
  - **Prices:** a read is 0.05× the input price on Opus 5.5 and Sonnet 5.5 (0.025× on Fable 5.x,
    0.1× on most others), and a write is 1.25×.
  - **OpenAI:** caches a prefix by itself (`prompt_cache_key`). **OpenRouter:** keeps a
    conversation on one upstream (`session_id`).
  - **The cost** comes from the cached tokens each call reports (`pricing::estimate`), so a cache
    hit already shows as cheaper.
- **The fast tier** (`tiers::ModelTiers`, Settings → Models) is the account's cheapest caliber.
  `llm_map` already calls it, and its run (`chat/fanout.rs`) does the rest:
  - a parallel run of up to 8 calls at a time (`run_calls`);
  - the budget hold for all of them (`hold_map`);
  - its spend in `tool_spend` (migration 49).
- **Tool results** from a machine are at most 20,000 characters (`director_machine::MAX_OUTPUT_CHARS`).

## The arithmetic

The example is a 1M chat on Opus 5.5 compacting at 750K tokens, input only. The summary's output
costs the same whichever way it's made.

| How | Input paid | About |
|---|---|---|
| Today, if nothing were cut | 750K × $4/M | $3.00 |
| **Cached**: ~740K read + the last step's ~10K written | 740K × $0.20/M + 10K × $5/M | $0.20 |
| **Fast**, on a model at $0.10/M input | 750K × $0.10/M, plus any per-result summaries | $0.08 |

- **Cached:** about 15× cheaper, written by the chat's own model with everything it saw.
- **Fast:** cheapest, but only as good as the fast model. The parts lose some links between
  distant steps.
- **Cold cache:** compacting by hand an idle chat whose cache has expired (more than 5 minutes)
  pays full price plus Anthropic's 1.25× write. See Risks.

## Decisions (my picks; yours to change)

1. **The choice is per account**: Settings → Director → Context, beside the limits just built.
   It's stored on `director_settings`, so the Director's chats and every hire follow it. A per-chat
   override is a follow-up if you want one.
2. **The default is cached.** It needs no setup, it is the most faithful (the model summarizes
   what it actually saw, tool results whole), and it costs 10-40× less than today's input price.
3. **"Cheaper model" means the account's fast tier**, the one `llm_map` defaults to, rather than a
   new model picker.
   - When the tier isn't set, or can't be called now (key gone, machine offline, a harness), the
     compaction runs cached on the chat's own model, and a notice says why.
   - Refusing would leave a filling chat with no way to compact.
4. **The cached call.** It is exactly the turn's next request (`read_request`: same system prompt,
   tools, messages, effort, reply limit and cache key), plus one user message, `CACHED_PROMPT`.
   - **The message:** stop, call no tools, write the summary under the usual headings, updating
     any summary the conversation starts with, plus your focus if you gave one.
   - **Tools and `tool_choice` stay**, since changing either loses the cache.
   - **A reply that calls a tool anyway** fails the compaction with a notice. Its cost is stored
     as an empty reply without the calls, as the no-summary case is today.
5. **The cached summary covers the whole conversation**, the newest part included, which also
   stays word for word after it. The model can't see entry ids, so it can't be told where the
   cut is. The overlap is a few hundred tokens of detail.
6. **When the cached call can't fit**, the transcript path runs on the chat's own model. That is
   a conversation plus `CACHED_PROMPT` past the room the reply needs (`threshold`), or a call the
   provider refused as too long. This is decided from the estimate before the call, not as a
   retry.
7. **The transcript path** (fast, and decision 6), in order:
   1. **Whole when it fits:** nothing is cut, and no extra calls are made. Shortening never saves
      tokens when the whole fits; it only adds calls.
   2. **Otherwise the long tool results are shortened first.** These are results over 2,000 tokens
      (`LONG_RESULT_TOKENS`), largest first, only as many as it takes to fit.
      - Each is counted at its summary's limit (`RESULT_SUMMARY_TOKENS`, 1,000) when deciding.
      - Each is summarized in its own call (`RESULT_PROMPT`, which shows the call that made it),
        8 at a time, at the model's lowest effort.
      - It is labeled `[Tool result, shortened; the agent saw it whole]`.
      - A result too big for one call goes in pieces, summarized in order.
   3. **If it still doesn't fit, it is summarized in parts.** It is split at line breaks (inside a
      line only when the line alone is too long). Each part is a call that updates the last
      part's summary (the `<previous-summary>` the prompt already handles).
   - **The calls** use the model's default effort and `DEFAULT_MAX_OUTPUT_TOKENS` (8,192) on the
     fast tier; on the chat's model, the chat's own.
8. **The spend.**
   - **The final summary call** goes on the compaction entry, as today.
   - **The calls before it** (shortened results, earlier parts) go in one `tool_spend` row, with
     `call_id` `compaction-<first_kept>` and their counts, unpriced ones included.
   - **The budget** holds each call's worst case before it is made, and for the shortening calls
     all of them together, as `hold_map` does.
9. **The entry says how it was made** when it wasn't one whole call, e.g. "(Summarized in 3
   parts; 12 long tool results were shortened first.)". The model is then told the summary is
   coarser. The old `omitted` note goes, since nothing is left out.

## Interfaces

```rust
// compaction.rs
/// How an account's chats compact (`director_settings.compaction`, migration 52).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum Compactor { Cached, Fast }

pub const CACHED_PROMPT: &str;          // the last user message of a cached compaction
pub const RESULT_PROMPT: &str;          // a long tool result's own summary
pub const LONG_RESULT_TOKENS: u32 = 2_000;
pub const RESULT_SUMMARY_TOKENS: u32 = 1_000;

impl Transcript {                        // keeps its parts; renders the same text
    /// The long results to shorten so the text fits `room` tokens: largest first, each counted
    /// at RESULT_SUMMARY_TOKENS once shortened; empty when it fits already.
    pub fn to_shorten(&self, room: u32) -> Vec<usize>;
    /// Result `index`'s call and output, for its summary call.
    pub fn result(&self, index: usize) -> (&ToolCall, &str);
    pub fn shorten(&mut self, index: usize, summary: &str);
    /// The text in parts of at most `room` characters, in order, together the whole text.
    pub fn parts(&self, room: usize) -> Vec<String>;
}
pub fn request(previous: Option<&str>, part: &str, focus: Option<&str>) -> String; // no cutting
pub fn cached_request(focus: Option<&str>) -> String;
pub struct Made { pub parts: usize, pub shortened: usize }
pub fn entry_text(summary: &str, transcript: &Transcript, made: Made) -> String;

// sessions.rs: Settings gains `compactor: Compactor`, loaded with `context`.
// chat/turn_call.rs: Turn::reserve(settings, route, model, prompt_tokens, output_tokens);
//   Turn::compact picks the path; compact_cached / compact_transcript inside it.
// chat/fanout.rs: run_calls becomes pub(super), for the shortening calls.
```

- **API:** `GET/PATCH /api/director` gains `compaction: "cached" | "fast"`. Anything else is
  refused (422 from serde, as other enums are).
- **Migration 52:**
  ```sql
  ALTER TABLE director_settings ADD COLUMN compaction TEXT NOT NULL DEFAULT 'cached'
      CHECK (compaction IN ('cached', 'fast'));
  ```
  The storage-limits plan then takes 53.
- **UI:** Settings → Director → Context gains a "Compact with" select: "Same model, cached" or
  "Fast tier". When no fast tier is set it adds "Fast tier not set".

## Tests

They are in the files they test. Each fails if its change is reverted.

**`compaction.rs`:**
- `a_transcript_keeps_tool_results_whole` replaces the 2,000-character cut test. It fails if the
  cut comes back.
- `the_longest_results_are_shortened_first_and_only_until_it_fits`
- `the_parts_fit_the_room_and_together_are_the_whole_text`, with a line longer than the room.
- The request test without cutting, and `entry_text`'s note.

**`chat/turn_call.rs`, on the fake model:**
- `a_cached_compaction_is_the_turns_request_plus_one_message`: the same tools, system and options,
  and the previous request's messages as its prefix. The fake's cached tokens land on the entry.
- `a_cached_compaction_that_calls_a_tool_stores_no_summary_and_says_so`
- `a_conversation_past_the_replys_room_compacts_from_the_transcript_on_its_own_model`
- `the_fast_tier_summarizes_the_whole_transcript_when_it_fits`: the call goes to the tier's model,
  with a 10,000-character result whole.
- `on_a_small_window_long_results_are_shortened_first_then_summarized_in_parts`: the call count,
  the `tool_spend` row, and the entry's note.
- `with_no_fast_tier_it_compacts_cached_and_says_so`
- `stop_while_shortening_stores_nothing_and_pays_for_the_calls_made`

**Elsewhere:**
- `director.rs`: the setting is saved and returned.
- `db.rs`: migration 52's default and check.

**Expected results that change** (an agreed behavior change once you approve):
- the two `compaction.rs` tests on cutting;
- the `turn_call.rs` tests that expect `SUMMARY_PROMPT` as the summary call's system prompt
  (about lines 962 and 1355);
- the compact-by-hand test in `messages.rs` (the focus now ends the cached message);
- `chat_store.rs`'s use of `compaction::request`.

**End to end (free):** a QA daemon on 7799 with the fake model, and `requests.jsonl` read back.
- **Chat 1 (cached):** the compaction request is the turn's last request plus the step since and
  `CACHED_PROMPT`. Its tools are byte-identical, and the entry shows the cached tokens.
- **Chat 2:** a fast tier set to a second fake model with a 16K window. The shortening calls are
  seen, then the parts, then the note, and the spend appears in the ledger.
- **Chat 3:** the fast tier unset, which gives the notice and a cached compaction.

**Paid check (needs your OK, under $0.25):**
- a ~30K-token chat on a Claude model, compacted by hand right after a turn, should show cached
  tokens of about the prompt less the last step;
- then the same on a cheap OpenRouter fast tier.

## Steps

Each step leaves `pnpm check` green.

1. **Structural.** `Turn::reserve` takes the model and the reply limit, `run_calls` is shared, and
   `Transcript` keeps its parts. No test changes.
2. **The transcript path loses nothing**, still on the chat's own model: whole, else shortened
   results, else parts. The side calls' spend goes in `tool_spend`.
3. **The cached path**, for the chat's own model, with decision 6's way out.
4. **Migration 52**, `compaction` on `/api/director`, `Settings.compactor`, and the fast tier with
   its notice.
5. **Web:** the select, and the regenerated bindings.
6. **Docs:** the manual's compaction page and its wiki test, ARCHITECTURE, and the module comment.

Then `pnpm check`, the e2e, and the merge into `direct-providers` with `compaction-warnings`. The
merge stays local: pushing and deploying wait for you.

## Risks, rollback, observable changes

- **The model calls a tool instead of summarizing** (cached). The compaction fails with a notice,
  and the turn goes on under the hard point, as a failed compaction does now. The paid check shows
  whether real models comply.
- **A cold cache:** compacting by hand after 5+ minutes idle pays full price for the whole
  conversation (plus 1.25× on Anthropic), more than today's cut transcript. Automatic compaction
  follows a call within seconds, so it is warm.
  - **Not built:** take the transcript path when the newest call is older than 5 minutes. It is
    a follow-up if the paid check or your use shows it matters.
- **Quality on the fast path:** parts and shortened results lose detail. `history_search` still
  finds everything word for word, and the entry's note says how it was made.
- **Time:** the shortening calls run 8 at a time; the parts run one after another.
- **Rollback:** revert the branch's commits. Migration 52 only adds a column, which an older
  build doesn't read.
- **Observable changes:**
  - **Requests:** the compaction request (cached: the chat's own request, with tools).
  - **Spend and entries:** the cost of compacting, `tool_spend` rows for compaction, and the
    entry's note.
  - **API:** `/api/director`'s new field. **UI:** the select. **Manual:** its text.
  - **Schema:** migration 52, so storage limits takes 53.

## Open questions

The four decisions above that are yours:
1. Per account only.
2. Cached as the default.
3. The fast tier as the cheaper model.
4. Cached with a notice when the fast tier can't be used.

## Progress

- 2026-11-19: drafted; approved.
- 2026-11-19: steps 1-6 built: 66f1f6f (structural), 15d3f6f (transcript path), 0d2cd7a (cached
  path), 05d6dad (migration 52, API, fast tier), 3821ea9 + 06eb6e9 (web), c308904 (docs).
- 2026-11-19: `pnpm check` passed. The free e2e passed on QA 7799 with a fake Ollama model, all
  three chats as Tests says, but with the fast tier on the assumed 128k window (Ollama names no
  window), so chat 2 was made long enough for it: eleven 20,000-character reads, each step with
  48,000 characters of reply. Settings → Director → Context checked in headless Edge, desktop
  and phone. `compaction-warnings` and this fast-forwarded into `direct-providers` locally (16
  commits ahead of origin); not pushed or deployed. The paid check waits for your OK.
- 2026-11-19: the paid check passed, $0.018 in all, on QA 7799 with the Anthropic and OpenRouter
  keys. Two chats on Claude Haiku 5.5 read five 18,000-character files over two turns (53K
  tokens), then were compacted by hand:
  - **Cached:** the summary call's prompt was 53,489 tokens, 53,168 of them read from the cache
    (all of the turn's last request, 53,170) and 317 written. Its input cost $0.0006 against
    $0.0053 uncached. It called no tool and wrote a summary with every heading; asked afterwards
    for a.txt's last line, the chat answered "CODE WORD: heron" from it.
  - **Fast tier** (`qwen/qwen3.7-flash` on OpenRouter): one call on the summarized part's
    transcript, 13,997 tokens, $0.00066, priced. Its summary is weaker: it calls each file 281
    entries, and its next step is a reply already sent.
- 2026-11-19: on "Push and deploy", `direct-providers` pushed (81fdc81..be1a138) and deployed
  21:02:58 UTC as director-0.1.0-be1a138f13 by `upgrade.sh`. Schema 50 → 52; the one account is
  on `cached`. Snapshot `/var/backups/director/pre-upgrade-20261119T210258Z.db`; rollback is
  `restore.sh` with it and director-0.1.0-08b6b987b1. No warning or error in the journal; both
  machines relinked within 1.5 s. Their programs differ from the new downloads, but the only
  machine-side changes since are the follow-ups' tests and comments, so neither was updated.

### Where the build differs from the plan

- **Spend is recorded as each call ends**, not in one row at the end: one `tool_spend` row for the
  shortened results together, and one for each earlier part, all as `compaction-<first kept>`.
  A crash or a refusal halfway then still keeps what was spent, and each hold covers only the
  next call, since what came before is already in the spend.
- **A result too long for a summary call of its own isn't shortened**: the parts carry it, cut
  inside its line, rather than its own pieces. It only happens for a result past the summarizer's
  window less 5,000 or so tokens.
- **A long result whose call fails stays whole** (a warning in the log); the parts carry it, and
  the entry counts only those shortened.
- **A summary call cut by Stop is paid for** (`tool_spend`, unpriced when no cost came), where
  before it was recorded nowhere.
- **A summarizer too small for parts** (under `MIN_PART_TOKENS`, 4,096, a part) fails the
  compaction with a notice, rather than make a call every few lines.
- **The fast tier's lookup** resolves the tier's choice itself (`Chat::resolve_choice`) rather than
  through `llm_map`'s `map_model`, whose refusals name `llm_map`.
