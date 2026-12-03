# Compact at a number of tokens, and the eval's long context

Status: approved and built 2026-12-03 on the `swarm-eval` branch, not merged; from the swarm
eval's run 8 (`plans/swarm-eval.md`).
Done 2026-12-03: merged as #62 and deployed as director-0.1.0-8bc7d0b742 (schema 78).

## The problem

- **The eval has never tested long context.** In runs 1 to 8, no agent got a context warning or
  compacted. Sonnet 5.5 and Haiku 5.5 both have 1M-token windows, so with the defaults warnings
  start at 300K and compaction at 750K. The repo's manager peaks between 213K and 263K in every
  full run.
- **So the recall questions test the live context.** The answers the manager had seen were in
  front of it, and the two it hadn't seen it said it hadn't (run 8). Summaries, `history_read` of
  a summarized range, and memory across a compaction have never been exercised.
- **An account can't compact sooner on a 1M window.** Warnings can be set by tokens
  (`context_warn_tokens`, from 10K), but compaction only by a share of the window, at least 50%:
  500K. A conversation at 750K costs $0.075 a call on Sonnet 5.5 with a warm cache and nearly
  $1.90 with a cold one, so a user who wants long chats kept smaller has no way to ask.

## Goal

An account can set the number of tokens at which its chats compact, as it can for warnings; and
the eval sets it low enough that the repo's manager compacts during the spec audit.

## Not the goal

- **A new default.** Unset keeps compaction at 75% of the window, as now.
- **Per-chat or per-agent thresholds.** The account's setting covers every chat, as the warning
  setting does.
- **Reaching 750K in the eval.** It would cost about twice a run's $4 to $5 and tests the same
  code with a bigger number.

## Design

- **Store.** `director_settings.context_compact_tokens`, an integer from 50,000 to 10,000,000,
  default 10,000,000 (a migration). 50,000 leaves room for the newest 20,000 tokens a compaction
  keeps and a summary.
- **Use.** `ContextLimits::compact_at` takes the smallest of `compact_tokens`,
  `compact_percent` of the window, and what the reply limit leaves. Warnings stop below it, as
  they do now below the percent.
- **Set.** `context_compact_tokens` in the settings API beside `context_warn_tokens`, checked the
  same way, and a field beside it in the web app's settings.
- **The eval.** `drive.py` sets compaction at 200,000 tokens, the first warning at 100,000 and
  one every 5% of the window, so the manager is warned at 100K and 150K and compacts once near
  the end of the spec audit. The scorecard reports each compaction's size, time and cost, and
  the `history_read` calls; it gains what the eval's scorecard section asks for and it lacks:
  whether a summary names entry ids and a range, and whether a read opened one.

## Options that lose

- **Lower `context_compact_percent`'s floor.** One percent of a 1M window is 10,000 tokens, and
  the same percent applies to every window size; a number of tokens is what warnings use.
- **Raise the eval's allowance until the manager reaches 750K.** About $9 a run instead of $4.50,
  and every agent in the tree waits longer on bigger calls.
- **A model with a smaller window for the manager.** The eval's models, Sonnet 5.5 and Haiku 5.5,
  both have 1M.

## Steps

1. The migration, `compact_tokens` in `ContextLimits`, and the settings API, with tests:
   compaction at the smallest of the three; a value out of range refused.
2. The web app's field; the docs on context limits.
3. The eval's settings in `drive.py`, and the scorer's summary lines; then run 9.

About 150 lines with tests, and the field.

## Progress

- [x] Approved 2026-12-03
- [x] Step 1: migration 76, `ContextLimits::compact_tokens` and `COMPACT_TOKENS`, the settings
  API's `context_compact_tokens`; tests in `compaction`, `db` and `director`.
- [x] Step 2: the settings page's Compact at k tokens, then Or at % of the window; the
  architecture page and the manual.
- [x] Step 3: `drive.py`'s `CONTEXT`; the scorecard's Summaries lines (range, ids cited, reads
  into the range after) and, for each recall answer, whether it was live, compacted away or
  never in the context before the question. Checked on a copy of run 8 with a compaction added.
- [x] Run 9 ($3.51): warned at 100K and 150K, compacted once at 184,615 tokens at the manager's
  own call; summary with its range and citations. The compaction came after the recall
  questions, so run 10 compacts at 120K (`plans/swarm-eval.md`).
- [x] Run 10 ($4.43): compacted during the spec audit; recall across it worked through
  `history_search` and `history_read`. Two summaries failed at the chat's 8,192-token reply
  limit; fixed in 965ac5e.
- [x] Run 11 ($3.04): two compactions, both whole. The automatic one's summary call used 10,891
  tokens, past the old limit. Recall across them worked.
