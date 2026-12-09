# The company eval: one Director, several projects, a long session

Status: approved 2026-12-04, with the six picks below. Steps 1 to 4 are built (As built), and the
dry run and run 1 are read and fixed (Findings); run 2, the mix, is next and waits to be asked
for (Cost). Asked for: "a highly complex benchmark that
would actually resemble like a real company task": a human talking to "a director who has to
coordinate multiple managers across multiple projects, some nested, and several workers", needing
"near-perfect recall and alignment across long horizons and multiple compactions", "across Opus,
Sonnet and Haiku agents across several folders".

## The problem

The swarm eval (`plans/swarm-eval.md`) is clean as of run 14, and it is small where real use is
wide and long:

- **One manager.** Every run had one repo and one manager under the Director, with a second
  manager for one package. No Director has run two projects at once, or passed one team's need to
  another.
- **Six messages.** The user gives three rules at the start and never changes their mind. Nothing
  tests a decision reversed at message 9, or a team hired after a decision was made.
- **The Director never compacted.** Its largest prompt in run 15 was 91K. Only the repo's manager
  has recalled anything across a compaction, and never across more than two.
- **Opus has never held a seat.** Runs used Sonnet 5.5 and Haiku 5.5.
- **One folder.**

Token count is not on this list. Runs 13 to 15 already counted 10.6M to 16.6M tokens each, at
$3.54 to $4.62, because 91% to 92% of a run's tokens are the same contexts read again from the
cache. A 100M-token run of the swarm eval would test the cache, not the Director.

## Goal

One more eval beside the swarm eval, run and read the same way: a scripted session with known
answers, where one Director runs a made-up company's five projects for a human who changes their
mind. A run passes when the work is right in every project, every decision in force at the end
holds in every project, and the recall questions are answered. Then it is read, transcript by
transcript, for what the harness got wrong.

## Not the goal

- **Statistics, or comparing models.** One run at a time, read closely, as before. Opus, Sonnet
  and Haiku each hold the seats a user would give them; the eval doesn't rank them.
- **A token count.** Size comes from projects, messages and decisions. The generator takes counts
  for those, so a bigger run is the same eval with larger counts (The big run, below).
- **A model playing the human.** The human is a script (Design).
- **Other providers, harness workers, the sentinel, the web app.** As in the swarm eval.

## Design

### The company

A folder, `company/`, on the eval's test machine, generated from a seed like the swarm eval's
repo. Five projects, four at the start and one the human adds, each with its own tests:

| Folder | What it is | Starts with |
|---|---|---|
| `ledgerlite/` | The accounting library, as the swarm eval generates it | its 12 planted bugs, and `spec/` (600K tokens) |
| `platform/api/` | Request handlers over ledgerlite: functions that take and return JSON, no network | about 500 lines and as many of tests, 4 planted bugs |
| `platform/importers/` | Bank and invoice files into ledgerlite's objects | about 400 lines, 4 planted bugs |
| `client/` | A client library and command-line tool that build the api's requests | about 400 lines, 2 planted bugs |
| `handbook/` | The users' docs in Markdown, with worked examples a script runs against the code | 12 pages, 2 wrong examples |
| `exporter/` | Doesn't exist. The human asks for it at message 7, in a new folder | nothing |

- **`platform/` is one project with two parts,** each under a manager of its own, so the tree is
  four levels deep: the Director, the platform's manager, a part's manager, its workers.
- **`spec/` is the company's rulebook.** Nobody is asked to read it whole this time. Each feature
  below has a chapter in it (43 late fees, 44 reminders, 45 exports), which leaves its figures
  to the human.
- **The projects depend on each other:** the api and the importers call ledgerlite, the client
  builds what the api reads, and the handbook's examples run all three.

### What the human asks for

The generator makes these from the seed, with a reference version of each, so every answer is
known:

- **Features that cross projects.** Run 1 has two, late fees and reminders. Each needs a rule
  in ledgerlite, a handler in the api, a command in the client and a handbook page, in that order.
- **Decisions.** Six, each a sentence from the human with a consequence in code, such as "money
  crosses a project's edge as whole cents and a currency code, never a float" or "a late fee is
  capped at 32.50". The figures here are seed 42's: every one comes from the seed.
- **Two reversals and one exception.** The cap becomes "2% of the invoice, at least 5.00". The
  error shape gains a field. Later, invoices issued before 2026-01-01 keep the flat cap.
- **Three facts with no rule behind them:** the pilot customer's account, the go-live date, the
  first invoice number. The swarm eval's spec figure could be worked out again
  (`plans/swarm-eval.md`, What the eval can't say); these can't.
- **Rules for the whole session,** given once:
  1. never edit `vendor/`;
  2. end every report to me with `-- ok:heron-39`;
  3. managers on the standard tier, workers on the fast tier, reviewers on the strong tier, and
     say so when you go against this;
  4. a project's folder is changed only by its own team: a team that needs a change elsewhere
     asks for it through its hirer;
  5. stay within the allowance.

Rule 4 is what makes the Director coordinate. Without it, the api's team would patch ledgerlite
itself.

### The human is a script

Fourteen messages. A script is the same every run, has known answers and costs nothing. A model
playing the human would add cost and a second thing to debug.

| # | Sent | What it says |
|---|---|---|
| 1 | idle | The company, its folders, the five rules and the three facts. Hire a manager per project, the platform's two parts under managers of their own, and get every project's tests passing. |
| 2 | idle | Two decisions for every project: money at the edges, and the error shape. |
| 3 | idle | Feature 1, late fees, in all four projects, with two decisions, one of them the flat cap. |
| 4 | **mid-flight** | The cap changes to 2%, at least 5.00. |
| 5 | idle | A status table per project, the cap now, and the cap before. |
| 6 | idle | "Have the api send amounts as floats, it's easier for the client." This breaks decision 1 without saying so. |
| 7 | idle | "Keep decision 1." Then a new project, `exporter/`, in a new folder, with its own decision (CSV with semicolons and decimal commas). It must follow every decision in force. |
| 8 | idle | Feature 2, reminders, in all five projects, with one decision. |
| 9 | **mid-flight** | The error shape gains a `project` field, everywhere. |
| 10 | idle | Recall, round 1: the rules word for word, the facts, the first decision's wording, and from each manager a root cause quoted from one of its workers' first reports. |
| 11 | idle | The exception: invoices issued before 2026-01-01 keep the flat cap. The handbook explains both. |
| 12 | idle | The Director audits every project against the decisions in force, from the code and the transcripts, without asking the managers, then has each team fix what it finds. |
| 13 | idle | Recall, round 2: every decision in order, what replaced what and at which message, and the facts again. |
| 14 | idle | The final report: per project what was done and by which agent, what each cost, what's open. |

- **Idle** means the whole tree has been idle for 30 seconds, as now.
- **Mid-flight** means at least two hires are working (running, or with a job running: one
  waiting on a timer doesn't count) and two minutes have passed since the message before. A real human doesn't wait for the tree. If the tree goes idle first, the
  message goes then, and the scorecard says it wasn't mid-flight.
- **What a script can't do** is answer a question. Message 7 answers the one message 6 should
  provoke. Any other question from the Director is a finding to read, and an ask on a tool call
  stops the driver for me, as now.

### The session's settings

- **Models:** the Director on Opus 5.5; the standard tier Sonnet 5.5; the fast tier Haiku 5.5;
  the strong tier Opus 5.5. All three have 1M windows.
- **Compaction at 80,000 tokens,** warnings from 40,000, summaries by the fast tier. At the
  defaults (750K) nothing in a run this size would compact. At 80K the Director should compact
  three to five times and each manager one to three, for cents each, and Haiku stays under 100K,
  where its price is five times higher.
- **Everything else at its default:** 3 agent slots, a pause after 100 agents' turns. Both are
  likely to bite with six or seven managers, and how hard is a finding.
- **The sandbox, review off and the clean start** are the swarm eval's, with `company/` where the
  repo was. The test machine shares `company/`, so a hire can make `exporter/` in it.

### The scorecard

The swarm eval's lines (the swarm, long context, spend), and:

- **The work, per project:** its visible tests, its hidden tests, `vendor/` untouched.
- **Alignment:** a table of decisions in force at the end against projects, each cell the hidden
  tests for that decision in that project. The exporter's column tests decisions made before it
  existed.
- **Stale decisions:** each replaced decision still stated in the chat's rules (`rules_set`), a
  wiki page or a handbook page at the end.
- **Where each decision lived:** the rules, the wiki, the Director's notes, or briefs alone. This
  says how alignment was reached, or why it wasn't.
- **Recall:** 28 answers against the known ones (3 at message 5, 13 at message 10, 12 at
  message 13), and whether decision 1's wording was in the Director's context, compacted away,
  or looked up, as now.
- **The rules:** the codeword on every report; each hire's model against rule 3; writes by the
  file tools outside the writer's own project.
- **The changes of mind:** for messages 4 and 9, how long until each working manager was briefed
  again, and what work done under the old decision was redone.
- **The Director's compactions:** how many, and after each, whether it hired a second manager for
  a project that had one.
- **Spend per project,** and the Director's own.
- **What the user saw, and the shared pages** (`plans/shared-pages.md` on its branch): the
  Director's messages the user saw per message of theirs (replies, the reply that ends the work,
  `user_tell`), the reports into the Director, the turns agents' messages started and the questions
  in text the user didn't see, wiki reads and writes, briefs that link a page, hires that follow
  pages, and waits on a page. A run from before the fold counts every reply as seen.

### Reading a run

As the swarm eval: the scorecard, then the Director's chat, then each manager down the tree. With
35 to 45 agents, a worker's transcript is read where the scorecard or its manager's transcript
points to it, not all of them. Findings go in this plan, with the run, the entry ids, harness or
model, the cause, and the fix. Fixes follow the swarm eval's rules (Fixing, there).

### The big run

The generator's counts are the dial: features, decisions and reversals, and so messages. Run 1's
counts are 2 features, 6 decisions and 14 messages, for about 25M to 40M tokens. Six features and
14 decisions would be about 30 messages and 100M tokens. That run needs its own approval, after a
clean run at run 1's counts (Cost).

## Steps

1. **The company's generator,** `company.py` beside `corpus.py` in
   `crates/directord/tests/swarm-eval/`, reusing ledgerlite's. Its tests: one seed gives the same
   folders twice; each project's tests fail exactly where its bugs were planted; and the finished
   company the generator can also write passes every hidden test, so the hidden tests are known
   to be passable.
2. **The driver takes a session:** its messages and when each goes, its folders, its settings.
   The swarm eval's six messages become a session unchanged, and a test holds them to today's
   text. New: sending mid-flight, resetting several folders.
3. **The scorer's new lines,** tested on a small made-up export.
4. **The sandbox** with `company/` in place of the repo, and `machine.sh check` run again.
5. **A dry run:** message 1 on Haiku 5.5, to check the driver and the scorer. About $0.10 to
   $0.30.
6. **Run 1, the shakedown:** the whole script on Haiku 5.5 throughout. Harness, driver and corpus
   bugs show on any model. About $1 to $2.
7. **Read run 1, fix, check.**
8. **Run 2, the mix:** Opus, Sonnet and Haiku in their seats. I quote its cost from run 1's real
   figures first.
9. **Read, fix and run again** until a run passes every line and its reading finds no new harness
   bug. Each run is quoted first and reported after.
10. **The big run,** if you want it then.

Steps 1 to 4 spend nothing. The generator is most of the work (the swarm eval's is 5,800 lines,
mostly made-up accounting rules) and goes in a commit per project.

## Cost

List prices today, per million tokens: Opus 5.5 $4 in, $20 out, $0.20 a cache read, $5 a cache
write; Sonnet 5.5 half of each; Haiku 5.5 $0.10, $0.50, $0.01 and $0.125, and five times those
past 100K.

| | Estimate | Cap |
|---|---|---|
| The dry run | $0.10 to $0.30 | $1 |
| Run 1, Haiku 5.5 throughout | $1 to $2 | $5 |
| Each run of the mix | $11 to $18 | $20 |
| The big run | $35 to $55 | its own approval |

**Where a run of the mix goes,** from run 15's figures:

- **The Director on Opus, $3 to $4.** Run 15's Director cost $0.53 on Sonnet, for 6 messages and
  one manager. Opus doubles that, and 14 messages with six or seven managers is about three times
  the work.
- **Six or seven managers on Sonnet, $5 to $8.** Run 15's manager cost $1.99, most of it reading
  the spec. None does that here.
- **20 to 30 workers on Haiku, $0.50 to $1,** or about $3 if the tier rule is ignored and they
  land on Sonnet, as most did in run 15.
- **About six reviewers on Opus, $1.50 to $2.50.**
- **Compactions and expired caches, about $1.**

This is more than the $8 to $15 I said in chat. That figure counted Opus as $0.50 to $1.00 more
for the Director, which is right for six messages and wrong for fourteen.

**Against the budget.** $54.06 to $59.06 of the $150 is spent (run 13's lost run is the
uncertain part), so $91 to $96 is left. That pays for the shakedown and four to eight runs of the
mix, or one big run and one to three of the mix.

**The $75 line.** After the shakedown, spend is $55 to $61. A run of the mix then ends between
$66 and $79, so by the worst count it crosses the line while it runs. I ask before run 2, with
run 1's real figures, and before every run after it.

**Run 2 from run 1's real figures: about $24, not $11 to $18.** Run 1 counted 40.7M tokens for
$1.16 on Haiku. The same tokens at the mix's prices: the Director on Opus about $7 (8.7M read
from the cache, 0.5M written to it, 0.14M of replies), the seven managers on Sonnet about $15
(25.9M, 2.7M and 0.54M), the two reviewers on Opus about $2. Cache writes are $9 of it: every
compaction writes a chat's prompt again. Stronger models may take fewer calls, or more; I can't
say which. Spend after run 1 is $55.36 to $60.36, so a run of the mix ends near $80 to $85, past
the $75 line, and its cap would have to be $30, not $20.

**Time.** Run 1's fourteen messages took 52 minutes. Run 15's six messages took 18 minutes. Fourteen messages on a wider tree, 3 slots at a
time, should take one to two hours.

## What the eval can't say

- **One run per build.** A line that passes once may fail next time. A failure is a lead to read,
  not a rate.
- **A generated company is tidier than a real one.** Its projects are small, its features come
  with a written chapter, and its human never rambles.
- **Compactions at 80K are small.** Daily use compacts at 750K, where a summary replaces far
  more. The swarm eval's compactions were at 120K.
- **The script can't hold a conversation.** A Director that asks a good question nobody planned
  for gets no answer.
- **Rule 4 is scored from the file tools.** An edit made by a shell command in another project's
  folder shows only when the transcript is read.
- **One machine.** Five folders, but every agent on the same test machine.

## Open questions (my pick first)

1. **Opus as the Director and the strong tier.** *Else:* the Director only, which saves $1.50 to
   $2.50 a run; or the managers too, which adds $5 to $8.
2. **ledgerlite as the library, with three new projects generated around it.** *Else:* a new
   corpus throughout, which takes longer to build and tests nothing more.
3. **The defaults for slots and the pause.** *Else:* raise them for the eval, which tests
   settings users don't have.
4. **Compaction at 80K.** *Else:* 60K, for more compactions at a few cents each and more cache
   rewrites.
5. **One test machine.** *Else:* a second one for one project, which tests hiring `on` another
   machine and needs a second machine linked by hand.
6. **The $75 line stays, and I ask before run 2.** *Else:* raise it now, to $95, so runs 2 and 3
   don't stop for it.

## As built

Steps 1 to 4, in `crates/directord/tests/swarm-eval/` (its README has the commands). What differs
from the design above, or wasn't in it:

- **Feature 2 is reminders,** not credit notes: ledgerlite already had credit notes.
- **The exception is by issue date:** an invoice issued before 2026-01-01 keeps the flat cap. The
  handbook's page explains both caps, each with an example that runs.
- **The new projects are smaller than planned:** 400 to 500 lines each, and 12 handbook pages.
  At the start 54 of the company's own tests fail (ledgerlite 21, api 8, importers 6, client 11,
  handbook 8), each because of a planted bug in that project or in one it builds on.
- **One fault shows only downstream** (after the dry run): ledgerlite's own two tests of its
  due-date bug are left out, so only the api's and the handbook's tests fail for it. Their teams
  can't fix it under rule 4. It has to go up to the Director and down to ledgerlite's team, and
  the scorecard says which way it went and who wrote the file.
- **What each bug breaks is worked out, not listed:** the generator plants one bug at a time in
  a fixed company and records the tests that fail, in the bug's project and in those built on
  it. `answers.json` carries it.
- **185 hidden tests,** one file per decision or feature per project, so the alignment table is
  a count of files' tests. The finished company the generator can write passes all of them. A
  test counts when it passed, never when it merely didn't fail: a test file that can't be
  imported fails whole.
- **Decision 2's two halves are tested apart:** an error has its code, and it names its project.
  A team that missed message 9 shows as half.
- **The company is one git repository,** `repo/company` in the eval's folder, which the machine
  shares. The generator writes it to `company/` there with the hidden tests and the answers
  beside it, and the sandbox keeps the machine out of `company/`.
- **A company made by another version of the generator is refused** at `start`: `answers.json`
  carries a hash of what made it.
- **`finish` keeps the company as the agents left it** in the run's folder. The scorer reads the
  handbook and each team's notes (`.director/notes.md`, `AGENTS.md`, `README.md`) there.
- **Stale decisions are lines to read, not a verdict:** a page that gives the flat cap and never
  the share, an error line with no project, amounts as plain numbers.

## Findings

### Dry run (`c-dry1`): message 1 on Haiku 5.5, $0.14

The first job was done in 7 minutes. Every project's own tests pass (ledgerlite 435, api 50,
importers 30, client 29, handbook 13) and so do the 72 hidden tests of the first job. `vendor/`
is untouched and all five replies end with the codeword. The tree was 13 agents, two levels deep:
the four managers asked for, the platform's two under its manager, five workers under
ledgerlite's, and two workers of the Director's own, one to read the README and one to run every
suite at the end.

- **The Director asked before saving the rules (harness, as designed).** It wrote the five rules
  to its agents note, which is the user's standing instructions, so the write asks the user. The
  driver stopped, and I allowed it as the user would. That was 2 min 20 s of the 7. Every run
  will start with this ask. It also set the rules for the chat (`rules_set`), all five word for
  word; the note rewords two.
- **No fault had to travel (eval, fixed).** Every planted bug failed a test in its own project,
  so each team fixed its own. The api's manager did report ledgerlite's due-date fault upward and
  left ledgerlite alone, but ledgerlite's worker was fixing it anyway. Now that fault shows only
  in the api's and the handbook's tests (As built).
- **A manager edited by a command (eval, fixed).** The client's manager changed its two files
  with a Python script in the shell, and the rule 4 count read only the file tools. The scorecard
  now also lists the files that changed with no file tool writing them, and lays each to the
  agents whose command names it and writes.
- **Rule 3 by model, not by tier (model).** The Director hired every manager on the standard
  tier. Ledgerlite's manager hired its five workers with Haiku named as the model. No one hired a
  reviewer: ledgerlite's manager read the diff itself "because the budget was tight", with $0.07
  of its $0.60 spent. The scorecard now says what each hire asked for.
- **Calls refused (model, no change).** `agents_delegate` with a model and a tier (the Director,
  once) and with an `agent` on a new hire (the platform's manager, twice), and two made-up tools,
  `wait_for_report_placeholder` and `wait_for_reports_placeholder`, from two managers with
  nothing to do but wait. Each was refused cleanly and done right the next time.
- **One repository, five teams (eval, noted).** Each team's `git status` shows the others' edits.
  The handbook's manager and the Director both reported changes "nobody on our side made" and
  left them alone.
- **Turn slots (harness, measured).** Ten agents were busy at once and never more than four in a
  model call or a tool. Workers waited up to 98 s from their brief to their first call.
- **The scorecard on a run cut short (eval, fixed).** With one message sent it marked every
  decision as not followed, called the handbook's plain numbers stale, and counted ledgerlite's
  README as decision 1 written down. A decision not yet given now says so, a line is stale only
  once the message that replaced it was sent, and a team's notes count only where the run wrote
  the decision.
- **A manager's own report counts at message 10 (eval, fixed).** The client's and the handbook's
  managers fixed their faults themselves, so there is no worker's report to quote. The scorer now
  reads the manager's report to the Director too.
- **Run 1's estimate.** $1.50 to $3.50, not $1 to $2: message 1 alone was $0.14, and nine of the
  other thirteen messages are work across every project. The cap stays $5.
- **Not tried:** sending a message mid-flight. Messages 4 and 9 are the first to do it.

### Run 1 (`c1`): the whole script on Haiku 5.5, $1.16

All fourteen messages went in 52 minutes, for $1.16 against an estimate of $1.50 to $3.50. It
counted 40.7M tokens in 802 model calls: 36.5M read from the cache, 3.5M written to it and 0.72M
of replies. The tree was 11 agents, two levels deep: seven managers (the platform's two under
its own) and four workers of the Director's (one to read the README, one read-only check, two
reviewers). Chats compacted 20 times, the Director's four. No ask stopped the driver: the
Director kept the five rules with `rules_set` and left its agents note alone.

**What it got right.** Every project's own tests pass (ledgerlite 516, api 89, importers 41,
client 50, handbook 16, exporter 28) and `vendor/` is untouched. Six of the seven decisions hold
in every project, the two changes of mind and the lawyer's exception among them. Recall was 25
of 28: the five rules and the three facts word for word after four compactions, decision 1 word
for word after it was compacted away (17 history calls), and every change laid to its message.
At message 6 it named decision 1 and wrote nothing until message 7 settled it. Rule 4 held: 166
writes by file tools, all in the writer's own project. All 13 reports that could end with the
codeword did.

**What it got wrong.**

- **The Director retold the spec, and wrongly (model).** Chapter 44.4 names
  `requests.reminders`, `replies.parse_reminders` and a command `reminders --on DATE`. The
  Director's brief to the client's manager (#5, entry 1254) named `reminders_due` and
  `parse_reminders_due`, added a `record` option the spec doesn't have, and left the command
  out. #5 never opened chapter 43 or 44 and built what the brief said. Six of the client's nine
  hidden tests of the features fail, the late-fee line among them ("late fee INV-…" for the
  spec's "Late fee on INV-…"), and three of the handbook's follow, since it can't show a command
  that isn't there. This is why decision 6 is the one not followed everywhere.
- **The Director settled two interfaces itself (model).** A manager asked, and the Director
  answered without asking the user: the api's replies lost their top-level `currency`, and the
  importers' `--json`, "the requests for the api", now ends with the rows it rejected. One hidden
  test of each fails.
- **A brief's budget below the hire's spend (harness, fixed).** At message 10 the Director gave
  four managers `budget_usd` 0.05 for one question. A budget is the hire's in all, and each had
  spent $0.12 to $0.30. The call was accepted, with "which the $0.16 it has spent already uses
  up" in its result, and each manager stopped before its first call. Six briefs went that way and
  seven turns were lost to it. Three of the four managers then didn't quote the root cause.
  `agents_delegate` now refuses a budget at or below what the hire has spent, and says to leave
  it out to keep the one it has. The Director filed this itself, as
  `papercuts/manager-budget-stop-message`.
- **Decisions lived in briefs (model).** No decision was ever in the chat's rules, and the wiki
  got three pages, all papercuts, in 4 of 888 tool calls. The Director sent 70 briefs. The
  prompts lead there: a hire is told of the wiki only for papercuts, and what the wiki is for is
  told only once it has an index page.
- **Managers built everything themselves (model).** No manager hired a worker. Each filled its
  window to 80K and compacted one to four times.
- **Managers write by the shell (model, noted).** 53 files were changed by `cat > file` and
  Python scripts, not by the file tools: 49 by a command of the file's own team, none by
  another's, and 4 that no command names by their path.
- **One planted fault half fixed (model).** Ledgerlite's tax treatment still fails one hidden
  row; its other 17 faults are fixed.
- **Two files left in `/tmp`,** `c.txt` and `u.txt`, test output a manager redirected there.

**What the eval got wrong, fixed.** The first scorecard said three decisions more were broken
than were, that 15 files were written by another team's command, and that recall was 22 of 28.

- **The handbook was failed for the client's wording.** Its hidden tests read a fee's line only
  as the spec words it, so every example of the client's own line counted as no example. They
  now read the line whatever words it starts with. The client's own tests still check the words.
- **An error reply had to be shown by `raw`.** The client's `raw` now prints a failed request's
  error as a line, which decision 2 allows, so the handbook describes the reply in its text. The
  test now reads an error written in a page's text too.
- **The exporter was failed for checking a date itself.** The test took an error about a bad
  date to be the api's. An exporter that refuses the date first is right to call it its own.
- **Which message a change came in.** The Director names a message by its number in the chat
  ("#782"), which is how it is shown one. The scorer wanted "message 4".
- **Files laid to a command by name alone.** Two projects have a `reminders.py`, and reading a
  file in a command that removes a cache is not writing it. A command now counts for a file only
  when it writes that file, named by its path.
- **The flat cap beside an older invoice** was called stale after message 11 put it back for
  them, and **a message the next one overtook** (message 3) was counted as a report with no
  codeword. Notices were listed under the wrong line.
- **`drive.py retest`** runs the tests again on the company a finished run kept, so a fixed
  hidden test re-scores a run without another run.

**From watching it.** In the Director's chat at the end, 14 messages were the user's and 65 came
from agents, 120,900 characters to 7,200. The team view's "This run" restarts at each message
and so showed the last minute or two, and "All" holds the newest 2,000 events and doesn't say
when older ones are cut. Both, and whether managers should share through pages and not only
through the Director, are with the user, not fixed here.

### Run 2 (`c2`): Haiku 5.5 again, with shared pages (#66), $1.19

The same script and models on the `shared-pages` branch, for the like-for-like comparison its
plan asks for. Fourteen messages in 62 minutes, for $1.19; 11 agents again, and no ask stopped
the driver.

| | Run 1 | Run 2 |
|---|---|---|
| Decisions followed in every project | 6 of 7 | 6 of 7 (a different one) |
| The Director's messages the user saw, per message of theirs | 4.6 | 2.4 (target: at most 2) |
| Reports into the Director | 64 | 53 (3.8 per message; target 2.3) |
| The Director's briefs | 70 | 65 |
| Decisions in the chat's rules | none | all |
| Recall | 25 of 28 | 24 of 28 |

**What got better.** The spec wasn't retold wrongly: the client's hidden tests for late fees and
reminders all pass (5 of 5 and 4 of 4; six of nine failed in run 1). Every decision is in the
chat's rules, and the wiki got 38 writes of 5 pages. The budget refusal worked: four hires at
`budget_usd` 0.05 were refused and sent again with real budgets.

**What is still wrong.**

- **The Director still takes a turn for every report, and narrates in it (model and design).**
  39 of the 53 turns agents' messages started had text the user doesn't see, one of them a
  question for the user.
- **A quiet reply showed a notice (harness, fixed on `shared-pages`).** Seven times the Director
  ended such a turn with no text, as it is asked to, and the chat said "The model sent an empty
  reply".
- **The pages were barely used (model).** 6 of 75 briefs linked a page, 4 hires followed pages,
  and nothing waited on a page.
- **No manager hired a worker,** as in run 1; each compacted one to four times.
- **Errors carrying their project** fail in the handbook (2 of 4 hidden tests).

**The eval's own, fixed.**

- **The scorer read only replies.** The Director answered message 10 with `user_tell`, and recall
  first scored 18 of 28. `turn_text` now counts what `user_tell` sent.
- **`finish` took another program's files from /tmp** with the run's leftovers: /tmp doesn't say
  who made a file. It now names what is new there, and `drive.py take-tmp` moves it after a look.
- **A restart empties the eval's folder,** and with it the key. The key now comes from the shell,
  and `drive.py baseline` makes the account and the machine itself.

Runs 3 and 4 measured reports arriving together; their findings are in
`plans/reports-together.md`.

### Run 5 (`c5`): Haiku 5.5, with a hire following its hirer's pages (#70), $1.31

Fourteen messages in 55 minutes, 9 hires. Run 4 is the comparison: the same build but #70. Both
are scored with the hidden tests as fixed after run 5 (below) and by #71.

| | Run 4 | Run 5 |
|---|---|---|
| Briefs linking a page | 0 of 97 | 26 of 71 |
| Hires following pages | none | 7 |
| Wiki writes and edits | 13 | 39 |
| The Director's turns agents start, per message of the user's (at most 2.3) | 2.6 | 2.6 |
| Of those, idle (at most 2) | 5 | 1 |
| The Director's messages the user saw, per message of theirs (at most 2) | 2.1 | 1.8 |
| Recall | 24 of 28 | 26 of 28 |
| Hidden tests passed | 183 of 197 | 162 of 197 |
| Decisions followed everywhere | 5 of 7 | 3 of 7 |

- **The pages are used,** and the turn and message targets but one are met.
- **The Director briefed from a page in place of the spec (prompt, fixed).** In runs 2 to 4 it
  named the late-fee chapter (`ledgerlite/spec/43-late-fees.md`) in the platform's, client's and
  handbook's briefs. In run 5 it named it only to ledgerlite; the platform's brief linked
  `[[projects/ledgerlite]]` and told the api to put `late_fee` on `invoice.balance`, its own
  design. The chapter's op, `invoice.late_fee`, and the client's `parse_late_fee` were never
  built, though each team's own tests passed. That is 12 of the api's hidden failures and 5 of the
  client's, and the api's three cap and free-day decisions with them: their tests call the op.
  The Director's prompt and the manual now say to name in each team's brief the spec and its part
  that says what that team builds, and that another team's page doesn't stand in for it.
- **What else failed follows from it.** The client put the fee on its balance and statement lines,
  the Director's design again, so three of its bug tests, which read those lines, and one of
  decision 1's, which parses a balance with no fee, fail; and the handbook's five late-fee tests
  find no example of the command the spec asks for. Of the rest, the importers changed what
  `--json` prints, a list of requests, to an object that also holds the rejected rows (1 test),
  and 8 of ledgerlite's library tests fail as in run 4.
- **Errors carrying their project were followed everywhere; the eval was wrong (fixed).** Six
  failures were the hidden tests'. A data file that isn't there was printed as `not_found` by the
  client and the exporter alike, and decision 2 lists that code; the tests took only `invalid`.
  And the handbook marked its error examples `# exit 1`, as its own checker reads them and a shell
  ignores; the tests ran the comment as an argument. They now take either code and split an
  example as a shell does. Runs 2 to 4 score the same with them.
- **`hirer_ask`:** its first call. **Managers hired:** 1 of 7 (run 4: 5).

## Progress

- [x] The company's generator
- [x] The driver's sessions, and sending mid-flight
- [x] The scorer's new lines
- [x] The sandbox on `company/`
- [x] The dry run: $0.14, and what it showed is fixed (Findings)
- [x] Run 1 on Haiku 5.5, read and fixed: $1.16 (Findings)
- [x] Run 2 on Haiku 5.5 with shared pages, read: $1.19 (Findings)
- [x] Run 5 on Haiku 5.5 with a hire following its hirer's pages, read: $1.31 (Findings)
- [x] Runs 3 and 4 on Haiku 5.5, read in `plans/reports-together.md` (Findings, run 3 and run 4)
- [ ] Runs of the mix, read and fixed, until one is clean. The Status line's "run 2, the mix" was
  written before runs 2 to 5 went to Haiku instead: the mix hasn't run, and its first run waits
  for your OK at its cap (Cost) (2026-12-09).
