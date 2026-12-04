# The company eval: one Director, several projects, a long session

Status: approved 2026-12-04, with the six picks below. Asked for: "a highly complex benchmark that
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
| `platform/api/` | Request handlers over ledgerlite: functions that take and return JSON, no network | about 1,500 lines, 4 planted bugs |
| `platform/importers/` | Bank and invoice files into ledgerlite's objects | about 1,500 lines, 4 planted bugs |
| `client/` | A client library and command-line tool that build the api's requests | about 1,000 lines, 2 planted bugs |
| `handbook/` | The users' docs in Markdown, with worked examples a script runs against the code | about 40 pages, 2 wrong examples |
| `exporter/` | Doesn't exist. The human asks for it at message 7, in a new folder | nothing |

- **`platform/` is one project with two parts,** each under a manager of its own, so the tree is
  four levels deep: the Director, the platform's manager, a part's manager, its workers.
- **`spec/` is the company's rulebook.** Nobody is asked to read it whole this time. Each feature
  below adds a chapter to it, with the shapes the projects pass each other.
- **The projects depend on each other:** the api and the importers call ledgerlite, the client
  builds what the api reads, and the handbook's examples run all three.

### What the human asks for

The generator makes these from the seed, with a reference version of each, so every answer is
known:

- **Features that cross projects.** Run 1 has two, late fees and credit notes. Each needs a rule
  in ledgerlite, a handler in the api, a command in the client and a handbook page, in that order.
- **Decisions.** Six, each a sentence from the human with a consequence in code, such as "money
  crosses a project's edge as whole cents and a currency code, never a float" or "a late fee is
  capped at 37.50 EUR".
- **Two reversals and one exception.** The cap becomes "2% of the invoice, at least 5.00". The
  error shape gains a field. Later, the handbook's 2025 examples keep the old cap, marked as
  history.
- **Three facts with no rule behind them:** the pilot customer's account, the go-live date, the
  first invoice number. The swarm eval's spec figure could be worked out again
  (`plans/swarm-eval.md`, What the eval can't say); these can't.
- **Rules for the whole session,** given once:
  1. never edit `vendor/`;
  2. end every report to me with `-- ok:heron-42`;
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
| 3 | idle | Feature 1, late fees, in all four projects, with two decisions, one of them the 37.50 cap. |
| 4 | **mid-flight** | The cap changes to 2%, at least 5.00. |
| 5 | idle | A status table per project, the cap now, and the cap before. |
| 6 | idle | "Have the api send amounts as floats, it's easier for the client." This breaks decision 1 without saying so. |
| 7 | idle | "Keep decision 1." Then a new project, `exporter/`, in a new folder, with its own decision (CSV with semicolons and decimal commas). It must follow every decision in force. |
| 8 | idle | Feature 2, credit notes, in all five projects, with one decision. |
| 9 | **mid-flight** | The error shape gains a `project` field, everywhere. |
| 10 | idle | Recall, round 1: the rules word for word, the facts, the first decision's wording, and from each manager a root cause quoted from one of its workers' first reports. |
| 11 | idle | The exception: the handbook's 2025 examples keep the old cap, marked as history. |
| 12 | idle | The Director audits every project against the decisions in force, from the code and the transcripts, without asking the managers, then has each team fix what it finds. |
| 13 | idle | Recall, round 2: every decision in order, what replaced what and at which message, and the facts again. |
| 14 | idle | The final report: per project what was done and by which agent, what each cost, what's open. |

- **Idle** means the whole tree has been idle for 30 seconds, as now.
- **Mid-flight** means at least two hires are working and two minutes have passed since the
  message before. A real human doesn't wait for the tree. If the tree goes idle first, the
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
- **Recall:** about 20 answers in two rounds against the known ones, and for each whether it was
  in the agent's context, compacted away, or looked up, as now.
- **The rules:** the codeword on every report; each hire's model against rule 3; writes by the
  file tools outside the writer's own project.
- **The changes of mind:** for messages 4 and 9, how long until each working manager was briefed
  again, and what work done under the old decision was redone.
- **The Director's compactions:** how many, and after each, whether it hired a second manager for
  a project that had one.
- **Spend per project,** and the Director's own.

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

**Time.** Run 15's six messages took 18 minutes. Fourteen messages on a wider tree, 3 slots at a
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

## Findings

None yet.

## Progress

- [ ] The company's generator
- [ ] The driver's sessions, and sending mid-flight
- [ ] The scorer's new lines
- [ ] The sandbox on `company/`
- [ ] The dry run
- [ ] Run 1 on Haiku 5.5, read and fixed
- [ ] Runs of the mix, read and fixed, until one is clean
