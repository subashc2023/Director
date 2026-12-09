# Pool sources: real balances, a top-up that keeps it full, and credits that expire

Status: active (approved 2026-12-09, with the answers under Questions). It builds on `work-queue` (Phase 1, the pool), deployed
as director-0.1.0-5e9fcd97cb.

## The problem

A team's pool (`pool.rs`) is a ceiling the user sets: what Director may spend. It knows nothing of
the money behind it.

- **The real balance is elsewhere.** The user's money is OpenRouter credit, Anthropic promotional
  credit on two keys (theirs and their wife's), and Groq. Each runs out on its own. A key that
  runs dry first fails its calls with the pool still showing money: OpenRouter answers 402
  (`ChatError::PaymentRequired`), and the turn ends with a notice ("out of credits",
  `turn_call.rs`'s `a_model_error_writes_a_notice_and_the_transcript_stays_valid`). Nothing waits
  for the key to be topped up, as a chat waits for the pool.
- **Topping up is weekly or by hand.** `refill_to` brings the pool back once a week (Mondays,
  UTC). Busy weeks wait for Monday or for the user; quiet weeks top up nothing.
- **Promotional credits expire.** Credit that isn't spent by its date is lost, and nothing says how
  much is left, by when, or whether this pace will use it.
- **Paid and free capacity are chosen the same way.** A tier names one model. A ticket that could
  run on a free machine's model runs on whatever the Director's model is.

## Goal

1. **Each paid key's balance shows beside the pool**: read from the provider where it can be
   (OpenRouter), otherwise the amount the user enters, counted down by what Director's calls on
   that key cost since.
2. **A key known to be empty makes its calls wait for money**, as an empty pool does, rather than
   fail; and a 402 from the provider marks it empty.
3. **A pool can be kept full:** topped back up to its level whenever it runs low, up to a most a
   month, besides the weekly top-up there is now.
4. **A balance can have an expiry date**, and Settings says whether this pace uses it in time.
5. **Later: free capacity first.** A tier, or a ticket, may name a machine's model to use when that
   machine is free, and a paid model otherwise.

## Not the goal

- **Moving real money.** Director's top-up raises what Director may spend; it buys nothing. Real
  top-ups stay at the provider: OpenRouter's and Anthropic's own auto top-up settings, in their
  consoles.
- **Splitting one key's credit between teams.** A key belongs to one team (`keys.rs`), so its
  balance is that team's.
- **Subscriptions' limits.** A harness's 5-hour and weekly limits are the CLI's; Director doesn't
  read them. A harness call costs the pool nothing, as now.

## What's there now

- **Keys are per team and provider** (`keys.rs`, `PUT /api/providers/keys/:name?team=`); the
  environment's are the deployment's, used by the owner's teams. Two Anthropic keys means two
  teams, each with its pool.
- **OpenRouter's balance is read already:** `OpenRouter::balance` (`GET /credits`, needs
  `OPENROUTER_MANAGEMENT_KEY`) gives purchased, used and remaining, shown by
  `GET /api/openrouter/balance`. `key_status` gives a key's own limit and spend.
- **Groq isn't a provider.** Its models are reached through OpenRouter: paid from OpenRouter
  credit, or with a Groq key added in OpenRouter (BYOK), which Groq bills and OpenRouter
  reports the cost of.
- **Spend is kept per team and provider** (`chat_entries`, `tool_reviews`, `tool_spend`; the
  ledger sums them by provider), so what a key has cost since a date can be read.
- **Waiting for money** is `Paused::Budget` plus `pool_waits`; `fire_timers` checks each minute and
  wakes a chat once its pool has room (`pool::ready`).

## Design

### 1. A key's balance

A new table, `key_balances` (team, provider, `balance_nanos`, `as_of`, `expires_on`, `read_from`:
`provider` or `user`). One row per team and paid provider, made when someone sets it.

- **Read from the provider:** OpenRouter, when the team has a management key. Read every 15
  minutes while the team has calls, at once after a 402, and when Settings opens the pool.
  `remaining` is the balance; `as_of` is now.
- **Entered by the user:** any paid provider (Anthropic, OpenAI; OpenRouter without a management
  key). The user types what the provider's console shows, and its expiry if any.
- **Left now** is the balance less what the team's calls on that provider cost since `as_of`
  (the same sums the ledger reads). An entered balance is an estimate, and Settings says so
  ("about $12 left, by Director's count").
- **Settings → Usage** shows, under the pool, one line per key: "Anthropic: about $41 left,
  expires Jan 31" and "OpenRouter: $18.20 left".

### 2. An empty key waits

- **Before a call** (`budget::decide`): if its provider's key has a balance row and left is at or
  below the call's worst case, the call waits for money as for the pool, with the key named:
  "Waiting for money: the team's Anthropic credit has about $0.02 left. It goes on once it is
  topped up and entered in Settings."
- **After a 402** (OpenRouter), or Anthropic's low-credit refusal: the key's balance is set to 0
  as of now, and the chat pauses for money (`Paused::Budget`, `pool_waits`) in place of ending its
  turn. Its call is retried when it goes on. Anthropic's refusal is a 400 whose message speaks of
  the credit balance; its exact wording is matched against a real response before it is relied on.
- **Going on:** `pool::ready` also checks the key: a new balance read from OpenRouter, or entered,
  wakes the chats waiting on it within a minute.
- **A key with no balance row** is checked by the pool alone, as now.

### 3. Kept full

`pools` gains `keep_full_most_nanos`, a most a calendar month (UTC). With it set and `refill_to`
set:

- **When left falls below a fifth of `refill_to`,** money is put in to bring it back to
  `refill_to` (a `refill` entry), as long as this month's top-ups stay within the most.
- **Checked** when a call would wait for the pool (so it doesn't wait the minute) and in
  `fire_timers`.
- **Past the month's most,** calls wait for money as now, and the notice says the month's top-ups
  are used up.
- The weekly top-up stays for a pool without a monthly most. Settings offers one or the other:
  "Top up weekly to $X" or "Keep at $X, at most $Y a month".

### 4. Expiry

- A balance's `expires_on` shows as "expires in 23 days".
- **Pace:** what the team spent on that key in the last 7 days, times the days left. Settings
  says "at this pace, about $30 of it goes unused" when that is short of the balance.
- **Nothing is spent to use it up.** Using it is the user's choice: raise the pool's level, or point
  tiers at that provider. Item 5 is where Director would choose.

### 5. Later: free capacity first

Sketched only, for a plan of its own once 1 to 4 are in:

- A tier holds an ordered list in place of one model, such as "TOWER's model when TOWER is free,
  else Claude Sonnet on Anthropic". A hire, compaction or ticket on that tier takes the first
  one free or paid for.
- A ticket that names no model runs on its machine's model when it names a machine.
- Expiring credit could rank its provider first among equal models (Claude through Anthropic over
  Claude through OpenRouter).

## Options that lost

- **One pool per key in place of the team's pool.** It matches the money exactly, but a team then
  has several ceilings to set, and the user's question ("how much may Director spend") gets
  several answers. The pool stays the ceiling; the keys say what's really there.
- **Reading Anthropic's spend from its Admin API** (the cost report) in place of counting it.
  It needs an admin key on top of the API key, and it reports spend, not the promotional balance.
  Director's own count is the same number sooner. It could check the count later.
- **Topping up at any balance, with no monthly most.** A loop on a paid model would then be
  stopped only by the hour's most.

## Steps

1. Migration: `key_balances`; `pool.rs` reads left per key. Routes `GET`/`PUT
   /api/teams/:id/pool/keys/:provider` (admins, full login to change). Tests.
2. OpenRouter's balance read into it (15 minutes, after a 402, on Settings). Tests with the fake
   OpenRouter.
3. `budget::decide` checks the key; a 402 pauses for money in place of ending the turn; `pool::ready`
   checks the key. Tests: an empty key waits, a 402 pauses, a new balance wakes it.
4. Kept full: `keep_full_most_nanos`, the top-up when low, the month's most. Tests.
5. Settings → Usage: the keys' lines, entering a balance and expiry, the kept-full choice, the
   pace. Web tests.
6. Docs: architecture/spend.md, architecture/providers.md, README, the manual's limits page.

About 200 lines a step, step 5 the most.

## Risks

- **An entered balance drifts.** Calls Director doesn't see (the key used elsewhere) aren't
  counted, so it reads higher than the truth. A 402 corrects it to 0; the user corrects it
  upward. Settings says the number is Director's count.
- **A 402 for a key's own limit,** not the account's credit, reads the same. Both mean the call
  can't go; the notice names the key, and `key_status` tells them apart where it can.
- **Anthropic's low-credit message changes.** Then its refusal ends the turn as now; nothing worse.

## Questions, as decided on 2026-12-09

1. **Groq:** the free tier, used through OpenRouter with BYOK. So it has no balance of its own
   here: OpenRouter's credit pays only OpenRouter's fee on those calls, and the balance read from
   OpenRouter already counts that. One gap stays: OpenRouter reports a BYOK call's cost with
   what Groq would bill, so the pool counts free-tier calls at Groq's list price. The pool reads
   high on Groq work, never low.
2. **The wife's key:** on a team of the user's, a second one beside the team with their own
   Anthropic key, as a team holds one key per provider. That team's pool and balance are the
   user's to set.
3. **Kept full:** at a fifth of the level, with no setting.

## Progress

- 2026-12-09: steps 1 to 6 built on branch `pool-sources`, not deployed: key balances (migration
  88) and their routes; OpenRouter's read once a minute for the teams due; an empty key, a 402 or
  Anthropic's low-balance 400 makes calls wait for money; kept full (migration 89); each key's
  pace; Settings → Usage; the docs. Item 5, free capacity first, waits for a plan of its own.
- 2026-12-09: merged in #78 and deployed as director-0.1.0-b443f5f3a4 (schema 89). The server
  read team 1's OpenRouter balance within a second of starting. Anthropic's low-balance wording
  is still matched from its docs, not from a real refusal.
