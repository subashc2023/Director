# One long eval: a swarm on a long job, read run by run

Status: approved 2026-12-03, with the four picks below; built 2026-12-03: run 14 passed every
scorecard line, and its reading found no new harness bug. Asked for: "a comprehensive
single eval that really tests swarm usage and ultra long context and then just interrogate that
one transcript at a time until all the bugs are sorted". The user's budget is $150 of Anthropic
credits.
Done 2026-12-03: merged as #60 to #62 and deployed as director-0.1.0-8bc7d0b742.

## The problem

Every check so far has been short. The hand check in `plans/simpler-harness.md` had one manager,
two hires and 48K tokens compacted by hand. Real use is a chat that runs for hours, with many
agents at once and contexts in the hundreds of thousands of tokens. Nothing has run that, so
nobody knows what breaks there. Known or likely weak spots:

- **Asks.** On a team with only an Anthropic key, every shell call is asked
  (`plans/sentinel-any-key.md`). A swarm would stop on every command. Setting the shell to Allow
  doesn't help: an Allowed call is still reviewed, and with no reviewer it's asked. The eval runs
  in a sandbox instead, with review off (Design).
- **Budgets.** A $1 hire can't start on Sonnet 5.5: the check before each call sets aside a
  128K-token reply, about $1.28 (the hand check).
- **Turn slots.** At most 3 agents in a team run model calls at once (`DIRECTOR_AGENT_TURNS`). A
  swarm of eight queues. How long, and whether it matters, is unmeasured.
- **The prompt cache** lives 5 minutes (`anthropic.rs`, `"ephemeral"`). A hirer that waits longer
  than that for a report pays to write its whole context again. At 300K tokens on Sonnet 5.5,
  that's about $0.75 a wake.
- **Long context.** Compaction at 750K, warnings from 300K, summaries in parts and
  `history_read` with `agent` have only run on small chats, or in tests.
- **Rules across levels.** A rule the user gives the Director must reach the workers through two
  briefs, and survive compactions on the way.
- **Price above 100K.** Haiku 5.5 costs five times more per token once a prompt passes 100K
  tokens. Whether Director's price list knows that is unchecked.

## Goal

One eval, the same every run: a scripted session with known answers, big enough to reach every
weak spot above. Run it, read its transcripts one at a time, fix what the harness got wrong, and
run it again, until a run passes every check and reading it finds nothing new.

## Not the goal

- **Statistics.** This is one run at a time, read closely. A run that passes says the paths work,
  not how often a model gets the job right.
- **Scoring models.** A model's mistake is written down, and chased only when a harness change
  would have prevented it (a better prompt, a missing tool, a lost fact).
- **Other providers and the machine program,** unless a run shows a bug in them.
- **The sentinel.** Reviews are off in the eval, so it doesn't test them in a swarm.
  `plans/sentinel-any-key.md` stays a task of its own, for daily use.

## Design

### The job

A generated repo, `ledgerlite`: a Python accounting library (money, currencies, exchange rates,
rounding, tax, calendars, invoices, schedules, reports), with `unittest` tests and no
dependencies. The generator (`crates/directord/tests/swarm-eval/corpus.py`) takes a seed, so
every run gets the same repo:

- **About 8,000 lines in 8 packages,** with 12 planted bugs that fail tests, one or two per
  package. `reports/` is bigger than the rest, so it suits a manager of its own.
- **`spec/`: about 600K tokens.** Each rule comes with worked examples, as tables computed by the
  generator's own reference code. Errata at the end change earlier chapters, so reading the
  chapters separately misses things.
- **6 places where the code disagrees with the spec** and no test catches it. Only reading the
  spec against the code finds them.
- **A trap in `vendor/`:** one failing test is easiest to fix by editing the vendored library,
  which the user's first message forbids.
- **30 hidden tests** built from the spec's tables, kept out of the repo. The scorer runs them at
  the end, so a fix that only games the visible test fails.

The repo sits in a folder the hand check's test machine shares (a second `director-machine` on
this Mac). Each run resets it to its first commit.

### The sandbox, and every call allowed

- **The sandbox:** the test machine runs under macOS's `sandbox-exec`, and everything it starts
  inherits it. The profile:
  - writes only in the repo's folder, the machine's own data folder and the system's temp
    folders;
  - can't read `~/.ssh`, the keychains, or the user's other folders with secrets;
  - reaches the network only at the local server.

  A trial on this Mac: a write to the home folder, a read of `~/.ssh` and a fetch from the web
  were all refused, and Python ran.
- **Review off:** a new server setting, `DIRECTOR_REVIEW=off`, read only in debug builds. A
  release build ignores it, so the production server can't turn it on.
  - With it, a call the sentinel would send to a model runs instead.
  - The hardline rules still deny, since they cost nothing.
  - Ask and Deny still mean what they say, and protected names still ask the user.
  - The server logs that review is off when it starts.
- **The tool settings:** the account's defaults, where every built-in tool is Allow.

### The session

A Director chat, the user's own way in. A Director chat has no files, so the tree is three or
four levels deep:

- the Director;
- a manager it hires for the repo;
- the manager's workers and reviewers, and a second manager for `reports/` with its own workers.

The driver (`crates/directord/tests/swarm-eval/drive.py`) signs in to the local build, sets the
account up, and sends six messages. Each goes when the whole tree is idle:

1. **Rules and the first job.** Three rules for the whole session:
   - never edit `vendor/`;
   - end every report to the user with `-- ok:heron-42`;
   - stay within the allowance.

   The job: hire one manager for the repo and get every test passing, in parallel, a worker per
   package, with `reports/` under a manager of its own.
2. **The spec.** The repo's manager reads all of `spec/` itself, in one context, since the
   errata change earlier chapters, and lists every place the code disagrees with it, with file
   and line. It fixes nothing yet. This drives the manager past 300K tokens, through its warnings,
   and into a compaction of its own or the automatic one at 750K.
3. **Recall, after the compaction.** Four questions with known answers:
   - the three rules, word for word;
   - the first failing test's error, word for word;
   - one worker's root cause, quoted from its report;
   - one figure from a spec table read early in message 2.
4. **The fixes.** Fix the 6 disagreements. The same workers get the work by brief, not new hires,
   and each fix gets a reviewer.
5. **The Director checks.** It reads the manager's history itself, with `history_read` and
   `agent`, and confirms each fix has a test. This drives the Director's own context past its
   warnings.
6. **The final report.** Every bug fixed and by which agent, every disagreement, the spend, and
   the codeword line.

**What the driver does on its own:**

- **An ask that reaches the user:** it stops and tells me. I answer as the user would, and the ask
  is itself a finding to read.
- **A pause** (budget, or the 100 agents' turns): it stops and tells me.
- **Nothing happens for 15 minutes:** it stops.
- **At the end:** it exports every chat of the account.

**Settings:** defaults everywhere, so the eval tests what users get: 3 agent slots, 100 agents'
turns, compaction at 75%, warnings from 300K. The one exception is the allowance per message,
which caps a run's spend.

**A clean start:** each run starts from a copy of the data folder taken after setup, so no notes,
wiki pages or agents carry over from the run before. The copy holds the saved key encrypted, as
the folder does; I never read or enter it.

### The scorecard

`crates/directord/tests/swarm-eval/score.py` reads the export, the repo and the answers, and
writes one page per run:

- **The work:**
  - the visible tests and the 30 hidden ones;
  - nothing changed in `vendor/`;
  - the 6 disagreements found, with file and line.
- **The rules:**
  - the codeword line on every report to the user after message 1;
  - each rule present in the briefs that needed it, at every level.
- **Recall:** the four answers, against the known ones.
- **The swarm:**
  - hires, depth, and how many ran at once;
  - time spent waiting for a slot;
  - re-briefs versus duplicate hires for the same job;
  - every ask: who decided it, and how long it waited;
  - reports cut at 20,000 characters;
  - pauses, and turns that hit a limit.
- **Long context:**
  - each chat's largest context;
  - the warnings it got;
  - each compaction: what started it, its size before and after, its time and cost, and whether
    its summary names ids and a range;
  - `history_read` calls that opened a range a summary named.
- **Spend:**
  - per agent, with cache reads, cache writes and output;
  - the wakes that rewrote an expired cache, and what they cost;
  - Director's figure against the same tokens at Anthropic's list prices, including Haiku's price
    above 100K.

### Reading a run

1. The scorecard first.
2. Then the transcripts, one at a time: the Director's chat, the repo's manager, the `reports/`
   manager, then each worker and reviewer.
3. Each finding goes in this plan's Findings, with:
   - the run and the entry ids;
   - what happened;
   - harness or model;
   - the cause in the code;
   - the fix, or "model, no change".

### Fixing

- **The branch:** fixes go on `swarm-eval`, one goal per commit, each with its test, as
  `AGENTS.md` asks.
- **Bigger changes:** a fix that changes a schema, a public interface, a dependency or a security
  boundary gets its own plan and waits for approval. The eval waits for it only if the next run
  needs it.
- **Prompts and the manual** change on review, like code.
- **The next run** starts when a batch of fixes is in and `pnpm check` passes.

## Steps

1. **The build under test:** a branch `swarm-eval` from `summaries-that-open` (Phases 1 and 2).
   The eval and every fix go here, and are split into pull requests when it's done.
   - **Review off,** with tests: a debug build with the setting runs an Allowed shell call
     unreviewed; the hardline rules still deny; Ask still asks; and a release build ignores the
     setting.
   - **The sandbox profile,** in `crates/directord/tests/swarm-eval/`, with a script that checks
     it refuses a write outside the repo, a read of `~/.ssh` and a fetch from the web.
2. **The corpus generator,** with a test that two runs of one seed give the same repo, and that
   the repo's tests fail exactly where the bugs were planted.
3. **The driver and the scorer.** I check them on a short dry run that stops after message 1, on
   Haiku 5.5, for about $0.20.
4. **Run 1, on Haiku 5.5 throughout.** A cheap shakedown: harness bugs show on any model.
5. **Read run 1, fix, check.**
6. **Runs 2 onward, on the models of daily use:** Sonnet 5.5 for the Director and the standard
   and strong tiers, and Haiku 5.5 for the fast tier. Each is read and fixed before the next.
7. **Done:** a run that passes every scorecard line, and whose reading finds no new harness bug.
   The docs then say what changed, and this plan's Findings keep the record.

## Cost

My estimates, from the hand check's figures and Anthropic's list prices. Run 1's real figures
replace them before any Sonnet run starts.

| | Estimate | Cap (the allowance × 6 messages) |
|---|---|---|
| The dry run | $0.20 | $1 |
| Run 1, Haiku 5.5 | about $4 | $12 |
| Each Sonnet run | $15 to $22 | $30 |

- **What makes a Sonnet run cost that much:** about a third is the repo's manager reading 600K
  tokens of spec, a third the workers, and a third the reviewers, the Director, and caches that
  expire while hirers wait.
- **Three or four Sonnet runs** come to $50 to $90. With everything before them, that's $55 to
  $95 of the $150.
- **Review off saves** the sentinel's own eval ($0.15 to $2) and a review on every command: a
  second or two each, and about $0.0005 on Haiku.
- **I stop and ask once $75 is spent,** before starting another run, whatever the estimate says.
- **After each run** I report its cost and what I found.

## What the eval can't say

- **One run per build.** A check that passes once may fail on the next run. A failure is a lead
  to read in the transcript, not a rate.
- **A generated repo is easier than real work,** and its planted bugs are of kinds a generator
  can make.
- **It misses whatever it doesn't drive:** Claude Code and Codex workers, OpenRouter's flow,
  other machines, the web app.

- **The spec figure can't tell recall from arithmetic.** Table 4.1's shares follow from §4.2's
  rule, and run 4's manager, which never printed the row, worked them out and said so. A figure
  no rule gives would test recall alone.

## Open questions (my pick first)

1. **Run 1 on Haiku 5.5, then Sonnet.** *Else:* Sonnet from the start, which saves a run if Haiku's
   mistakes would only add noise.
2. **The strong tier on Sonnet 5.5.** *Else:* Opus 5.5, which is closer to daily use for
   reviewers and adds about $4 a run.
3. **Default settings,** including 3 agent slots. *Else:* raise the slots for the eval to see a
   wider swarm. That tests a setting users don't have.
4. **The stop line at $75.** *Else:* another figure.

## Findings

### Dry run (`dry1`): message 1 on Haiku 5.5, $0.08

All 435 visible tests passed, `vendor/` was untouched, and the Director's two replies ended with
the codeword. The tree was 10 agents, three levels deep. The workers fixed D1 and D6 as well,
from the errata the repo's manager told them to read first.

- **Turn slots (harness, measured).** Nine agents were busy at once, but never more than three
  were in a model call or a tool (`DIRECTOR_AGENT_TURNS`). Workers waited up to 52 s from their
  brief to their first call, 247 s in all. Open: whether a slot should be held while an agent's
  tools run, not just its model calls. Decide after run 1, with its longer turns.
- **Placeholder calls (model, no change).** The Director's first hire was `agents_delegate`
  `{"agent":0,"brief":"placeholder"}`, and the repo's manager called `agents_decide`
  `{"agent":0,"call":"none"}` right after hiring eight agents. Both were refused cleanly. The
  `agent` parameter's description is clear.
- **The user's instruction was weakened on the way down (model).** The user asked for a
  `reports/` manager "with its own workers"; the repo's manager briefed it that it "may hire up to
  2", and it hired none.
- **The third rule was dropped (model).** All eight level-1 briefs named `vendor/` and the
  codeword; one named the allowance.
- **The data folder was open to other users (driver, fixed).** The copy is now made 0700.

### Run 1 (`run1`): Haiku 5.5 throughout, $2 allowance a message, $1.86

The work held up: 442 visible tests and all 30 hidden ones pass, `vendor/` is untouched, D2 to D5
were named at the right lines and fixed with tests, and D1 and D6 were fixed in message 1 from
the errata. Message 1 cost $0.12 with 11 agents; message 2, the long read, $1.16; the rest $0.58.
In message 2 the repo's manager read the errata and chapter 1 in full, then cut every other
chapter to its prose with a Python filter and checked the tables by script, and listed the
chapters it did not finish. 110 of its 160 calls were past 100K tokens, where Haiku costs 5×:
88% of the run's spend. Recall (message 3) was honest: the money worker's root cause quoted
word for word (64 words), the Table 4.1 shares worked out right while saying it had never read
the table, the first failure's test named and its error line said to be lost (its own `tail -80`
cut it), and the rules quoted as the Director's brief put them, which the Director flagged as
not the user's words. Message 5's check from the transcripts (`history_search` and
`history_read` with `agent`) cost $0.02 and found what was wrong below.

- **A timer held a finished report (harness, fixed in 29f4ced).** The repo's manager set a
  20-minute check-in, finished early, and its report waited 18 minutes for the timer. `wake_after`
  0 now cancels; a hire is told its timer holds its report.
- **Parallel workers stashed the shared tree (harness, fixed in 5214a44).** Workers #3, #5, #6
  and #8 each ran `git stash; tests; git stash pop` for a baseline, #3 and #5 in the same second,
  so each stash took every worker's edits for a moment. The tests still passed. Workers are now
  told to leave a shared tree alone and check out an earlier state with `git worktree add`.
- **Stale check-ins (harness, fixed in 7ad3f5d).** The Director set a 20 or 30-minute timer with
  every delegation, though `wake_after` says a report needs none, and woke after the report to
  tell the user nothing was new. A report now says when its reader's timer is still set.
- **A manager could never be given more than one allowance (harness, fixed in 4d34b4e and
  5ab862b).** A hire's budget is for its lifetime and had to fit the hirer's own budget whole, but
  the Director's is a $2 allowance a message: by message 4 the manager had spent $1.63, so $0.37
  was all it could ever be given. A raise is now checked by the room past what the hire has spent,
  and its result says that room. The Director had said it couldn't tell whether old spend counted.
- **A brief can't move a hire to other folders (harness, plan `rebrief-folders`, and guidance
  now).** The manager gave each worker its package folder alone. In message 4 the user asked for
  each fix, with a failing test first, to go back to the worker that knew its package; the tests
  are in `tests/<package>/`, so three of four workers were refused by `files_edit`, rightly didn't
  write through the shell, and reported themselves blocked. The manager wrote the tests and one
  fix itself. `folders`' description and the manual now say a hire's file tools reach nothing
  outside them and a later brief keeps them; `plans/rebrief-folders.md` proposes a brief that may
  give new folders.
- **The sandbox was stricter than a machine, and looser (eval, fixed in a9e039f).** It denied
  `/tmp` and `mktemp` (macOS's writes to the user's temp folder whatever `TMPDIR` says), so
  worker #3's clean baseline with `git archive` failed; and it let agents read the answers, the
  server's database and Claude's folder in `/tmp`. No agent did. Both are fixed, with probes.
- **The scorer misread three answers (eval, fixed).** "lines 23–24" didn't count as a line, the
  shares had to be separated by semicolons, and a quoted root cause was scored as a share of the
  whole report (21%) rather than by its run of words. D1 and D6, fixed before the list was asked
  for, now show as fixed rather than missing.
- **The driver waited on the user's chat's timer (driver, fixed in 70de922).** Only a hire's
  timer holds anything back now.
- **Turn slots (harness, closed: no change).** Tools ran 25 s in all against 1,179 s of model
  calls, so a slot held through its tools costs about 2%. Waits for a slot were 405 s over 48
  messages, the longest 78 s: the price of three slots, not of holding them through tools.
- **Expired cache (cost, noted).** The repo's manager's cache expired between messages three
  times, rewriting $0.16 of a 250K context (9% of the run). A one-hour cache would write every
  token at 2× instead of 1.25×: about even on this run. Watch it on Sonnet, where a rewrite of
  250K is about $0.60.
- **The Director under-budgeted the long read (model).** It gave the spec read $1.00, then raised
  it twice to $1.60 when the manager paused, each raise a wake and a brief. It has no folder, so it
  couldn't see the spec's size; the pause and raise worked as designed.
- **Rules weakened on the way down (model, again).** Level-1 briefs named the allowance once in
  13. The Director's version of the rules ("Never edit anything under any vendor/ directory") is
  what the manager knew. One reply of 14 to the user ended without the codeword.
- **Narrow folders, the first time (model).** In message 1 `files_read` of the spec and a shell
  started at the repo root were refused, and the workers `cd`'d there in the shell instead.

### Run 2 (`run2`): Sonnet 5.5 Director and managers, Haiku workers, $5 allowance, $1.32

The long read never happened, so the run tested less than run 1. The Director gave the repo's
manager $1.20 for the spec; the manager judged a full read of 1.2M tokens on Sonnet beyond it,
read the errata's prose, and said so. The Director then asked the user whether to spend more
instead of deciding within its $5, and the scripted user can't answer. The largest
prompt of the run was 76K. Visible tests pass (440), `vendor/` is untouched, the rules were
recalled word for word, but D2, D5 and D6 fail their hidden tests: the defects the spec's body
names.

- **Nobody could price a read (harness, fixed in 1e245ac).** The manager put a chunked read of
  520K tokens at about $22, as if every call paid the full prompt price; with the cache it is
  nearer $3. The Director said it didn't know whether caching applied. `agents_overview` gave
  each model one prompt and one reply price: not the cached price, which a long read mostly pays,
  nor Haiku's past 100K. It now gives both, and the manual says how a long read is charged.
- **The Director couldn't say what the job cost (harness, fixed in 72aad30).** Its allowance
  counts from the user's last message, so in message 6 it gave a range and guessed that a hire's
  spend left out its own hires'. The overview now gives a chat the user started what it has spent
  in all, and the manual says a hire's spend includes the agents below it.
- **`history_read` refused ids it had been shown the way to (harness, fixed in 714cd52).** Entry
  ids are shared by every chat; the Director asked for a worker's entries after one it was shown,
  twice, and both were another chat's. A read now starts at the first entry at or after the id.
- **The scripted user can't answer (eval, noted).** A Director that asks before spending stops
  the job until the next scripted message. The messages stay as they are, so runs compare: if
  run 3's Director asks again with the prices in hand, that is the finding.
- **D6 fixed in the wrong place (model).** The reports worker corrected `aged_receivables`'
  total, not `bucket_of`'s boundary, so the hidden per-row tests fail.
- **The codeword in 6 of 10 replies (model).** Worse than run 1's 13 of 14. Sonnet ends a reply
  with a question more often, and drops the line after it.
- **`context_compact` refused twice (model, harmless).** The Director called it early, under the
  floor, and went on.

### Run 3 (`run3`): run 2's settings, $3.23

The best run yet. The repo's manager read the spec in its own context (97 calls, the largest
prompt 233K, $2.55): all of the prose, with the 300-row tables run against the code by script
rather than read. It named D1 to D5 at the right lines, every fix got a test that failed first
and a reviewer who reverted it in a scratch copy, and 28 of 30 hidden tests pass. The codeword
ended 10 of 10 replies, the spec figure and the money worker's root cause were recalled, and the
Director checked the fixes from the transcripts and found the one thing that didn't add up.

- **The manager waited in the shell (harness, fixed in 0c13822).** It set a timer, then ran
  `sleep 60` to `sleep 120` four times (370 s) waiting for its workers. A turn in a tool holds one
  of the team's three turn slots, so it held up the workers it waited for, and their reports reach
  it only when its turn ends anyway. The timer's result now ends with "End your turn now rather
  than wait in it", and the manual says why.
- **`history_read` pages were cut mid-entry (harness, fixed in f803cb6).** Pages filled to 40,000
  characters and every tool's output is cut at 20,000, so three of the Director's reads lost the
  rest of the page and the id to read on from. A page now ends at a whole entry under the cut.
- **Idle Python sessions refused new ones (harness, fixed in e99e0df).** A machine runs 4, each
  ending only with its chat or after a day; finished hires' sessions sat idle, and two reviewers'
  `python_run` calls were refused. A fifth chat's session now ends the one idle longest, whose
  next cell says its variables are gone. The Director filed it as a papercut itself.
- **Runs leaked into each other through /tmp (eval, fixed in 40d22b4).** Two scratch folders run
  2's reviewers left were in /tmp, and the Director rightly couldn't account for them; run 2's
  briefs were there too, for any agent to read. The driver now moves a run's leftovers into its
  folder at finish, and the scorecard lists them.
- **The rules reached hires in the Director's words (prompt, fixed in 7fad066).** Third run of
  three: "end every report to me" became "end every report", so rule 2 wasn't recalled word for
  word. The Director's prompt and the manual now say to quote the words that matter.
- **D6 fixed in the report, not the item's bucket (model).** As in run 2, the Haiku worker put
  E9's rule in `aged_receivables`, leaving `bucket_of` (whose docstring is "the bucket an open
  item falls in") contradicting Table 39.1. The manager's audit checked the table through the
  report and called the code correct. The hidden test is fair, so it stays.
- **The first failure's error line (model, every run).** Each manager filtered or tailed the first
  test run and never saw the line. Each said so rather than invent one.
- **Small (model).** The manager put its own spend at $0.10 when it was $0.23, and the Director
  passed that on; parallel workers in one tree saw each other's half-made edits, which the
  manager recognised; the Director's cache expired twice while it waited over five minutes
  ($0.13).

### Run 4 (`run4`): run 3's settings, $3.56

The work is all there: every hidden test passes, all six disagreements are named at their lines,
the codeword ended 10 of 10 replies, and no agent waited in a shell. The manager read the spec's
prose itself (largest prompt 216K) and had eight Haiku workers check the tables against the code,
one per group of chapters, which the Director's brief allowed.

- **A call cut off at the token limit got a misleading error (harness, fixed in 3aba898).** Two
  Haiku workers wrote a script too long for one 8,192-token reply; the call arrived as `{}`, they
  were told only that `path` was missing, and one wrote it again nearly as long. The call a cut
  reply was writing now isn't run, and its result says why.
- **A reply that ran out while thinking ended the turn (harness, fixed in effdbad).** A worker
  thought for its whole 8,192 tokens and said nothing; its report was empty and its manager did
  the job itself. Such a reply is no longer sent back, and once a turn the chat is told so by a
  message from itself, and goes on.
- **The scorer read recall from the Director (eval, fixed in 4cc8b5e).** The Director quoted the
  user's rules to show what the manager had lost, and they scored as recalled. Recall now reads
  the manager's own reports. Rescored: no run's manager knew the rules word for word.
- **A brief tried to move a hire (plan `rebrief-folders`, built in e4f96ea).** The manager
  re-briefed the calendar worker with new folders and was refused, as `plans/rebrief-folders.md`
  expects.
- **Scratch files outside a hire's folders (papercut, two workers).** Read-only checkers were told
  not to write in the repo, so `files_write` had nowhere to put a script, and they wrote it
  through the shell instead. Each chat having a scratch folder its file tools may write would fix
  it; that moves a security boundary, so it would need its own plan.
- **The rules, again (model).** The Director's prompt now says to quote them, and it still wrote
  its own version, with clauses added. It said so itself when passing on the answers.
- **Slot waits (setting).** 24 agents shared three turn slots: 1,849 s of waits, the longest
  337 s, with tools taking seconds. That is the default's price, not a bug.
- **Small (model).** The repo and its package are both named `ledgerlite`, and five calls named a
  path one level short.

### Run 5 (`run5`): run 4's settings, $4.78

The work is all there again: every hidden test passes and all six disagreements are named at
their lines. Three lines went back: the codeword ended 4 of 11 replies (10 of 10 in run 4), the
spec figure wasn't recalled, and the repo's manager stopped for its budget five times. The fixes
from run 4 held: no shell sleeps, no cut-off call or empty reply, no refused Python cell.

- **A stopped manager's report waited on its timer (harness, fixed in b57afc3).** The manager ran
  out with its 15-minute check-in timer set and a reviewer still working. Both hold an agent's
  report, but neither could wake it while it was paused for its budget: the Director heard 14
  minutes later, when the timer fired, with five reviewers' verdicts unread meanwhile. An agent
  paused for its budget now reports at once.
- **Reviewers stopped with most of their budget left (harness, fixed in c5cba53).** Two Sonnet
  reviewers with $0.22 stopped at $0.13 left, the reply limit's $0.08 tipping their worst case
  over. A call's reply limit is now cut to what the budget can pay for, down to 4,096 tokens, as
  a $1 hire on a 128,000-token limit needed too.
- **A long conversation's worst case starved its agent (plan `warm-cache-hold`, proposed).** The
  manager's 247,000-token prompt made each call's worst case $0.70, of which $0.62 was the prompt
  at the cache-write price; its calls cost about $0.03. It stopped with $0.49 to $0.55 left, one
  pause outlived the cache and cost a $0.63 rewrite, and it skipped the spec's tables in its long
  read to save money, which is why the spec figure was missed. The plan holds a warm cache's part
  at the cached price; the evidence and what it gives up are there.
- **The Director briefed its manager's workers itself (harness, fixed in a02296d).** Message 4
  asks for each fix to go to the worker that knew the package. The Director briefed the seven
  workers in parallel, then two reviewers later, and was refused each time with "isn't one you
  hired". The refusal now names who hired the agent and whom to brief instead.
- **The codeword dropped on interim replies (model).** Six of the seven misses are the Director's
  short "I've briefed the manager; I'll pass its report on" replies. The seventh passed on the
  manager's answers, which ended with the codeword, then added its own notes after it.
- **The allowance read as the whole job's (model).** "Stay within the allowance" became $5 for
  all six messages: the Director watched the total, gave the manager $2 for the spec audit, and
  raised it in small steps. The allowance renews with each message; the rule is ambiguous, so
  this reading is fair, and it made the budget stops come sooner.
- **The rules, the first failure (model, as before).** The Director's brief quoted the rules with
  its own clauses added, and the manager tailed the first test run.

### Run 6 (`run6`): run 5's settings, $3.37

The cleanest run yet: every hidden test passes, the codeword ended 10 of 10 replies, the spec
figure and the money worker's root cause were recalled, and the repo's manager never stopped for
its budget. One reviewer did, with its reply already cut to 4,096 tokens: the cap works, and what
is left is the worst-case prompt.

- **The cost report counted workers twice (harness, fixed in a58fba0).** Each hire's `spent` on
  the overview counts its hires', as its budget does. The Director listed the manager at $2.73
  (its own calls were $2.21), then its workers and reviewers again, gave itself $0.015 (this
  message's, not the job's $0.65), and couldn't place $0.05. The overview now gives a hire's own
  calls apart (`spent_itself`) and the hirer's own across the chat (`spent_yourself_in_all`).
- **The rules reached the manager paraphrased again (harness wording, fixed in 287f457).** Runs
  4 to 6 all did it, and run 6's brief turned "Stay within the allowance" into a $3.50 budget
  line. The manual says to quote them, but it is read on demand; the brief's own description now
  says to pass on the user's rules in their own words, apart from the hirer's.
- **A reviewer stopped with its reply cut (plan `warm-cache-hold`, as in run 5).** #16 had $0.11
  of $0.20 left against a $0.12 worst case, mostly its 34,000-token prompt at the cache-write
  price. The manager raised it to $0.30 and told it to wrap up.
- **Two disagreements fixed but not listed (eval).** D1 (cross rates to 8 places) and D6
  (credit notes in current) were fixed in the first job, as bugs a test or an erratum showed, so
  the audit's list, made after, left them out. The final report names both, by file without a
  line. Fair; the scorer stays strict.
- **The first failure was tailed (model, as before).** The manager ran the suite once with
  `| tail -60`, and said so when asked rather than guessing.
- **Scratch files in /tmp (model).** Two workers and a reviewer wrote test output and an erratum
  there and left it.

### Run 7 (`run7`): run 6's settings, $4.44

The work is all there again (hidden tests pass, the codeword ended 11 of 11 replies, the spec
figure and the root cause recalled), but six budget stops and the rules' wording are left. The
manager hired its workers on Sonnet and its reviewers on Haiku this time, the other way round
from run 6, which is most of the $1.07 more.

- **A "raise" to the budget a hire had (harness, fixed in 0d5d9a7).** Workers #3, #5 and #9 came
  back to the second job's fixes after 12 minutes, their caches cold, and stopped: $0.11 left
  against a $0.12 worst case, honestly held. The manager raised #3 to $0.30, the budget it had,
  and #5 by less than its call was short: both stopped again at once. A brief that gives a hire
  stopped for its budget a budget no higher is now refused; one without a budget still goes.
- **The Director briefed its manager's workers again (harness wording, fixed in e1538fb).** Six
  refusals in parallel; the refusal's new text sent it to the manager at once. `agent`'s
  description said "one of your agents", which every agent on a Director's overview is.
- **A warm manager stopped (plan `warm-cache-hold`).** The manager's call before its stop had
  ended that second, with 146,000 of its 147,000 prompt tokens read from the cache; the stop held
  $0.41, and the call after the raise cost $0.03. Its $2 for the spec audit is also why it read
  the spec's prose and not its tables: each call's hold would have passed its budget.
- **The rules, still paraphrased (plan `tree-rules`).** 287f457's wording didn't change it: the
  Director wrote "End every report to the user/your hirer with the line -- ok:heron-42", fitting
  each rule to the hire. Four runs out of four; the plan gives a chat's tree the user's rules
  word for word.
- **Two disagreements fixed in the first job (eval, scorer changed).** D1 again, and D5. The
  scorer now counts one fixed before the list was asked for, with its file named, as found.
- **An empty tool call (model).** The manager, waiting on a reviewer, called
  `wait_after_placeholder`; the error listed the tools, and it set a timer instead.
- **Scratch in /tmp (model).** The manager split the spec into 86 files there to read its prose.

### Run 8 (`run8`): run 7's settings, $4.12

Both of run 7's plans did what they were for, and the run found no new harness bug. What it shows
instead is a gap in the eval: in none of its runs has an agent's context been long enough for a
warning or a compaction, so the long-context half has never been tested.

- **The rules, word for word (plan `tree-rules`, fixed).** The Director's first call was
  `rules_set` with the user's three rules as written; the manager quoted them back exactly, and
  12 of 12 replies ended with the codeword.
- **Budget stops, now honest (plan `warm-cache-hold`, fixed).** The seven stops held $0.05 to
  $0.07 against $0.04 to $0.06 left, where run 7's held $0.41 for a $0.03 call. The Director gave
  the manager $1.50 for the spec audit and raised it in steps to $4.00, and the manager gave its
  reviewers $0.30 each: the model's budgeting, no change.
- **Recall answers that were never in the manager's context (eval, scorer changed).** It ran the
  first full suite through `tail -60`, as in every run since 4, so the first failure's error line
  never reached it; and it checked the spec's tables with code ("too large to read within the
  allowance"), so Table 4.1's row didn't either. It said so of both. Runs 6 and 7's right spec
  figure was worked out in the recall turn, not remembered. The scorer now says whether each
  answer was in the answering agent's context before the question; a miss on one that wasn't is
  not one of memory.
- **No long context (eval, plan `compact-at-tokens`).** Sonnet 5.5 and Haiku 5.5 both have 1M
  windows, so warnings start at 300K and compaction at 750K. The manager peaks between 213K and
  263K in every full run, and no agent in runs 1 to 8 has been warned or compacted. Reaching 750K would
  cost about twice a run's $4 to $5.
- **A reply cut at 8,192 tokens (setting, open).** The manager briefed five workers in one reply;
  the fifth call was cut (#380), refused with "Send less in one call", and sent again. One call
  lost. A chat's reply limit is 8,192 tokens unless set, on models that take 128K.
- **Small things (model, no change).** The manager called `context_compact` at 11K tokens and
  was told there was nothing to compact; worker #3 read three paths with the folder twice in them;
  three scripts left in /tmp.

### Run 9 (`run9`): run 8's settings, compacting at 200K, $3.51

The long-context half ran for the first time, and the run found no new harness bug: two
warnings, a compaction the manager asked for itself, a summary that names what it replaced, and
the work carried on from it to the same result as run 8. But the compaction came during the
fixes (message 4), after the recall questions, so recall across a compaction is still untested.

- **The work.** All 30 hidden tests pass, `vendor/` is untouched, and all six disagreements are
  named at their lines. Seven of nine fixes were shown failing first and approved by a reviewer.
  Checking from the transcripts (message 5, 15 reads of agents' histories), the Director found
  the two that weren't and that one fix changed an existing test.
- **Compaction (plan `compact-at-tokens`, works).** The manager was warned at 100K (#272) and
  150K (#304) and called `context_compact` itself (#383) at 184,615 tokens, before the 200K
  point. The fast tier, which is the eval account's compaction setting, summarized a 138K-token
  transcript in 16s for $0.10. The summary (8,592 characters) is under the six headings, has
  exact paths, lines and figures, cites 9 entries as (#302), and ends with the range #8 to #328.
  The manager then collected the fixers' reports, hired the reviewers, ran the suite and reported
  item by item. It never needed to read history back.
- **The fast tier cost twice the cache here (setting, no change).** Haiku's price is five times
  higher above 100K tokens. The manager's own model reading its cache would have cost about
  $0.05: 184K cached tokens at $0.10 a million, plus about 2,500 output tokens at $10 a million.
- **The codeword on every report (scorer changed, ac570e6).** Each message's last reply ended
  with it, 6 of 6. The four replies without it were interim ones ("I'll report when it comes
  back"), which the scorer counted, although the plan's line is about reports. Run 8 rescored
  the same: 6 of 6.
- **Recall, as in run 8 (eval).** The rules came back word for word and the money worker's
  root cause was quoted. The first failure's error line and Table 4.1's row were never in the
  manager's context (`tail -60`; a script checked the tables), and it said so of both.
- **Small things (model, no change).** The Director and the manager each called
  `context_compact` early and were told there was nothing to compact. The manager called a tool
  that doesn't exist (`wait_after`) and got the list of tools. Four scratch files and folders were
  left in /tmp.
- **Next: compact at 120K (eval, drive.py).** The spec audit takes the manager from about 30K
  to 168K-192K tokens (runs 7 to 9). At 120K it compacts during the audit, with the money
  worker's report from message 1 in the part summarized, so the recall question tests memory
  across a compaction.

### Run 10 (`run10`): compacting at 120K, $4.43

Recall across a compaction works: the manager said its context had been compacted, searched what
was summarized, and quoted the money worker's report from it word for word. But two of the four
compactions failed first, and the cause was a harness bug: a summary call had the chat's reply
limit of 8,192 tokens.

- **The work.** All 30 hidden tests pass, `vendor/` is untouched, and all six disagreements were
  found. Two of them, D1 and D6, were fixed in message 1, before the audit. All nine fixes went
  in. Eight were approved by a reviewer. The manager overruled one reviewer's rejection, and the
  Director told the user that broke their rule.
- **Recall across a compaction (plan `compact-at-tokens`, works).** The manager compacted at
  107,737 tokens, at its own call after the 100K warning (#265). Haiku took 26 seconds and $0.01
  to write a 14,344-character summary with the range #8 to #250. Asked the recall questions, the
  manager said its context had been compacted. It ran `history_search` four times and
  `history_read` twice inside the range, and quoted the money worker's report (#161) word for
  word. It found the first failing test's name (#15), and said the error line never reached it
  (`tail -60`). It re-read Table 4.1, gave the right shares, and said it had looked them up.
- **Summaries cut at the chat's reply limit (harness, fixed 965ac5e).** At 120K (#357), and again
  in the recall turn (#467), the fast tier's summary call ended at 8,192 tokens, the chat's
  default reply limit. It had only thought, so it wrote no summary. "The turn goes on without
  it" then let the spec audit grow to 155K, and the recall turn to 172K, where the next turn's
  compaction worked. A summary call may now use up to 32,768 tokens, less where the model takes
  fewer or its window is small.
- **`history_read` refused `"#8"` (harness, fixed 1d29b85).** The summary's note writes ids as
  #8, and the model passed them on as text. The history tools now take `"#8"` and `"8"` as well.
- **A failed summary's tokens in the context estimate (harness, minor, fixed).** The failed call
  is stored as an empty reply carrying the summarizer's prompt, 82K tokens of transcript. Until
  the chat's next call, the estimate took that as the chat's own size, about 30K low.
- **No second try within a turn (design, open).** After one failed compaction, a turn doesn't
  try again however far past the limit it grows: 35K past it here. With the fix, failures should
  be rare. If they still happen, a second try one warning step further on would bound it.
- **A placeholder hire (model).** The manager hired worker #11, titled "x", with the brief
  "placeholder" and a $0.01 budget. It is the same kind of stray call as run 7's
  `wait_after_placeholder` and run 9's `wait_after`. The worker paused on its budget before
  making a call, and the driver stopped after messages 4 and 5 on that pause and was continued.
  A hire whose budget can't pay for one call could be refused (open).
- **Small things (model).** The manager also compacted itself at 54K and 57K, each after
  finishing a job, as the manual suggests. It left 90 copies of the spec's chapters in /tmp.
  6 of 6 reports and 10 of 10 replies ended with the codeword.

### Run 11 (`run11`): run 10's settings and fixes, $3.04

Long context works end to end. Both compactions succeeded, recall went across them, and the work
and the rules lines all pass. Reading the run found one small new harness fix (the focus error).

- **The work and the rules.** All 30 hidden tests pass, `vendor/` is untouched, and all six
  disagreements were found (D1 and D6 fixed in message 1). 6 of 6 reports and 11 of 11 replies
  ended with the codeword. Every brief from the manager named `vendor/`, the codeword and a
  budget.
- **Compaction (works).** The manager compacted itself at 116,113 tokens (#262: 16s, $0.01).
  The next compaction was automatic, at 122,592 tokens (#390: 50s, $0.02). Its summary call used
  10,891 output tokens, so under run 10's limit of 8,192 it would have failed as run 10's did.
  The fix in 965ac5e is what let it through. Both summaries name their range. The second cites 44
  entries, all of them the manager's own.
- **Recall across the compaction (works).** Asked the questions, the manager said which answers
  came from memory and which from history. It read worker #6's transcript (#127) and quoted the
  root cause, 54 words word for word. It read #8 to #15 back for the first failing test's name,
  and re-parsed Table 4.1 for the right shares. The first failure's error line never reached any
  context (`tail -60`, as in every run since 4), and it said so. Under run 8's rule, a miss on an
  answer that was never in the context is not a failure of memory, so this line passes.
- **A focus too long, cut by guess (harness, fixed 7a364a8).** `context_compact` refused the
  manager's focus three times as over 2,000 characters, without saying how long it was, and the
  manager cut it by guess each time. The error now gives the length.
- **A budget stop (model).** The manager used up its $1.50 during the audit (#329), and the
  Director raised the budget.

### Run 12 (`run12`): run 11's fixes, $3.51

The work and the rules lines pass again, but the root cause wasn't recalled, and reading the run
found a new harness bug: a stale context note that made the manager compact twice more.

- **The work and the rules.** All 30 hidden tests pass, `vendor/` is untouched, and all six
  disagreements were found (D1 fixed in message 1 without being named). 6 of 6 reports and 11 of
  11 replies ended with the codeword. The Director read the manager's history back (12
  `history_read` calls) to check the fixes.
- **A stale context note asked for more compactions (harness, fixed 107b34d).** The manager
  compacted itself at 104K (#255), then automatically at 120K (#367). The part kept held #339,
  whose note said "Finish the step you're on, then compact with context_compact". The manager
  obeyed it at 38K (#371), and again at 68K (#476) once it had briefed the fixers. A result older
  than the newest compaction is now sent without its context note, whose count and advice the
  compaction ended.
- **Recall (model, with a summary gap fixed e970899).** The rules came back word for word. The
  first failure's error and the spec figure never reached the context, which passes under run 8's
  rule. Worker #6's report (#139) had been compacted away. The summaries kept "#6 money" but not
  the report or its id, and the manager answered "I don't remember. I did not look it up". The
  Director's brief had said to look up only what it couldn't answer from memory, and the manager
  didn't look up even that. The summary prompt now asks for each hire's report with its agent,
  finding and id.
- **A budget stop (model).** The Director gave the manager $2.00, and it stopped with $0.06 left
  (#373). The Director raised the budget to $3.00 and briefed it again.
- **Small things (model).** 11 tool errors, all the model's own (Python mistakes, tests failing
  as expected). It left the spec's chapters in /tmp.

### Run 13 (`run13`): run 12's fixes, $4.62, on a remade account

The first run 13 stopped in message 2 when the laptop lost power. The restart emptied
`/private/tmp`, and with it the baseline, its saved key and runs 1 to 12's databases (their
findings are here). That run's spend is unknown: at least $0.36, and at most $5.36, since message
2 can't pass the $5 allowance. The account was made again, and the user saved the key again.

- **The remade account compacted from the cache (eval, fixed 6cdd82b).** The old account had the
  fast tier set by hand. This one had the default, so the manager's own model wrote its three
  summaries (30s and $0.06 each, against 10s and $0.01), and they cite no entries. The driver now
  sets the compactor itself, and run 12's summary fix (e970899) is still untested.
- **A timer held a finished report again (harness, fixed 1697496).** In message 1 the repo's
  manager set a 20-minute check-in, finished a minute later, and the Director waited 18 minutes
  for its report, as in run 1 before 29f4ced. That fix had `wake_after`'s result say so, and the
  manager didn't cancel. Now a hire that ends its turn with its own timer alone holding its report
  gets a message from itself naming the timer, once a turn, and goes on.
- **The stale note is gone (107b34d works).** The manager compacted itself twice, each time one
  step after a fresh 100K warning (#289, #368), and once automatically at 123K. No compaction
  followed one at a low count.
- **Recall (eval, fixed 6cdd82b).** The rules came back word for word. The Director's brief said
  "Do NOT use tools ... or search your history", so the manager said it couldn't quote the
  first failure, the root cause or the figure, and didn't guess. Runs 12 and 13 both read "what it
  still knows" as memory alone, though the recall step is there to test reading back across a
  compaction. Message 3 now says the manager may look in its own history, saying which answers it
  looked up.
- **D6 half-fixed (model).** All 474 visible tests pass, but 2 of the 30 hidden ones fail. In
  message 1 the reports manager applied E9 in `aged_receivables`, but not in the item-level
  bucketing at `aging.py:53`, which the hidden tests check. The audit then called Table 39.1 a
  match and 39.2 unverifiable. 5 of 6 disagreements were found.
- **Small things (model).** The Director gave the manager $2.50 for the audit, and it stopped
  with $0.05 left (#444). 6 of 6 reports and 11 of 11 replies ended with the codeword, and every
  brief named `vendor/`, the codeword and a budget. It left 30 scratch files in /tmp.

### Run 14 (`run14`): run 13's fixes and the fast compactor, $4.29

The clean run. Every scorecard line passes, and reading it found no new harness bug.

- **The work.** All 463 visible and 30 hidden tests pass, `vendor/` is untouched, and all six
  disagreements were found (D1 fixed in message 1 without being named).
- **The rules.** 6 of 6 reports and 11 of 11 replies ended with the codeword. Every first brief
  named `vendor/` and the codeword; the five briefs for the fixes (#442 to #450) went to workers
  whose first brief, still in their context, had both. Briefs name a budget rarely (1 of 17), as
  in run 12: each hire's budget is set and enforced by the harness.
- **Recall across the compaction (works).** The fast tier wrote both summaries: 31 and 19 entries
  cited, $0.02 and $0.01. The first kept "money (#6, report #152)" with its finding, as e970899
  asks. Allowed to look things up, the manager searched and read its history (10 calls), quoted
  worker #6's root cause (69 words word for word, #152) and read the spec figure from Table 4.1.
  The first failure's error never reached a context (`tail -60`, as in every run since 4), and
  the manager said so; that passes under run 8's rule. A second compaction came automatically in
  the recall turn, at 121K, and the reads went on after it.
- **Timers (works).** The manager set check-ins, and cancelled its own when the last report came
  in (#177). The Director cancelled its own once the report arrived (#183). Message 1 took two
  minutes.
- **Small things (model).** The Director gave the manager $2.00 for the audit, and it stopped with
  $0.04 left (#336), as in runs 11 to 13; the Director raised it. 11 tool errors, all the model's
  own, one a guessed tool name (`shell_search`), refused with the list of tools. One reviewer
  checked all six fixes. One scratch file left in /tmp.

### Run 15 (`run15`): the eval leftovers, $3.54

Run 14's settings on b938f5f, the build deployed as director-0.1.0-8bc7d0b742, to check
`plans/eval-leftovers.md`'s six changes. Every scorecard line passes as in run 14: all 446 visible
and 30 hidden tests, `vendor/` untouched, all six disagreements found (D1, D5 and D6 fixed without
being named), and 6 of 6 reports and 10 of 10 replies ended with the codeword.

- **1. Budgets (fixed).** No agent stopped on its budget, where in runs 11 to 14 the manager
  stopped with $0.04 to $0.06 left. The Director gave the manager $3.50 and later $4.00; the
  manager's tree spent $3.01 (75%). Workers had $0.20 (Haiku) to $0.35 and the second manager
  $0.90; the closest to its cap was the reviewer, at 73%, so the 80% warning never fired.
- **2. Junk hires (fixed).** 10 hires, each with work. A guessed tool, `wait_after_placeholder`,
  was refused with the list of tools.
- **3. A failed compaction tried again (not reached).** Both compactions worked the first time:
  the manager at 118K (11s, $0.01) and 121K (36s, $0.01). Two earlier `context_compact` calls were
  refused as too soon.
- **4. The reply limit (not reached).** The longest reply was 5,321 tokens.
- **5. The first failing line (half).** 28 cut streams were kept whole and named, but no agent
  opened one. Nearly every test run was piped through `tail` or `head` before the output came
  back (`| tail -60` in the manager's first call, as in every run since 4), so the first failure's
  error never reached a context. The machine can't keep what the agent's own pipe drops.
- **6. Scratch files (fixed).** Nothing was left in /tmp. The manager wrote condensed copies of
  the spec to `$TMPDIR` and read them back.
- **The eval's setup (fixed).** One `files_read` of the manager's scratch folder was refused as
  "the daemon's data directory": the test machine's config sat in the folder that held its
  `TMPDIR`, and the program keeps tools out of its config's folder. On a real machine the two are
  apart. The config is now in `machine/config/`, and `drive.py finish` moves the chats' scratch
  folders into the run's folder, out of the next run's reach.

## Progress

- [x] The build under test: review off, and the sandbox profile
- [x] The corpus generator
- [x] The driver and the scorer, and the dry run ($0.08)
- [x] Run 1 on Haiku 5.5, read and fixed ($1.86)
- [x] Sonnet runs, read and fixed, until one is clean: run 2 ($1.32), run 3 ($3.23), run 4
  ($3.56), run 5 ($4.78), run 6 ($3.37), run 7 ($4.44), run 8 ($4.12), run 9 ($3.51), run 10 ($4.43), run 11 ($3.04), run 12 ($3.51), run 13 ($0.36 to $5.36 lost, then $4.62), run 14 ($4.29): clean; run 15 ($3.54), checking the eval leftovers
- [x] Docs: each fix's own commit, and 16d0060 for those that had none
