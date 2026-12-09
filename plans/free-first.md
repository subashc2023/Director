# Free first: your machines and subscriptions before paid keys, and managers on a harness

Status: proposed 2026-12-09. It takes up `pool-sources` item 5 (free capacity first) and
`subscription-workers`' "natural next plan" (the Director or a manager on a harness), since each
needs the other: a subscription is free capacity only once more than workers can use it.

## The problem

The user has eight sources, in three kinds (`pool-sources`):

| Source | Kind | Limited by | How Director reaches it now |
| --- | --- | --- | --- |
| OpenRouter credit | metered | money; the pool | any chat, team 1's key |
| Groq, free tier | metered, free in fact | Groq's rate limits | OpenRouter with BYOK, counted at Groq's list price |
| Anthropic promotional credit (theirs) | metered, expires | money; the pool | team 1's key |
| Anthropic promotional credit (the wife's) | metered, expires | money; the pool | a second team's key |
| Claude Code and Codex subscriptions | subscription | the CLI's 5-hour and weekly windows | harness **workers only**, on the machine signed in |
| The 128 GB home machine | owned | capacity; mostly idle or serving | `machine` provider, its model server |
| TOWER, the 4090 desktop | owned | capacity; idle or gaming | `machine` provider; free rules (`--gpu-below`) |
| The M5 Max MacBook | owned | capacity; busy except at night | `machine` provider; free rules (`--idle`, `--on-power`) |

Two gaps keep the free ones from doing most of the work:

- **A tier names one model** (`tiers.rs`, `ModelTiers`). A hire, compaction's fast summaries,
  `llm_map` and an agent type's model resolve a tier to that one model, whether its machine is
  free, offline or gaming. Nothing says "TOWER's model when TOWER is free, else Sonnet". So the
  user picks paid models for tiers to be safe, and the machines sit idle.
- **A subscription only runs workers.** The Director and managers decide, hire and read reports
  on every turn: the costly, long-context part of a tree. They run on metered keys
  (`docs/architecture/machines.md`, "Who. Workers only"). A harness worker's own turns are free,
  but its hirer's aren't.

## Goal

1. **A tier is an ordered list of choices,** each a model as now: "Qwen on TOWER, then Claude
   Code Sonnet on the MacBook, then Sonnet on Anthropic". Each use takes the first choice that can
   serve now, and only the paid ones touch the pool.
2. **"Can serve now"** is one check: a machine's model needs its machine online and free by its own
   rules; a harness needs its machine free and its CLI not at a usage limit; a paid model needs the
   team's key, a balance that isn't empty, and room in the pool.
3. **A subscription's usage limit is a state, not an error:** Director remembers "Claude Code on
   the MacBook is limited until 14:00", skips it in tiers until then, and a harness agent that hits
   it waits for the reset rather than ending its turn with a notice.
4. **A manager can run on a harness:** hired with a harness model or tier, or a chat the user
   starts with folders. Director's own tools (hiring, briefs, asks, the wiki, notes, tickets,
   timers) are given to the CLI over the pipe it already speaks.
5. **Later, by its own question:** the Director on a harness.

## Not the goal

- **Using a subscription as an API.** Director never sends a harness a prompt to answer as a bare
  model behind its own loop. That is what Anthropic's terms rule out (`subscription-workers`, "The
  vendors' terms"). A harness agent is the CLI, unmodified, running its own loop, signed in on the
  user's own machine; Director's tools are offered to it as tools.
- **Counting subscription quota as money,** or reading the windows to plan around them
  (`foreman`'s "budgets in quota units"). A limit hit is remembered; nothing predicts one.
- **Moving a harness agent to another model.** Its conversation lives in the CLI on its machine
  (compact, edit, retry and branches are 400s there for the same reason).
- **Choosing per call within an agent's turn.** An agent's model changes only between turns
  (Design 3), so prompt caching and each provider's native content (`append-only-requests`) hold.

## What's there now

- **Tiers** are per account (`model_tiers`, JSON, `tiers::load`). Read by a hire's `tier`
  (`chat/calls/hiring.rs:195`), a re-brief's (`hiring.rs:569`), an agent type's model
  (`agent_types.rs`), `llm_map`'s default (`chat/calls/fanout.rs:218`, the fast tier) and
  compaction's transcript summaries (`compaction.rs`, the fast tier).
- **A chat's model** is its session's provider, model and `on` (a machine). `Chat::update` checks a
  change, and refuses one to or from a harness (`subscription-workers`, step 6 notes).
- **Readiness** is `NotReady` (`providers.rs:79`): no key, off, not shared, no models, no harness,
  a harness problem. Nothing there knows whether a machine is free.
- **Free** is `Relay::free` / `Machines::is_free` (`plans/work-queue.md`, 4): online, unlocked,
  and free by its own rules, which only tickets read today.
- **Money:** `pool::ready` and the keys' balances (`pool/keys.rs`) say whether a paid call can go.
- **Harness limits:** Claude Code's `rate_limit_event` with `status: rejected` and Codex's
  `account/rateLimits/updated` with `rateLimitReachedType` become a notice and nothing else
  (`harness/claude.rs:386`, `harness/codex.rs:340`). The turn ends as the CLI's does.
- **Harness turns** (`chat/engine/harness_turn.rs`): one CLI process per turn, resumed by its id.
  The CLI's commands and file changes are decided as `shell_run` and `files_write` (the policy,
  then the sentinel). An ask ends the turn; Allow redoes the call once. What the CLI hasn't seen
  (messages, Director's own results) is its next input (`unseen`).
- **What the CLIs offer for tools** (`subscription-workers`, "Not in this plan"): Claude Code's
  in-process MCP servers over its control protocol (`mcp_message` control requests), and Codex's
  dynamic tools (`item/tool/call` server requests). Neither has been tried here.

## Design

### 1. A tier is a list

- **`ModelTiers`' fields become lists** of at most 4 choices each, in the user's order. A stored
  single choice reads as a list of one, so nothing is migrated; a save writes lists.
- **Each choice is checked as now** (provider, model, `on` for a machine's), plus: a harness choice
  names its machine, and is refused for a tier only if no role that uses tiers can run on one (after
  Design 5, managers can, so it is allowed).
- **Settings → Models** edits each tier as an ordered list: add, remove, move up. Beside each
  tier: "Now: Qwen on TOWER" or "Now: Sonnet (TOWER is gaming)".

*Lost:* a separate "fallbacks" setting per model. It says the same thing in two places, and a tier
is already where the user says "this caliber, from these".

### 2. Can it serve now

One function, `tiers::first_usable(conn, relay, team, choices) -> (choice, skipped)`, in this
order for each choice:

- **A machine's model:** its machine is online, unlocked, offers the model, and is free by its
  rules (`Machines::is_free`). The rules are the same ones tickets read: TOWER at `--gpu-below 10`
  isn't used while a game holds the GPU.
- **A harness:** its machine is online and free, offers the harness with no problems, and has no
  remembered limit (Design 4). Free rules apply here too: a harness on the MacBook during the day
  would compete with the user's own Claude Code for the same window.
- **A paid model:** the team has its key, the key's balance (where there is one) isn't empty, and
  `pool::ready` says yes, the hour included.
- **None can serve:** the first choice is taken, and the call waits or fails as it does today
  (waiting for money, a machine offline). `skipped` lists why each was passed over, for the notice.

Used wherever a tier is resolved: a hire, a re-brief, an agent type's model, `llm_map`'s default,
compaction's summaries, memory's distil, and a ticket's tier (Design 6). The last three are single
calls, so they take the first usable choice each time.

### 3. An agent stays, until its choice can't serve

- **A hire by tier records its tier** (`chat_sessions.tier`, a new nullable column) beside the
  model it got.
- **At the start of each turn** of such an agent on a machine's model or a paid model: if its model
  can't serve now and another choice of its tier can, it moves there first (`Chat::switch_model`,
  as a re-brief does), with a notice: "Moved to Sonnet on Anthropic: TOWER isn't free (GPU at
  85%)." It never moves mid-turn, and never back up on its own: the next hire takes the free one
  again.
- **A harness agent doesn't move** (Not the goal). A limited one waits (Design 4); one whose
  machine goes offline waits as a machine's chat does now.
- **A model named outright,** not by tier, never moves.

*Lost:* moving back up when the free machine frees. Each move re-reads the whole chat uncached; a
long agent bouncing between TOWER and Anthropic as a game starts and ends would pay that each time.

### 4. A usage limit is a state

- **Remembered per machine and harness** (`harness_limits`: machine, harness, `until`, the reason;
  a table, so a restart keeps it). Set from Claude Code's rejected `rate_limit_event` (its
  `resetsAt`) and Codex's `rateLimitReachedType` (its window's `resetsAt`); with no reset given,
  an hour. Cleared at `until`, or when a turn on it gets a reply.
- **A harness agent that hits it** pauses (`Paused::Limited`, a new reason) in place of ending with
  a notice. The timers wake it at `until` with "Claude Code's limit has reset; go on.", as a wake
  timer does. Its hirer sees it waiting, not done.
- **Settings → Usage** shows, under the keys, each harness the account's machines offer: "Claude
  Code · MacBook: limited until 14:00" or "ready". Codex's `account/rateLimits/read` (free, no
  model call) adds its windows' use where it answers.

### 5. A manager on a harness

- **Who:** a hired manager whose model or tier gives a harness, and a chat the user starts with
  folders on a machine that offers one (`subscription-workers`' "a chat you start yourself on a
  harness"). The Director waits for open question 1.
- **Director's tools over the pipe.** The manager's toolsets, less those the CLI has its own of:
  - **given:** `agents` (hire, brief, the overview), asks, `wiki`, the manager's notes, `tickets`,
    `wake_after`, `history` (search and read);
  - **left to the CLI:** shell, files, Python, terminal, web search and fetch. Its commands and
    file changes stay decided as now (the policy, then the sentinel).
  - **Claude Code:** an in-process MCP server named `director`, declared when the driver opens the
    CLI; its tools arrive as `mcp_message` control requests and are answered on the same pipe.
    `--strict-mcp-config` stays, so no other MCP server comes in.
  - **Codex:** the same tools as `dynamicTools` on `thread/start` and `thread/resume`; each call is
    an `item/tool/call` request, answered with its result.
  - Step 1 confirms both by recording, before any code relies on them.
- **Running one** goes through `run_tool` as any chat's call does: the tool settings, an ask ending
  the turn (the CLI told no, Allow redoes it once, as for commands), results cut at 20,000
  characters. Stored calls keep the CLI's names (`mcp__director__agents_delegate`), so the
  transcript shows what it called.
- **Its prompt:** the manager type's text, the notes a manager is told and the machines block,
  appended at each launch as a worker's are. Claude Code records an appended prompt once per
  conversation (`--system-prompt-snapshot`); step 1 checks whether a resumed conversation takes a
  changed one, and if not, a change since its last turn goes at the head of its next input.
- **Reports and briefs** reach it as any message it hasn't seen (`unseen`), at its next turn.

**What a manager on a harness loses,** said in the model menu and the docs:

- Edit, retry, branches, the request view and compact by hand (the CLI keeps the history).
- Director's compaction and its checkpoints' recall ids: the CLI compacts on its own, so
  `history_search` and `history_read` reach only what Director stored of what streamed.
- Its machine. While its machine is offline or not free, it waits; it can't move (Design 3).
- Steering: a message waits for the CLI's turn to end, as for workers now.
- Thinking levels and reply limits: the CLI's own effort setting stands in.
- The sentinel still reviews its commands on the team's OpenRouter key, which the pool pays for. A
  team with no OpenRouter key reviews nothing, and every command asks (`sentinel-any-key`, not
  merged).

### 6. Tickets and tiers

A ticket's request (`schedules::Spec`) names a model or a tier. `tickets_add` takes `tier`, and a
ticket on a tier resolves it when it starts (Design 2), so a ticket is free work whenever a free
choice can serve. A ticket that needs a machine and a tier whose first choice is that machine's
model is the plain case: the 4090 does the work, on its own model, when it's free.

### 7. Later: the Director on a harness

What it needs beyond Design 5:

- **A machine and a folder.** The Director has none; a CLI needs both. It would run in its chat's
  scratch folder on a machine the user names in Settings → Director, with Claude Code's built-in
  tools limited to none (`--tools` with only `mcp__director__*`) and Codex in a read-only sandbox.
- **Always there.** The Director is the user's main chat. On a harness it is down whenever that
  machine is off, asleep or gaming, and it can't move. The 128 GB home machine is the only one of
  the three that's on all day.
- **The user's main chat loses edit, retry and branches.**

So it waits for open question 1 and a month of managers on harnesses.

## Options that lost

- **A per-call choice inside an agent:** free whenever the machine is, but each switch re-reads the
  whole chat at the new model's price, and native content (thinking, OpenAI's reasoning) can't
  cross providers.
- **Moving a harness agent off its harness by summary:** compact what Director stored into a
  summary for an API model. It loses the CLI's own context and results cut at 20,000 characters,
  and a manager mid-project would restart from a summary. Waiting for the limit is cheaper.
- **Reading the subscription windows and pacing work to them:** the vendors change them and
  Claude Code reports them only as they're hit. A limit remembered when hit is honest and enough.
- **Using the CLI as a bare model behind Director's loop:** what the terms forbid (Not the goal).

## Open questions (my pick first)

1. **The Director on a harness:** later, after a month of managers on harnesses (my pick, Design
   7), or now, on the 128 GB home machine?
2. **Free rules for tiers:** the same rules tickets read, so a gaming TOWER or a busy daytime
   MacBook isn't used (my pick); or only "online", leaving the rules to tickets.
3. **Expiring credit first:** leave the order to the user, with Settings' pace line as the hint (my
   pick); or rank a key with credit that would go unused ahead of an equal paid choice on its own.
4. **Step 1's recordings** need about four short real turns, two per CLI on its fastest model,
   from this Mac's Claude Code and Codex sign-ins. They spend subscription quota, not money. OK?

## Steps

About 200 lines each, each with its tests.

1. **Probe** (no code in the repo): record Claude Code with an in-process MCP server over the
   control protocol, and Codex with `dynamicTools`: the declaration, a tool call, its answer, a
   resumed conversation with a changed appended prompt, and a rate-limit event's fields. Scrubbed
   fixtures in `harness/fixtures/`. Findings in Progress.
2. **Tiers as lists:** `ModelTiers` lists, the one-choice read, the checks. Tests: an old row
   reads, a list of 5 is refused, a harness choice needs its machine.
3. **Settings → Models:** the ordered editor and the "Now:" line (`GET /api/models/tiers/now`).
   Web tests.
4. **`first_usable`:** the checks of Design 2, used by hires, re-briefs, types, `llm_map`,
   compaction and memory. Tests: a busy TOWER passes to the next; an empty key passes; none
   serving takes the first.
5. **Moving at a turn's start:** `chat_sessions.tier` (a migration), the move and its notice.
   Tests: a hire by tier on TOWER moves when TOWER stops being free; one named outright doesn't;
   a harness agent doesn't.
6. **Harness limits:** `harness_limits` (a migration), set from both CLIs' events, `Paused::Limited`
   and its wake, the skip in `first_usable`, the Usage lines. Tests with the fake CLIs.
7. **Tickets take a tier** (`tickets_add`, the web form). Tests.
8. **Director's tools in the translators:** `harness/claude.rs` and `harness/codex.rs` declare
   them and turn their calls into events, pure, tested on step 1's fixtures.
9. **The manager's turn:** `harness_turn` runs Director's tools through `run_tool`, the toolsets
   of Design 5, an ask ending the turn and Allow redoing it. Tests with the fake CLIs.
10. **Hiring and starting a manager on a harness:** the hire's check, the model menu for a chat
    started with folders, a tier choice that is a harness. Tests.
11. **Docs:** architecture/machines.md (harness agents), providers.md (tiers), agents.md (hiring,
    pausing), spend.md (what's free), the manual's roles-and-hiring and limits, README.

Steps 2 to 7 (free first) stand alone and can ship before 8 to 10. Step 1 is first because 8 to
10 depend on what it finds.

## Risks

- **The tool pipes don't work as documented.** Step 1 finds out before code depends on them. If
  Codex's dynamic tools are missing or experimental-only in the installed version, managers start
  on Claude Code alone.
- **A subscription runs out faster.** A manager's turns are long-context and frequent; a tree on
  one subscription will hit its 5-hour window sooner, and Anthropic's limits "assume ordinary,
  individual usage". Design 4 makes that a wait, not a failure; the tier's next choice serves new
  hires meanwhile.
- **Free rules read wrong.** An idle rule that can't be read counts as not met
  (`machines.md`), so a machine whose rules fail to read is skipped and work goes to paid. Settings'
  "Now:" line shows it.
- **A move re-reads the chat.** A long agent moved from TOWER to Anthropic pays its whole context
  once, uncached. It moves at most once per lost machine, never back.
- **Groq looks paid.** Its free-tier calls count at Groq's list price (`pool-sources`, question 1),
  so a Groq choice is treated as paid: it needs pool room, and the pool reads high.

## Progress
