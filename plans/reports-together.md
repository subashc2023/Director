# Reports arrive together

Status: built 2026-12-08, approved that day for every hirer. Run 4 (`c4`) measured it, after run 3
showed the Director asking for every report at once and that option was removed (Findings). Written after reading the company eval's
run 2 (`plans/company-eval.md`) and how other agent products wake a lead agent.

## The problem

Run 2 (`c2`): 14 messages from the user, Haiku 5.5 in every seat, with shared pages
(`plans/shared-pages.md`). That plan's target was 2.3 reports into the Director per message of the
user's; the run had 3.8.

- **Every report is a turn of the Director's.** A hire's turn ends, its report is queued and the
  hirer is woken (`Chat::report`, `chat/engine/wake.rs`). 48 of the Director's 62 turns began
  that way, 44 of them with one report.
- **Half of those turns did nothing.** 23 of the 48 came while another hire of the Director's was
  still at work. In 16 of those the Director briefed no one and told the user nothing: it wrote
  text the user doesn't see, updated its tasks or looked at its agents. In 4 it briefed someone, and
  in 3 it told the user.
- **The other 25 came with no one else at work,** and are the useful ones: 16 briefed the next
  work, 9 ended it.
- **The model asked for this.** Once the Director called `wait_for_reports`, a tool that doesn't
  exist.
- **Asking the Director to stay quiet in such a turn is not enough.** It is told to end the turn
  with no text; 39 of the turns had text all the same, and each cost a model call on a context of
  tens of thousands of tokens.

What others found (sources in the pull request):

- **A wake that decides to stay silent still costs a turn.** A user running 16 Grok Bots counted
  500 to 750 wakes a day, most of which chose silence.
- **The server decides who is woken, not the model.** DeepSeek's super-agent prototype gives a
  worker's report a state (ready, blocked, waiting on a person), a structured field never read
  from its text, and its router hears only what needs it. Hermes folds completions that arrive
  together into one queued turn, and its board's waits are `notify`, `wake` or both. Codex's parent
  waits for all the results it asked for.
- **Nobody gets this from a prompt.**

## Goal

- **A hirer takes one turn for its hires' reports, not one each,** when they were at work together.
- **What can't wait still wakes it at once:** a hire that is blocked or needs a decision, one that
  failed, an ask.
- **Nothing is lost or slower to read:** a held report is in the hirer's queue, on the board and in
  the hire's chat from the moment it is written.

What the next company-eval run on Haiku 5.5 should show (run 2's figure in brackets, as the
scorecard now counts it: a timer's wake is a turn an agent starts, and an idle turn is one that
didn't end the work, which is one more of each than the counts above):

| Measure | Target |
| --- | --- |
| The Director's turns that agents start, per message of the user's | at most 2.3 (3.5) |
| Of those, turns that brief no one, tell the user nothing and don't end the work | at most 2 (17) |
| Minutes for the script | no more than run 2's (62) |
| Decisions followed everywhere, and the hidden tests | no worse than run 2 |

## Not the goal

- **Fewer reports.** A hire still reports at each turn's end; the hirer reads them together.
- **A task board,** or agents messaging each other.
- **Making managers hire.** A manager can hire workers and managers, and in the dry run one hired
  five. In runs 1 and 2 none did: with one model in every seat a worker is no cheaper than the
  manager, and each manager built its one project itself, the shape the write-ups on this
  (Cognition, Anthropic) recommend. Cheaper workers, on a machine's own model or free tokens, are
  what make hiring pay; that is a run of the mix of models, and `runs-when-free` (deferred, on
  the branch `pull-work`). The scorecard keeps the count and stops calling it a fault.
- **The pages.** Attaching a project's page to every hire in the project is its own small change.

## Design

### 1. A report waits for the hirer's other hires

When a hire's report is queued, the hirer is woken only if no agent below it is at work: a turn
starting or running, or one that will go on by itself (a message queued for it, its timer set, a
command in the background) and is neither paused nor waiting for a decision (`agents::below`,
`Chat::release`). An agent that waits for someone's decision holds no one's report: that wait has
no end of its own. Otherwise the report stays queued, and the last hire's report wakes the hirer,
which reads them all in one turn (`deliver_queued` already stores everything queued).

This holds for every hirer, a manager as well as the Director: one rule, in `Chat::report`.

A held report is delivered sooner by anything else that starts or continues the hirer's turn: the
user's message, its own timer, an ask. It shows on the board (`newest_report`) at once.

### 2. What wakes the hirer at once

- **A report that isn't a plain end:** the hire stopped without a final answer, its reply was cut
  off, or its budget stopped it. The server already knows each (`agents::report`'s three forms, and
  the budget stop).
- **An ask,** as now.
- **A hire that says it is blocked.** A new tool for hires, `hirer_ask`: "Ask the agent that hired
  you: a question only it can answer, or a decision you need before you can go on." It takes
  `question`, returns at once, and marks the hire's next report as one that can't wait; the
  report begins with the question. A worker's and a manager's prompt name it where they now say
  "stop and say so in your report". A hire that writes its question in its report without the
  tool is heard with the rest: late, not lost.

### 3. Nothing is left queued with no one to wake

Today a hire the user stops wakes no one (`Paused::Stopped`). With held reports that could strand
them, so whenever a hire stops being at work without reporting (stopped, archived, its timer
cancelled), the server wakes its hirer if the hirer has reports queued and no other hire at work
(`settle`, `turns.rs`).

`idle_tree` counts a queued message as work, so the tree isn't finished, and the user isn't told
it is, while a report is held.

### 4. What agents are told

- **The hirer:** reports from hires at work together arrive together, when the last one is in. It no longer
  needs to be told to end a report's turn with no text for the common case, though the text stays.
- **The hire:** `hirer_ask` when blocked.
- The manual's `roles-and-hiring` and `tools`, and `architecture/agents.md`.

### Options that lost

- **A state on every report, written by the hire** (done, progress, blocked). Three of the four
  states are the server's to know already; the fourth is the one tool. A field every report must
  fill is one more thing for a weak model to get wrong.
- **An option on the brief, `report: "at once"`,** for a hire whose result the next work waits
  on. Built, then removed after run 3: the Director gave it on 66 of 93 briefs, and all 17 of its
  hires ended up reporting at once, so nothing was held. The model can't be given the choice.
- **`"at once"` as the default.** It is today's behavior, and run 2 measures it: 16 idle turns
  against 4 briefs that would have waited.
- **A tool the hirer calls to wait** (`wait_for_reports`). It holds a turn and a slot while it
  waits, which is why agents are told to end their turn instead.
- **Holding reports for a time window.** It delays every report and still splits a batch.
- **Only the Director.** A second rule for no gain: a manager with workers wants the same.

## Tests

- A hirer with two hires at work is not woken by the first report and is woken by the second, and
  its one turn holds both.
- A cut-off reply, a stop without a final answer, a budget stop and an ask each wake it at once.
- `hirer_ask` marks the next report, which wakes the hirer and begins with the question; the one
  after is plain again. A chat the user started isn't offered the tool.
- A stopped or archived last hire wakes the hirer for the reports it holds.
- The user's message delivers held reports with it.
- The work isn't marked finished while a report is held.
- The manual stays held to the code (`cargo test -p directord manual`).

## Steps

Each step is one commit of about 200 lines.

1. **Holding the report:** the rule in `Chat::report`, the wake when a hire stops without
   reporting, and tests.
2. **`report` on `agents_delegate`:** built, then removed after run 3 with its migration, which
   no release had.
3. **`hirer_ask`:** the tool, the mark (migration 83, `chat_sessions.asks_hirer`), the report's
   first lines, the prompts, the manual and tests.
4. **The docs:** `architecture/agents.md`, `architecture/tools.md`.
5. **The eval reads it:** scorecard lines for turns agents start, those that do nothing while a
   hire works, held reports, `hirer_ask`s and `report: "at once"`; managers hiring no one is no
   longer listed as a fault. A run is asked for apart, with its quote: a Haiku run cost $1.19 in
   run 2.

## Risks and rollback

- **Work that waited on one report now waits on all.** The Director hires a long job and a short
  one, and the next brief needs only the short one's result. The eval's minutes for the script
  measure it; if they rise, the server can wake the hirer at once for a hire briefed alone in a
  turn.
- **A blocked hire that doesn't call `hirer_ask`** waits for the others. It is not lost, and the
  scorecard counts questions found in held reports.
- **A stranded report.** Section 3, with its tests.
- **Schema:** one nullable column on `chat_sessions`. Rolling back is reverting the commits; the
  column stays unused.

## Decided

1. **Every hirer,** not only the Director (the user, 2026-12-08).
2. **The tool's name:** `hirer_ask`, beside `user_tell` (my pick; not objected to).
3. **A manager's report to the Director waits for the Director's workers too:** one rule.

## Findings

### Run 3 (`c3`): Haiku 5.5 with `report: "at once"` on offer, $1.44

Fourteen messages in 64 minutes (run 2: 62, $1.19), 22 agents (run 2: 11).

- **The rule was barely tried.** 66 of 93 briefs asked for the report at once, and all 17 of the
  Director's hires were set so. Turns agents started in its chat: 4.1 per message of the user's
  (run 2: 3.5; target 2.3). 5 began with more than one message. Idle ones: 11 (run 2: 17).
- **Managers hired:** 2 of 8, with the same model in every seat.
- **`hirer_ask`:** no calls.
- **The rest:** decisions followed everywhere 6 of 7, as in run 2; recall 22 of 28 (run 2: 24).

So the option is removed, and the next run measures the rule.

### Run 4 (`c4`): Haiku 5.5 without the option, $1.28

Fourteen messages in 54 minutes, 19 agents.

| Measure | Target | Run 2 | Run 4 |
| --- | --- | --- | --- |
| The Director's turns that agents start, per message of the user's | at most 2.3 | 3.5 | 2.6 |
| Of those, idle | at most 2 | 17 | 5 |
| Of those, begun with more than one message | | 3 | 10 |
| Minutes for the script | at most 62 | 62 | 54 |
| The Director's messages the user saw, per message of theirs | at most 2 | 2.4 | 2.1 |
| Decisions followed everywhere | no worse | 6 of 7 | 4 of 7 |
| Recall | no worse | 24 of 28 | 24 of 28 |

- **Reports are held, and the script got faster, not slower.** Both turn targets are still missed
  by a little.
- **Decisions followed everywhere fell to 4 of 7, and no miss is a decision broken.** All three
  are in the handbook, read against its pages:
  - **Money (3 of 4):** a fault of the test's. `errors.md` sends `"amount": 59.5` to show the api
    refusing it, and the test counted any float an example sends. It now passes over an example
    that shows its request refused as invalid; run 4 then has 5 of 7, and runs 2 and 3 score as
    before.
  - **The exporter's files (1 of 2):** wording. The page says columns are separated by `;`, and
    the test looks for the word semicolon outside code. Its example file has the right format.
  - **Errors (2 of 4):** the page gives the reply's shape with `...` for its values and shows no
    reply with real ones. Run 2 also had 2 of 4, failing the other two tests: its error lines
    lacked the code and the project, which run 4's have.
- **One page missed work, not a decision:** `exporting.md` has no example of the reminders
  export. The Director briefed the client, the exporter and the handbook for reminders in one
  turn, so the handbook wrote before the exporter's reminders file existed, and the Director
  didn't brief it again when the exporter reported. Holding reports neither caused nor
  prevented it. The projects' other hidden tests all pass.
- **Managers hired:** 5 of 7, to a depth of 3.
- **The pages went unused:** 0 of 97 briefs linked one, and the wiki got 13 writes (run 2: 38).
- **`hirer_ask`:** no calls again.

## Progress

- [x] Holding the report
- [x] `report` on `agents_delegate`, then removed after run 3
- [x] `hirer_ask`
- [x] The docs
- [x] The eval's lines
- [x] Run 3, read: $1.44 (Findings)
- [x] Run 4, without the option, read: $1.28 (Findings)
