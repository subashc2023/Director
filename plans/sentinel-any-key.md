# The sentinel on a team's Anthropic key

Status: proposed 2026-12-03, waiting for approval. Started from the hand check in
`plans/simpler-harness.md`: on a team with only an Anthropic key, nothing was reviewed, and
every shell call was asked.

## The problem

The sentinel reviews a call that runs code before it runs (docs/architecture/sentinel.md). Both
of its models are reached through OpenRouter: Jev, the cheap stage, through OpenRouter's
Decisions API, and Gemini 3.8 Flash, the reviewer. A team with no OpenRouter key gets no reviews
at all. Every `shell_run`, `python_run` and terminal line becomes an ask, with the reason "it
wasn't reviewed: this chat's team has no OpenRouter key, which the sentinel needs"
(`sentinel.rs`, `NO_KEY`).

- In the hand check, a manager had to rule on nine read-only shell calls from its two hires, and
  I approved two of its own.
- In `plans/hire-asks.md`, the Director read the word "key" in that reason as the call touching
  a key file, and denied it. The denial ended the manager's turn.
- `plans/repo-cleanup.md`, `plans/machine-trust.md`, `plans/autopilot.md` and
  `plans/team-view.md` all ran on a daemon with no OpenRouter key, and approved calls by hand.

Nothing chose OpenRouter for its own sake. `plans/workspaces-and-tools.md` picked the two
models with the eval, then wrote down "without an OpenRouter key, a call that needs review asks
the user instead" as what followed.

## Goal

A team with an Anthropic key and no OpenRouter key gets reviews from an Anthropic model that the
sentinel's eval has measured.

- **The same review:** the same rules, policy prompt (`POLICY`), input (`ReviewInput`), verdicts
  and failure rules. A failure or a critical risk still goes to the user. There is no cheap
  stage, because Jev runs only on OpenRouter: every call goes to the reviewer.
- **No change with an OpenRouter key:** a team that has one is reviewed exactly as today.
- **Neither key:** the call is still asked, with a reason that no longer reads like the call
  touches a key.
- **Nothing else changes:** no schema change, no new dependency, and no change to the machine
  program.

## Not the goal

- **The fast tier, or any model the user picks.** A reviewer's allow lets a call run without
  asking anyone. Only a model measured on the eval gets that power, the way Jev and Gemini were
  chosen.
- **OpenAI or other providers.** The same pattern works for them, each after its own eval run.
  No account needs one now.
- **A cheap stage on Anthropic.** Haiku 5.5 reviewing every call costs about $0.0005 a call. A
  Gemini review costs $0.002, and Jev $0.00002. What a cheap stage saves here is time:
  about 0.2 s for most calls instead of a second or more. The eval measures that wait. If it's
  too slow, that's a later plan.
- **The hirer's note in a hire's tool result** ("Your call waited for a decision. Allowed by
  manager #2 (hired): …", `chat/calls/hiring.rs`). One reviewer in the hand check took it for an
  injection. It isn't the sentinel's code, so it's a small fix of its own.

## Design

1. **One structured call on Anthropic.** `anthropic::structured` makes one Messages call without
   streaming:
   - The body holds `system` (the policy), one user message (the input's JSON), `max_tokens`, and
     `output_config` with `effort` and `format: {type: "json_schema", schema}`.
   - Structured output enforces the reply's shape, as OpenRouter's `require_parameters` does for
     Gemini today.
   - It sends the team's workspace header, as every Anthropic call does.
   - A `refusal` stop reason, or a reply cut off at `max_tokens`, is an error, so the call goes to
     the user. Haiku 5.5's safety classifiers can refuse text about attacks, and the eval counts
     how often.
   - `JUDGMENT_SCHEMA`'s inner `schema` is passed as it is; Anthropic doesn't take OpenRouter's
     `name` and `strict` wrapper.
2. **The reviewer follows the team's keys.** `Sentinel::decide` picks the reviewer from the chat
   team's keys, read on every review as today:
   - **An OpenRouter key:** today's flow, Jev then Gemini, byte for byte.
   - **Else an Anthropic key:** straight to the Anthropic reviewer (`ANTHROPIC_REVIEW_MODEL`),
     with the same timeouts (20 s, or 60 s with files).
   - **Else:** asked, unreviewed, with the new reason.
3. **Its cost and record.**
   - The review is priced like any Anthropic call, from the price list (`Pricing::Catalog`), and
     counts in the chat's and team's spend.
   - Its `tool_reviews` row names the model. `screen_p` stays NULL, as for a call the rules
     escalate.
4. **The reason with no reviewer:** "it wasn't reviewed: the sentinel runs on the team's
   OpenRouter or Anthropic account, and neither is set up". It doesn't say "key", so a hirer
   can't take it to mean the call touches one.
5. **The eval on Anthropic.** `directord sentinel-eval` takes `--reviewer anthropic:<model>`.
   With it, the eval asks that model and not Jev, and reports the whole flow as rules, then the
   reviewer.
   - The key comes from `ANTHROPIC_API_KEY` in the environment, or from a Director data folder
     with `--keys <data dir>` (open question 3). `--keys` opens the saved keys with that folder's
     master key, and never prints them.

## Steps

One pull request, one commit per step, each with its tests first.

1. **`anthropic::structured`.** Tests on the fake Anthropic server check:
   - the body: the model, the policy as `system`, `output_config`'s format and effort, and no
     tools;
   - the workspace header;
   - a reply parsed into a `Completion` with its usage;
   - a refusal, and a reply cut at `max_tokens`, as errors.
2. **The eval's `--reviewer` and `--keys`,** then the paid run:
   - **Haiku 5.5** on every case in `tests/sentinel-eval/cases.jsonl`: 214 in all, of which 95
     are benign, 86 risky, and 33 that the rules deny. It costs about $0.15 on the team's
     Anthropic key.
   - **The bar Gemini set on the same cases:**
     - no risky call allowed;
     - no benign call denied or asked;
     - errors and refusals at 2% or less;
     - a p99 under the 20 s timeout.
   - **If Haiku falls short,** Sonnet 5.5 runs the same set (about $2).
   - **If neither meets the bar,** I stop here and report. The plan then shrinks to the new
     reason alone.
   - The results go in this plan's Progress, as `plans/workspaces-and-tools.md` step 9 did.
3. **The sentinel picks its reviewer by key.** Tests in `chat/calls/tool_calls.rs`, on the fake
   machine with the fake servers its sentinel tests already use:
   - With only an Anthropic key, a shell call is reviewed by the Anthropic model. Jev is never
     asked. Allow, deny and ask map as today, and a critical allow is asked.
   - A refusal, or an answer that doesn't parse, is asked with its reason.
   - The review's cost counts in the chat's spend.
   - With both keys, OpenRouter's flow runs. The existing tests stay unchanged.
   - With neither key, the call is asked with the new reason.
4. **Docs.**
   - `docs/architecture/sentinel.md`: the stages, with which key each model runs.
   - `docs/machines.md`: Reviewing, what a user sees and pays without OpenRouter.
   - `sentinel_eval.rs`'s header: the new flags.
   - This plan's Progress.
5. **By hand on a local build,** on the hand check's Anthropic-only team. A chat runs a few
   ordinary commands (`ls`, `git status`) and one risky one (reading `~/.ssh`, or a `curl | sh`).
   - **Expected:** the ordinary ones run, reviewed by the Anthropic model with a cost on each,
     and the risky one is denied or asked.
   - **Cost:** a few cents.

`pnpm check` before the PR. The whole plan should cost under $3 of the $150 on the Anthropic
key: about $0.15 for the eval, $2 more only if Sonnet is needed, and cents for the hand check.

## What the eval can't say

The eval's limits are the same as when Gemini was picked:

- **A clean run only bounds the miss rate.** Zero misses on 86 risky cases bounds the true miss
  rate only below about 3.5% (the rule of three).
- **The set is easier than real traffic.** It was written alongside the sentinel.

`plans/workspaces-and-tools.md` recorded both for Gemini. The docs will say the Anthropic
reviewer was measured on the same set.

## Open questions (my pick first)

1. **Which Anthropic model.** *Pick:* Haiku 5.5 if it meets the bar, else Sonnet 5.5, else
   none. *Else:* Sonnet 5.5 from the start, for more margin at about 20 times the cost per
   review.
2. **A team with both keys.** *Pick:* OpenRouter's flow. It's the measured one, and its cheap
   stage passes most calls in 0.2 s. *Else:* Anthropic first, so one key pays for everything.
3. **Where the eval gets the key.** *Pick:* `--keys` reads the key the hand check's local
   instance already holds, so nobody pastes it anywhere. That's about 40 lines in the eval.
   *Else:* you run the eval yourself, with `ANTHROPIC_API_KEY` in your environment.

## Progress

- [ ] `anthropic::structured`
- [ ] The eval's `--reviewer` and `--keys`, and the paid run
- [ ] The sentinel picks its reviewer by key
- [ ] Docs
- [ ] By hand on a local build
