# Hold a warm cache's part of a call at the cached price

Status: approved and built 2026-12-03 on the `swarm-eval` branch, not merged; from the swarm
eval's run 5 (`plans/swarm-eval.md`).
Done 2026-12-03: merged as #61 and deployed as director-0.1.0-8bc7d0b742.

## The problem

- **Before each call, the budget holds its worst case** (`pricing::Worst`, `Turn::reserve`): the
  whole prompt at the dearer of the prompt and cache-write prices, plus the reply limit. That is
  what the call would cost if the provider's cache were cold, so a budget is never passed.
- **A long-context agent's worst case is about 20 times what its calls cost.** In run 5 the
  repo's manager held a 247,000-token conversation on Sonnet 5.5: $0.62 of each call's worst case
  was the prompt at $2.50 per million, while its 103 calls cost $3.36 in all, about $0.03 each,
  since all but the newest few thousand tokens were read from the cache at $0.10 per million.
- **So it stopped with enough left for a dozen calls.** It stopped three times for its budget
  with $0.49 to $0.55 left, and its hirer raised it each time. One stop outlived the cache, and
  the call after it paid the $0.63 rewrite. Under that pressure it also skipped the spec's tables
  in its long read, which the eval's recall question then found.
- **Cutting the reply limit (c5cba53) can't help:** the prompt's part alone is past what is left.

## The evidence

In runs 2 to 5, 488 Sonnet calls came within 4.5 minutes of their chat's previous call. None
wrote the previous prompt to the cache again: every one read it. Of the 8 that came after longer
gaps, the one at 304 seconds read it too, and the 7 after 5 to 18 minutes wrote it all again.

Run 7 again: the repo's manager stopped the second its previous call ended, with 146,000 of
147,000 prompt tokens read from the cache. The stop held $0.41; the call after the raise cost
$0.03. With $2 for the spec audit, it read the spec's prose and not its tables, since with them
each call's hold would have passed its budget. Run 7's five workers' stops came after 12 minutes,
cold: this plan rightly leaves those as they are.

## Goal

A call made while its chat's cache is warm holds the part its previous call sent at the cached
price, and only the rest at the worst case's prices.

## Not the goal

- Changing what is charged: spend is still each reply's real cost.
- Guessing at caches across chats, or a provider's cache we don't see priced (no cached price,
  no warmth).

## Design

- **Warm:** the chat's previous call, on the same provider and model, ended under 4 minutes ago
  (Anthropic keeps a prefix 5 minutes from its last use; OpenAI at least 5), and its reply was
  stored with its prompt tokens.
- **The hold:** of the prompt estimate, the previous call's prompt tokens at the cache-read price
  (`Worst` gains a cached part), the rest at the dearer of the prompt and cache-write prices, plus
  the reply limit at the completion price, at the tier the whole prompt falls in. Cold, or with no
  cache-read price: as now.
- **What it gives up:** a budget is no longer never passed. When a provider drops a warm cache
  early, one call can pass it by up to the difference on the cached part: $0.59 for run 5's
  manager. The evidence says that is rare; the spend still records it, and the next call is held
  against what is left, so it can't happen twice in a row unnoticed.
- **Words:** `docs/architecture/spend.md` and the manual's limits page say so.

## Options that lose

- **Tell hirers the worst case instead** (agents_overview showing each agent's next hold): keeps
  the guarantee, but a hirer then has to keep 20 calls of headroom for a long-context agent, and
  the allowance pays for none of it. Worth doing as well, not instead.
- **A margin on the hold** (say, half the cached part at the full price): passes the budget by
  less when a cache is dropped, but still stops a long-context agent well short.

## Steps

1. `Worst` with a cached part, and the warm check in `Turn::reserve`, with tests: a warm chat's
   hold prices the previous prompt as cached; a cold one, or another model's, holds as now.
2. The docs.

About 120 lines with tests.

## Progress

- [x] Approved 2026-12-03
- [x] Built: `Worst::of` takes a cached part, `chat_store::warm_prompt` finds it, and
  `Turn::reserve` holds it for a turn's calls and a compaction's cached summary. Tests in
  `pricing`, `chat_store` and `turn_call`.
