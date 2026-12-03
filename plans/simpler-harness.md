# A simpler harness: fewer layers, and summaries that open

Status: approved 2026-12-02, with changes (Decided). The same day, the eval it began with was
dropped on a cost review, before it spent anything. Changes ship on review, `pnpm check` and
daily use (Decided 2). Asked for after a review of the harness against recent work on agent
harnesses ("What should we do next for Director … Are we anti-bitter-lesson-pilled anywhere? …
kind of like we're flying blind").

## The problem

- **Some layers tell the model how to work instead of letting it.** Each is an assumption about
  what the model can't do:
  - **A Director chat has no folder,** so it gets no files, shell, Python or terminal
    (`tools.rs:806-871`, `context.rs:63-66`).
    - Every job becomes a hire: a new context, a brief, and a report cut to 20,000 characters.
    - A manager is told to "hand building to workers; do yourself only what is quicker than
      writing the brief" (`agent_types/manager.md:6`).
  - **`models_pick`** routes parts of a job to the cheapest model "near the best".
    - It is 2,468 lines, plus the parquet dependency, with prompt rules at `context.rs:66-70`,
      `manager.md:6` and `docs/manual/roles-and-hiring.md:71-88`.
    - The scores are public LMArena ones, with hand-set thresholds, not how models do on this
      account's work.
  - **`track_record`,** which the prompts say to trust over `models_pick`, judges an agent only
    by whether its report starts with "Report from " (`agents.rs:996-1065`).
  - **Every report must say "what you filed in the team's wiki"** (`context.rs:89-91, 110-112,
    116-118`). That includes the reviewer, committer and pr-writer types, which have no wiki
    tools.
  - **Four of the six built-in types are fixed steps** that a strong model does in its own
    context: reviewer, committer, pr-writer and ci-fixer (`agent_types.rs:28-35`).
- **Memory's summaries are closed.**
  - A compaction summary names none of the entries it replaced. `history_search` and
    `history_read` reach them, but only by searching first.
  - Nothing records whether a memory page is ever read.
  - Each merge rewrites a page whole: the pattern ACE found can do worse than no memory.
- **What recent work says** (checked against the sources, Dec 2026):
  - **A bash-only agent** of about 100 lines (mini-SWE-agent) scores 65–74% on SWE-bench Verified
    with current models.
  - **One agent with read, write and bash** matched or beat four elaborate ML-engineering
    harnesses. Letting it delegate to subagents lowered its medal rate from 55.7% to 45.2%
    ([arXiv 2609.40303](https://arxiv.org/abs/2609.40303)).
  - **Across 260 configurations, every multi-agent design lost to one agent on SWE-bench
    Verified** ([arXiv 2512.08296](https://arxiv.org/abs/2512.08296)). Adding agents has negative
    returns once one agent scores above about 45%.
    - Multi-agent does pay on broad, parallel research: Anthropic's research system gained 90%,
      at 15× the tokens.
  - **Skills that models wrote for themselves scored below no skills**
    ([SkillsBench](https://arxiv.org/abs/2602.12670)).
  - **A memory rewritten whole collapsed from 18,282 tokens to 122**
    ([ACE](https://arxiv.org/abs/2510.04618)).
  - **Anthropic, March 2026:** "every component in a harness encodes an assumption about what the
    model can't do". Their own sprints and context resets became dead weight one model later.
- **Nothing measures whether a change helps, and nothing affordable would.**
  - An agent run is noisy: the same build passes a task one time and fails it the next. Seeing a
    20-point difference takes about 80 rollouts a build, and 10 points about 480.
  - At API prices that came to $130–250 for this plan at 20 points, and $800–2,500 at 10
    (Options that lost). A personal harness never earns that back.
  - Public benchmarks don't fill the gap: SWE-bench Verified is flawed and contaminated, a run
    costs thousands of dollars, and it isn't this work.

## Goal

1. **The cuts:**
   - `models_pick`, `track_record` and their prompt rules gone;
   - reports asked for the wiki only of agents that have its tools;
   - two built-in types instead of six;
   - agent slots set in the environment.
2. **Summaries that open** onto the entries they replaced: compaction's half of the memory system
   (Decided 1).
3. **The shifts, tried in daily use:** agents that do the work themselves and hire for the
   parallel parts, and starting a chat in a folder. Each is kept if it does as well in use, and
   reverted if not.

## Not the goal

- **A measured eval.** Dropped (Decided 2). It would make sense if outside funding paid for the
  tokens; Options that lost has its design.
- **Public benchmarks,** for the reasons above.
- **Turning memory off.** Memory stays on (Decided 1). The memory system is:
  - the wiki, which agents query and edit with its tools, and which memory from past chats files
    into;
  - compaction, whose summaries open onto the history they replaced (Phase 2).
- **`web_fetch`'s rule for a URL nobody gave it.** It asks the user while `curl` gets only a
  review, and that is deliberate:
  - a URL the model wrote itself can carry data out;
  - `web_fetch` is the one way out with no review (`plans/robust-tools.md:199-208`, decision 3).

  The review that suggested changing it was wrong to call this an inconsistency.
- **Fewer knowledge stores, and a budgeted `llm()` inside `python_run`.** Each needs its own plan
  (Later).

## Design

### How a change is checked

- **Review and `pnpm check`,** as for any change.
- **A task or two by hand** before a deploy that changes prompts, roles or tools: real jobs on a
  local build, on another port with its own data folder. Their cost is said before they run, and
  it is cents.
- **Then daily use.** Each change is one commit or a few, so one that makes things worse reverts
  on its own.
- **Cost stays visible.** Every call's cost is in `chat_entries`, so a change that makes chats
  dearer shows on the Spend page even though success isn't measured.

### Phase 1: the cuts

Each cut is one commit, or a few, of about 200 lines.

1. **The wiki clause only where the wiki is.** About 20 lines.
   - Today every report must say "what you filed in the team's wiki": `hired_lines` and
     `STARTED_MANAGER_PROMPT` (`context.rs:84-118`).
   - The reviewer, committer and pr-writer types have no wiki tools.
   - The clause goes only to a chat offered `wiki_write`, as `PAPERCUTS_PROMPT` already does. It
     stays the same for every agent of one type, so the cache is kept.
2. **`models_pick` and `track_record`**, in four commits. About 2,700 lines deleted.
   1. The prompt and manual text: `context.rs:66-70`, `manager.md:6`,
      `docs/manual/roles-and-hiring.md:22,71-88` and `docs/manual/tools.md:11`.
   2. `track_record` (`agents.rs:996-1065`), and where `agents_overview` shows it
      (`chat/calls/hiring.rs:941,1141-1158`).
   3. The tool: its toolset, spec and parsing in `tools.rs`. `parse_hidden` also has to drop the
      retired toolset id: saved hidden lists can hold `"models"`, and the web app sends the whole
      list back (`apps/web/app/conversation.tsx:237`).
   4. The modules: `arena.rs`, `picking.rs`, `chat/calls/picking.rs` and `visibility::is_shown`,
      plus parquet and the five crates only it pulls in.

   Hirers keep the tiers, and the prices and windows that `agents_overview` shows.
3. **Two built-in types.** About 300 lines.
   - Reviewer, committer, pr-writer and ci-fixer leave the built-ins.
   - They become blocks in the manual to install, as the papercut-fixer already is
     (`docs/manual/self-fix.md`).
   - Existing hires keep their stored text.
4. **Agent slots in the environment.** About 70 lines.
   - Today a team has 4 slots, 3 of them for agents (`chat.rs:121-126`).
   - Both become environment variables beside `DIRECTOR_MAX_TURNS`, with agents' slots kept
     below the team's.
   - The defaults stay, so nothing changes until an operator raises them.

**Memory reads,** beside the cuts and with no code: how often memory pages are read is a query
over `chat_entries.tool_calls` (`notes_read` and `notes_find` on `notes/memory/`), run by hand on
the server after a month. It tells which of memory's pages earn their merges (Later).

### Phase 2: summaries that open

About 100 lines. The small version of
[billion-context](https://pi.dev/packages/billion-context), whose model folds ranges of its history
and unfolds them again.

- **Director already has most of it:**
  - `context_compact` lets the model fold on demand;
  - every entry stays in the transcript;
  - `history_search` and `history_read` reach what a summary replaced.
- **What's missing** is the link from a summary to its entries. The summary names none
  (`compaction::summary_message`), so the agent has to search before it can read.
- **The change:**
  - in the fast tier's transcript, each line carries its entry's id (`#1234`;
    `compaction::Transcript` has none today), and the summary form asks for the ids each point
    came from;
  - every summary ends with the range it replaced, so `history_read` opens any part of it. A
    cached summary gets the range only, since its model never saw the ids.
- **Checked** by tests on a transcript with ids, then by compacting a long chat by hand on a local
  build and opening a range its summary names.

### Phase 3: the shifts, tried in daily use

Each is tried for a couple of weeks of normal work. It is kept if jobs come out as well, by the
user's judgment and the Spend page, and reverted if not. A toss-up keeps the current way.

1. **Do the work; hire for the parallel part.** Prompt only.
   - The manager type and the Director's role text say to do a job in their own context, and to
     hire for parts that run in parallel or only read.
   - Where: `agent_types/manager.md:6` and `context.rs:62-79`.
2. **Starting in a folder.**
   - A manager chat that the user starts already has a folder, its own tools, optional hiring,
     and asks that go to the user (`sessions.rs:81-86`). So this needs no code to try: the user
     starts coding jobs that way instead of in a Director chat.
   - If it does as well, managers the user starts get the notes toolset (`tools.rs:799-803`,
     `notes.rs:88-95`), so starting in a folder loses nothing. Merging the two roles would be its
     own plan.

### Later, each with its own plan

- **A budgeted `llm()` inside `python_run`,** so fan-out becomes a loop the model writes, as in
  Recursive Language Models (+26% over compaction).
  - It changes the machine protocol, and it lets reviewed code spend money.
  - Today's way needs only a line in the manual: `llm_map` over a file.
- **Fewer knowledge stores.** Today there are 7 stores and 14 tools, with about 500 tokens of
  "what goes where" in the prompt.
- **Memory pages that grow instead of being rewritten:** facts appended with their day and chat,
  instead of a merge rewriting the page whole (`memory/distil.rs:52-66`), as ACE found safer. The
  reads say which pages to start with.
- **A measured eval,** if outside funding ever pays for the tokens (Options that lost).

## Options that lost

- **A measured eval of our own work.** Approved with the plan, then dropped the same day on a cost
  review (Decided 2), before it spent anything.
  - **Tasks** were mined from commits that change a Rust test: the parent with the commit's test
    changes was the start, the subject line the ask, and the tests the grader. 15 were validated.
  - **Each rollout** was a child process with a new data folder, run on netcup under a user of
    its own, on GPT-6.1 Terra at medium effort. `compare` paired two builds by task, with a 95%
    bootstrap interval.
  - **The size:** 40 tasks × 2 samples a build saw about 20 points. The plan's 430 rollouts came
    to about $130–250; seeing 10 points would have cost $800–2,500.
  - **Why it lost:** a personal harness never earns that back, and it can't use the user's
    subscriptions.
- **A public benchmark as the eval.** SWE-bench Verified is flawed and contaminated, a run costs
  thousands of dollars, and it isn't our work.
- **A Claude Code or Codex subscription for the tokens.** Those workers run their own CLI's loop,
  so they would test the CLI, not Director's harness.
- **A switch per change in one build.** Every change would carry a flag, which is the complexity
  this plan removes.
- **Memory off for new accounts.** Turned down on review: the wiki and openable summaries are the
  memory system, and the reads count what memory is worth.

## Risks

- **A loss nobody sees.** With no measure, a cut that makes jobs a little worse ships unseen.
  Breakage shows in use, and each change reverts on its own.
- **Judging the shifts by feel.** A few weeks of use is a small, uneven sample. The Spend page
  shows cost exactly; whether jobs came out as well is the user's call, and a toss-up keeps the
  current way.
- **Hirers without `models_pick`** pick by tier, price and window, which `agents_overview` still
  shows.

## Decided (2026-12-02)

1. **Memory stays on** (on approval), as [memory-from-chats](memory-from-chats.md) decided. The
   wiki, which agents query and edit, is the memory system, with openable summaries beside it
   (Phase 2).
2. **No measured eval** (a cost review, the same day). The eval approved with the plan, on netcup
   with GPT-6.1 Terra and at most $250, was dropped before it spent anything, and its code with
   it. Changes ship on review, `pnpm check`, a task or two by hand, and daily use.

## Progress

Phase 1:

- [x] The wiki clause only where the wiki is
- [x] `models_pick` and `track_record`: the text, the record, then the tool with its modules (one
  commit, since either alone leaves dead code)
- [x] Two built-in types
- [x] Agent slots in the environment
- [x] A task by hand on a local build, on Claude Haiku 5.5 and Claude Sonnet 5.5
- [x] The deploy: director-0.1.0-8bc7d0b742
- [ ] Memory reads, after a month

Phase 2:

- [x] Summaries that open: the transcript's ids, the points' ids, and the range in the note
- [x] By hand on a local build, with Phase 1's task or two: compact a long chat and open a range its
  summary names

Phase 3:

- [ ] Do the work; hire for the parallel part, tried in use
- [ ] Starting in a folder, tried in use
