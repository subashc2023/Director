# Spend

How money is counted, what a call costs, the pool a team's calls draw on, and where the spend is
reported. Part of the [architecture map](../ARCHITECTURE.md) (principle 5). Prices come from
[providers](providers.md#cost); the pause for money is in [agents](agents.md#pausing).

Code: `money.rs`, `pricing.rs`, `pool.rs`, `budget.rs` (the check before a call, an agent's
spend), `ledger.rs`, `orgs.rs` (a team's spend and pool).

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
| A call cut by Stop | Claude's: at least its prompt and what streamed; others': unpriced |
| The sentinel's review | Its calls' cost, with Jev's share apart (`screen_nanos`) |
| A tool's paid work | Recorded in `tool_spend`: a Tavily search at $0.008, compaction's shortening calls, `llm_map`'s calls |

**What counts as spend** is defined once, as the SQL `SPEND` (`ledger.rs`): one row per model call
(an `assistant` or `compaction` entry), per review that made any (`tool_reviews`) and per tool's
paid work (`tool_spend`). Every reader (an agent's spend, a team, the ledger, a session, a delete)
filters it, so a new paid source is added there and nowhere else.

**Which team paid.** Each model call records the team that paid (`chat_entries.team_id`), as do
reviews and `tool_spend`. A team's spend (`GET /api/teams/:id/spend`, for its managers) sums them
for today, this week (from Monday), this month and all time, in UTC, with its calls and unpriced
calls.

## The pool

A team's money (`pool.rs`, migrations 84 to 86 and 89). Every paid call of its chats draws on
it: turns, hires, compaction, memory, the sentinel's reviews, `llm_map` and web searches. No
agent has a budget of its own, and nothing renews with the user's messages.
`chat_sessions.budget_nanos` is still written, as its CHECK wants, and never read.

- **What it has:** what was put in (`pool_entries`: its start, money added, top-ups), less
  what the team's calls have cost (`pools.spent_nanos`) and what its calls in flight hold
  (`chat_sessions.reserved_nanos`). Triggers on `chat_entries`, `tool_reviews` and `tool_spend`
  add each cost as it is stored, so a check reads one row. A stored cost never changes, and a
  delete gives nothing back.
- **Its start.** A new team's pool has $5. When pools came (migration 84), each team started with
  the largest allowance its members had, or $5, so nothing stopped that day.
- **The routes** (`orgs.rs`), for the org's owners and admins and a personal team's owner, a
  change from a full login only: `GET /api/teams/:id/pool` (`pool::Pool`: added, spent, held,
  left, this hour's spend and its most, go on, the top-up and this month's top-ups); `POST` adds
  money; `PATCH` sets the most an hour, the top-up's level (`refill_to`, 0 stops it) and kept
  full's most a month (`keep_full_most`, 0 goes back to weekly); `POST .../pool/go-on`.
- **The weekly top-up.** In the first minute the server runs each week (from Monday, UTC), a pool
  with one gets what brings what was put in, less what was spent, back to its level; a pool with
  more is left as it is (`pool::refill_due`, run with the timers).
- **Kept full** (`plans/pool-sources.md`, 3): with a most a month set, a pool whose left falls
  below a fifth of its level gets what brings it back there (`pool::keep_full`), checked before
  each call and once a minute with the timers, as long as this calendar month's top-ups (UTC)
  stay within the most. Past it, calls wait for money, and the notice says the month's top-ups
  are used up. A pool kept full has no weekly top-up.
- **Not real money.** A top-up raises what Director may spend; it buys nothing. A provider's own
  auto top-up is set in its console.
- **The most an hour.** The same triggers add up each clock hour's spend (UTC, `pool_hours`, kept a
  day). Once it reaches the team's most (`pools.hourly_nanos`, $5 unless set), paid calls wait
  for the next hour. Go on lifts it for the rest of the hour (`go_on_hour`).
- **Guards, not rations.** The pool and the hour stop a loop spending fast. A bad loop on a paid
  model spends at most an hour's most before it waits, and never more than the pool has.
- **Free calls never wait.** A call that costs nothing (a machine's model server, Ollama, a
  harness) goes however little is left and whatever the hour has spent (`budget::decide`).

## Keys' balances

What a team's paid keys really have (`pool/keys.rs`, migration 88, `plans/pool-sources.md`). The
pool is the ceiling the team sets; a key's balance is the money behind it at one provider.

- **What it has:** a balance as of a time (`key_balances`), less what the team's calls on that
  provider have cost since, which triggers add up as the pool's do. The sentinel's reviews count
  against OpenRouter, whose key they use.
- **Read or entered.** OpenRouter's is read from its credits (`OpenRouter::read_balances`, once a
  minute for the teams due): a team never read or only entered, one read over 15 minutes ago with
  spend in the last hour, and one read empty, so its chats go on soon after it is topped up. It
  needs the team's management key; a team without one costs no request, and a failed read waits
  15 minutes. Any paid provider's can be entered from its console, with the day it expires; an
  entered balance is Director's own count from then, shown as "about".
- **Pace**, in a listing only: what the team's calls on the provider cost in the last 7 days and,
  for a balance that expires, what that pace would leave unused by its day.
- **The routes** (`orgs.rs`), for whoever manages the pool: `GET /api/teams/:id/pool/keys`; `PUT`
  and `DELETE .../pool/keys/:provider` enter one (balance and `expires_on`) and forget it.
- **Gaps.** Calls Director doesn't see (the key used elsewhere) aren't counted, so an entered
  balance reads high; a 402 corrects it to 0. A BYOK call through OpenRouter counts what the
  upstream provider billed, though OpenRouter's credit pays only its fee, until the next read.

## Before each call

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
   it, a long-context agent's hold was about 20 times what its calls cost. What it gives up: a
   provider that drops a warm cache early makes one call cost up to the cached part's difference
   more than was held, and the pool can be passed by that much.
2. **The check and the hold** are one transaction on the writer
   ([database](database.md#the-writer)). What the team has spent, what its other calls in flight
   hold, and the worst case must fit what was put in, and the hour must have room
   (`budget::reserve`). The worst case is then held. A key whose balance is known must have it
   too: a call that could cost more than its key has left waits for money. So of two calls that
   each fit alone but not together, one runs and the other waits. **A reply limit the pool can't pay
   for is cut** (`Turn::reserve`): to the longest reply whose worst case fits what is left of the
   pool and the key (`budget::room`), in the same transaction, but not below 4,096 tokens
   (`SMALLEST_REPLY_TOKENS`, or the chat's own limit if that is less), under which a reply that
   thinks first often runs out before it acts. A reply cut short at that limit is told the limit it
   had. The summaries of long tool results in a compaction aren't cut: each is short already.
3. **The reply's real cost** takes the hold's place when it is stored. The turn's end, and
   startup, let go of whatever is left.

`llm_map` and a memory run hold their worst case the same way before any call, and `web_search`
its price.

**What can pass the pool:** unknown costs count as zero, as in the spend (a call cut by Stop on
any provider but Anthropic, and a cut Claude call's thinking past what streamed; an attempt that
failed but may still be billed), and a review counts once it has run.

## Waiting for money

When a call doesn't fit, the turn ends with a notice, and the chat pauses (`paused: "budget"`)
and waits for its pool (`pool_waits`, migration 85):

- **Empty:** "Waiting for money: the next call could cost up to $…, and the team's pool of $… has
  $… left. It goes on once money is added in Settings."
- **The key empty:** "Waiting for money: the next call could cost up to $…, and the team's
  Anthropic key has about $… left." Then how it goes on: within a minute or two of OpenRouter
  showing money, where the team has a management key; otherwise once what it has is entered.
- **Out of credit at the provider:** a 402, or Anthropic's 400 that says the credit balance is too
  low (`chat_completions::error_for_status`), sets the key's balance to 0
  (`pool::keys::out_of_credit`) whichever call it refused: a turn's or a compaction's, a long
  result's summary, `llm_map`'s, a title's, memory's or the sentinel's. So the team's next calls
  on that key wait for money instead of each being refused. A turn's own call also pauses the chat
  in place of ending its work (`Turn::out_of_credit`): "Waiting for money: OpenRouter says the
  team's key is out of credit (…)". A plain chat, in no role, still ends its turn with the error.
- **The hour spent:** "Waiting for the next hour: the team's calls have cost $… this hour, its
  most. It goes on at the hour, or now if you say go on in Settings."
- **Going on by itself.** Once a minute (`Chat::fire_timers`, `pool::ready`), each waiting chat
  whose pool has money left and room in the hour, and whose key for the chat's provider has money
  left when its balance is known, is unpaused and woken by a message from itself:
  "[The team's pool has room again, with $… left. Go on where you stopped.]" So it goes on within
  a minute of money added, the hour turning, or Go on.
- **Held up:** when only what other calls in flight hold is short, it doesn't pause. Once those
  land, their agents' reports start it again, as does the user's next message.
- **No known price:** a model whose price isn't fixed (a router) or can't be read pauses the chat
  with a notice, and it doesn't wait for the pool: the user's next message, or its hirer's
  brief, resumes it.
- **Who hears.** A hire paused for money reports to its hirer at once. A paused agent on the board
  counts in Needs you, and is pushed once as "Waiting for money in the team's pool"
  ([notifications](notifications.md#blocked-work-a-sweep)).

## Deleted chats

Deleting a chat keeps its tree's calls and reviews as `deleted_spend`, summed by team, account,
day, source, provider, machine and model, in the delete's own transaction
([chat](chat.md#star-rename-archive-and-delete)). A team's spend and the ledger add it, so a delete
lowers neither, and it gives nothing back to the pool. A hire can't be deleted alone, since its
spend is part of every agent's above it.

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
An agent's spend reads its tree's calls through the same index, not its messages and tool
results.

**Where it shows.** Settings → Usage, below each managed team's pool and spend.

Plans: `plans/foreman.md`, `plans/director-chats.md`, `plans/unified-director.md`,
`plans/read-connections.md`, `plans/team-view.md`, `plans/work-queue.md`.
