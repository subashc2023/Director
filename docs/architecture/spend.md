# Spend

How money is counted, what a call costs, how budgets hold an agent tree to a limit, and where the
spend is reported. Part of the [architecture map](../ARCHITECTURE.md) (principle 5). Prices come
from [providers](providers.md#cost); a budget's pause is in [agents](agents.md#pausing).

Code: `money.rs`, `pricing.rs`, `budget.rs`, `ledger.rs`, `orgs.rs` (a team's spend).

## Nanodollars

Money is integer nanodollars (`UsdNanos`, 1e-9 USD).

- Amounts that arrive as JSON doubles are rounded once, at the edge (`UsdNanos::from_usd`).
- Price strings, up to 22 decimal places, are parsed digit by digit.
- Every value stays within ±$9M, so it is exact as a JavaScript number too (2^53 nanodollars is
  about $9,007,199). A sum or difference that would leave that range is an error.
- *Rejected:* f64, which breaks at the first subtraction; a decimal crate, which means one more
  dependency plus a string type in the UI.

## What a call costs

| Source | Cost |
| --- | --- |
| OpenRouter | Reported by OpenRouter, including what a BYOK provider billed the team's own key |
| Anthropic, OpenAI | Estimated from OpenRouter's price list (read at most hourly), cache and long-prompt prices included; the UI marks these with `≈` |
| A model the list doesn't price | Unpriced: counted as an unpriced call, never as free |
| Ollama, a machine's model server, a harness | Nothing |
| A call cut by Stop | Unpriced: the cost is unknown |
| The sentinel's review | Its calls' cost, with Jev's share apart (`screen_nanos`) |
| A tool's paid work | Recorded in `tool_spend`: a Tavily search at $0.008, compaction's shortening calls, `llm_map`'s calls |

**What counts as spend** is defined once, as the SQL `SPEND` (`ledger.rs`): one row per model call
(an `assistant` or `compaction` entry), per review that made any (`tool_reviews`) and per tool's
paid work (`tool_spend`). Every reader (a budget, a team, the ledger, a session, a delete) filters
it, so a new paid source is added there and nowhere else.

**Which team paid.** Each model call records the team that paid (`chat_entries.team_id`), as do
reviews and `tool_spend`. A team's spend (`GET /api/teams/:id/spend`, for its managers) sums them
for today, this week (from Monday), this month and all time, in UTC, with its calls and unpriced
calls.

## Budgets and the hold

An agent's budget covers its tree: its own calls and reviews, and every agent's below it.

- **A hire's budget** is for its lifetime, no larger than its hirer's at the hire. A raise in a
  brief may give room past what the hire has spent up to the hirer's own budget, so a manager
  that outlives one of the Director's allowances can be given the next (`plans/swarm-eval.md`,
  run 1). A parent may hand out more than it has: its agents then share what's left. A brief to
  a hire stopped for its budget that gives a budget no higher is refused, since the brief would
  start it only to stop it again (run 7); one without a budget goes, since the budget it stopped
  for may have been one above it. A new hire whose budget can't pay for its first call is refused
  (`Chat::budget_floor`): the brief's tokens at its model's prompt price and the shortest reply a
  call is cut to (4,096 tokens, or its own limit if less) at its reply price. The system prompt
  isn't counted, so the floor is under any real call's cost. A free or unpriced model, and a
  harness, have none (run 10's $0.01 "placeholder").
- **The budget note.** Once a hire's tree has spent 80% of its own budget (`budget::note`), the
  first tool result of its next step ends with what it spent of what, and asks it to finish the
  step it's on and report what's done, what's left and about what it needs, rather than stop
  mid-step when a call no longer fits (`plans/swarm-eval.md`, runs 11 to 14). Once per budget: the
  result keeps the budget (`budget_note_nanos`), and a raise is a new one. A chat the user started
  isn't told, since their next message renews its allowance. The tool's description and the
  manual say a budget is a cap, not a charge, so give room.
- **An allowance.** A chat the user started counts only what its tree spent since the user's
  newest message anywhere in it (entries after that message, reviews from its time). So each
  message renews it, and a report doesn't. A new chat gets the account's allowance
  (`director_settings`, $5 by default, Settings → Director); its Config changes its own.
- **Changing one.** `PATCH /api/sessions/:id` changes an agent's budget or a chat's allowance.

**Before each model call** of an agent, compaction's included:

1. **The worst case** (`pricing::Worst`): the prompt's estimate at the dearer of the prompt
   and cache-write prices, at the tier it falls in, plus the reply limit at the completion price.
   A free provider's call costs nothing. **A warm cache's part is held at the cache-read price**
   (`chat_store::warm_prompt`): when the branch's previous model call was on the same team,
   provider and model (as its reply names it), ended under 4 minutes ago (`WARM_FOR`; Anthropic
   keeps a prefix 5 minutes from its last use, OpenAI at least that), and no compaction or system
   entry has changed the prompt's start since, that call's prompt tokens are held at the tier's
   cache-read price, if it has one. Only calls that send the conversation on take it: a turn's,
   and a compaction's cached summary; a transcript summary or a long result's doesn't. Without
   it, a long-context agent's hold was about 20 times what its calls cost (run 5's manager: a
   $0.62 hold for calls of $0.03), so it stopped with a dozen calls' worth left. What it gives
   up: a provider that drops a warm cache early makes one call cost up to the cached part's
   difference more than was held, and a budget can be passed by that much. The spend records it,
   and the next call is held against what is left.
2. **The check and the hold** are one transaction on the writer
   ([database](database.md#the-writer)). For the chat's budget and each budget above it, what its
   tree has spent (calls, reviews and what its tools paid services), what it holds, and the worst
   case must fit. The worst case is then held (`chat_sessions.reserved_nanos`). So of two
   siblings that each fit alone but not together, one call runs and the other is refused.
   **A reply limit the budget can't pay for is cut** (`Turn::reserve`): to the longest reply
   whose worst case fits what the tightest budget has left (`budget::room`), in the same
   transaction, but not below 4,096 tokens (`SMALLEST_REPLY_TOKENS`, or the chat's own limit if
   that is less), under which a reply that thinks first often runs out before it acts. A hire
   on its hirer's model takes the hirer's reply limit, so a $1 hire under a 128,000-token limit
   at $10 per million would otherwise never make a call. A reply cut short at that limit is
   told the limit it had. The summaries of long tool results in a compaction aren't cut: each
   is short already.
3. **The reply's real cost** takes the hold's place when it is stored. The turn's end, and
   startup, let go of whatever is left.

`llm_map` holds its worst case the same way before any call, and `web_search` its price.

**When it doesn't fit,** or the model's price isn't fixed (a router) or can't be read, the turn
ends with a notice that says whose budget or allowance is short and what's left, and the chat
pauses (`paused: "budget"`). An allowance's next message renews it, unless one call can cost more
than all of it, when the notice says to raise it. When only what other calls in flight hold is
short, it doesn't pause: once those calls land, their agents' reports start it again.

**What can pass a budget:** unknown costs count as zero, as in the spend (a call cut by Stop, an
attempt that failed but may still be billed), and a review counts once it has run.

**Bounded twice.** What starts a turn without the user (a report, a timer, a background command's
end) spends from the allowance without renewing it, and the tree's turns without the user are
capped ([agents](agents.md#pausing)). A schedule's run has a budget of its own.

## Deleted chats

Deleting a chat keeps its tree's calls and reviews as `deleted_spend`, summed by team, account,
day, source, provider, machine and model, in the delete's own transaction
([chat](chat.md#star-rename-archive-and-delete)). A team's spend and the ledger add it, so a delete
lowers neither. A hire can't be deleted alone, since its spend counts against every budget above
it.

## The ledger

`GET /api/ledger`: where the model calls of the account's chats went over the last 30 UTC days,
and which chats made them. Three views count the same calls, so their totals match:

- **Supply:** each paying team, and where its calls went: a provider's API, a machine's model
  server (each reply records the machine that made it, `chat_entries.model_machine_id`; a
  harness's replies are its chat's machine), the sentinel's reviews, or a service a tool paid
  (`tool_spend`: Tavily's searches). Each row has calls, tokens, cost and unpriced calls.
- **Demand:** each agent tree, by the chat at its top (a chat with the Director, or a manager the
  user started), and one row, "Deleted chats", for what deleted chats spent.
- **Models:** each model by where it ran, with cached tokens too. The sentinel's reviews are one
  row there, as a review keeps only its deciding model and no tokens.

**How it reads.** It runs on a read connection, and reads only the window's calls: through the
partial index of costed entries by chat and time (`chat_entries_spend`) and the reviews' index
(`tool_reviews_by_session`), with the account's chats and the window pushed into each arm of
`SPEND`. A test holds its query plan to those indexes ([database](database.md#indexes-for-spend)).
A budget's sum reads a tree's calls through the same index, not its messages and tool results.

**Where it shows.** Settings → Usage, below each managed team's spend.

Plans: `plans/foreman.md`, `plans/director-chats.md`, `plans/unified-director.md`,
`plans/read-connections.md`, `plans/team-view.md`.
