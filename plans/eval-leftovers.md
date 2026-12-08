# The swarm eval's leftovers

Status: approved and built 2026-12-03, on branch `eval-leftovers`; not pushed.
Done 2026-12-03: merged as #63 and deployed as director-0.1.0-8bc7d0b742 (schema 78).
Checked by the swarm eval's run 15 ($3.54, `plans/swarm-eval.md`): 1, 2 and 6 fixed; 3 and 4 not
reached; 5 half, since agents pipe their test runs through `tail` before the output comes back.

## Goal

In your words (2026-12-03): "Allright let's fix these issues then?", of the six things the swarm
eval ([swarm-eval](swarm-eval.md)) left open:

1. The Director gives the repo's manager too small a budget for the audit (runs 11 to 14).
2. Agents sometimes hire junk or placeholder helpers (run 10's worker #11).
3. A failed compaction isn't tried again within the turn (run 10).
4. The default reply limit is 8,192 tokens (runs 4, 8 and 10).
5. The first failing line of a check never reaches the agent: it pipes the suite through
   `tail -60` (every run since 4).
6. Agents leave scratch files in `/tmp` (every run).

Done means each has the change below, with tests, docs and the manual, in one PR. No paid run is
part of this plan; a run to check the changes would be its own ask, at about $4 to $5.

## The changes

### 1. Budgets sized with room, and a warning before one runs out

**What happens.** The Director gave the manager $1.50 to $2.50 for the audit, which cost about
$2.10 to $2.60. Each time the manager stopped cold with a few cents left
("stopped without a final answer: out of budget"), and the Director raised the budget and briefed
it again. Nothing was lost, but the stop came mid-step, without a report of what was done.

**Why.** The Director treats a budget as a price to keep low. It is a cap: what isn't spent stays
with the hirer. Nothing tells it that, or how the hire is doing until the stop.

**Change.**
- **Wording.** `budget_usd`'s description and the manual's `limits.md` and `roles-and-hiring.md`
  say a budget is a cap, not a charge: what a hire doesn't spend stays yours, and one that runs out
  stops mid-job until you raise it, so give room (about twice what you expect).
- **A budget note** (harness). When a hire's tree has spent 80% of its budget, the first tool
  result of its next step says so, once per budget, as the context note does: "Your budget: $1.62
  of $2.00 spent. If the job needs more than what's left, finish the step you're on and end your
  turn with what's done, what's left, and about what it needs." A raise gives a new budget, which
  can be noted again. A chat the user started (an allowance) isn't told: its next message renews
  it. Stored on the tool result, as `context_note_tokens` is (a migration adds a column).

**Not doing:** sizing the budget for the Director. It can't see a job's size (it has no folders)
and the harness can't either.

### 2. A hire whose budget can't pay for one call is refused

**What happens.** Run 10's manager hired worker #11, titled "x", briefed "placeholder", with
$0.01. The worker paused on its budget before its first call. Run 7's `agents_delegate` to agent 0
was already refused.

**Change.** `agents_delegate` refuses a new hire whose `budget_usd` is below its first call's
least worst case: the brief's tokens at its model's prompt price and the smallest reply
(`SMALLEST_REPLY_TOKENS`, 4,096, or its limit if less) at its reply price. "budget_usd $0.01 can't
pay for one call on claude-sonnet-5-5: its shortest reply alone can cost $0.04." A free or unpriced
model has no floor. The system prompt isn't counted, so the floor is always below a real call's
cost and never refuses a hire that could work.

**Not doing:** refusing short briefs or titles by their words. "Review #5." with a reviewer type is
a real brief, and the budget floor catches the one case seen.

### 3. A failed compaction tried again, one warning step on

**What happens.** In run 10 a compaction past the limit failed (since fixed, 965ac5e), and the
turn went on without one for its whole length, 35K tokens past the limit (`early_failed`).

**Change.** After a failed compaction at an estimate E, the turn tries again once the estimate
passes E plus one warning step (`warn_every_percent` of the window, 10% by default), and so on.
The window bounds the tries: on a 200K window, compacting at 150K, they are at 150K and 170K, and
past `room` (184K) the turn stops as it does today. The notice says when it tries next: "The
conversation wasn't compacted: {why}. The turn goes on, and tries again at about 170,000 tokens."

### 4. A default reply limit from the model

**What happens.** A chat whose limit isn't set gets 8,192 tokens: one made through the API, and a
hire on a model other than its hirer's (`CallOptions::default()`). The web app already sets a new
chat's limit to the model's most. In the eval, a manager writing five briefs in one reply was cut
(run 8) and Haiku workers' scripts were cut (run 4).

**Change.** Unset means the same rule as a summary call's (`summary_options`): 32,768 tokens, or
less where the model's most is lower or an eighth of its window is, and never less than 8,192.
When the model's most isn't known (Ollama, some OpenAI-compatible servers), it stays 8,192, since
a provider refuses a limit its model can't take. Resolved where a turn reads its session, so the
compaction point, the context endpoint and the hold all use it.

| Model | Window | Most | Default now | Default after |
| --- | --- | --- | --- | --- |
| Sonnet 5.5, Haiku 5.5 | 1M | 128K | 8,192 | 32,768 |
| A 200K model | 200K | 64K | 8,192 | 25,000 |
| inkling on the Mac | 64K | unknown | 8,192 | 8,192 |

**What it costs.** A call's hold counts its reply limit at the reply price, so a hold grows by up
to 24,576 tokens: $0.25 on Sonnet 5.5, at $10 a million. Spend doesn't change. Under a tight
budget, parallel hires' replies are cut toward 4,096 sooner (`Turn::reserve`), and the call that
can't fit 4,096 waits for the others to land, as today.

**Not doing:** the model's whole most (128K) as the default, as the web app picks. One call's hold
of $1.28 on Sonnet (the eval's hand check) would take most of a $2 budget and make its siblings
wait.

### 5. A long command's whole output kept in a file

**What happens.** The shell keeps each stream's first and last 4,500 bytes. Agents pipe test
suites through `tail -60` themselves, so the first failure's error line never reaches them, and
can't be found later.

**Change.** When a stream's output is cut, the machine writes the whole stream (at most 64 MB) to
the chat's scratch folder (6), and the cut says where: "[48,213 bytes left out: the whole stream
is in /…/scratch/…/output/call-17-stdout.txt]". `shell_run`'s description and the manual say so,
and to search that file rather than piping through `head` or `tail`. On a machine without a
scratch folder (an older one), nothing changes.

**Not doing:** keeping more of the stream in the result. 9,000 bytes a stream is what a step can
afford; the file is for what's in between.

### 6. A scratch folder for each chat

**What happens.** Every run left files in `/tmp`: scripts, test output, up to 90 copies of the
spec's chapters. Read-only checkers, with no folder they may write, wrote scripts through the
shell. In run 2, scratch files from one run were found by the next.

**Change.**
- **Where.** Each chat on a machine gets a folder of its own under the machine's temp folder:
  `<temp>/director-scratch/<server>-<chat>/`, made 0700 on first use. `<server>` is a random id the
  server makes once and keeps in its database, so two servers on one machine (a QA daemon, an
  eval) never share a chat's folder. The server sends the name, not a path, in `Op::Run` and
  `Op::LoadContext` (a new field, `scratch`); the machine checks it is a plain name.
- **What may use it.** The chat's file tools, shell and Python treat it as one more of the chat's
  folders, after its own: never the first, so commands still start in the chat's first folder.
  Its commands get `TMPDIR` (`TEMP` and `TMP` on Windows) set to it, so Python's `tempfile` and
  most tools use it.
- **What the chat is told.** `LoadContext` answers with the folder's path, and the chat's part of
  the system prompt says "Scratch folder: … (yours alone, for files you don't keep; deleted a week
  after it was last used)". The manual's tools page says to put scratch files there, not in `/tmp`.
- **Cleanup.** The machine deletes scratch folders unused for 7 days, when it starts and daily.
- **The boundary.** A chat's file tools now reach one folder the user didn't choose. It is made
  for that chat and holds only what it wrote. Another chat's isn't reachable by the file tools
  (the shell, as today, isn't fenced by folders). `.env`-style names stay protected there too.
- **Older machines.** One that doesn't know the field ignores it and answers `LoadContext`
  without a path, so the prompt doesn't offer a folder and nothing changes.
- Harness workers (Codex, Claude Code) don't get one: their CLIs have their own.

## Order

One commit each, about 200 lines or less, in this order: 4, 3, 2, 1, 6 (machine, then server),
5. Each with its tests; then the docs (architecture `context.md`, `spend.md`, `agents.md`,
`machines.md`) and the manual; then `pnpm check`, the PR, and the plan marked built.

## Tests

- 1: a hire's step at 80% gets the note once; a raise notes again; a user's chat isn't told.
- 2: a $0.01 hire on a priced model is refused with the floor; on a free model it goes.
- 3: a failed compaction is tried again past one warning step, and not before.
- 4: the default from window and most, each row of the table; a set limit is kept.
- 5: a stream past 9,000 bytes is written whole and named; a short one leaves no file.
- 6: the folder is made 0700 and reachable by the file tools; another chat's isn't; a bad name is
  refused; `TMPDIR` is set; old folders are swept; the prompt names it only when the machine did.

## Progress

- [x] 4. Default reply limit
- [x] 3. Compaction tried again
- [x] 2. Hire budget floor
- [x] 1. Budget wording and note
- [x] 6. Scratch folder
- [x] 5. Whole output in a file
- [x] Docs, manual, `pnpm check`
- [x] PR: #63
