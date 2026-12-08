# The swarm eval

One scripted session on a local debug build: a chat with the Director hands a swarm of agents a
generated Python library, `ledgerlite`, with failing tests and a 600K-token spec, in six
messages. Then each run is read transcript by transcript (`plans/swarm-eval.md`). It costs
money: every model call goes to the account's Anthropic key.

- `corpus.py`: the repo, its hidden tests and the known answers, from a seed.
- `machine.sb`, `machine.sh`: the test machine in a macOS sandbox. It writes only in the repo
  and its own folder, reads nothing in your home folder, and reaches only the local server.
  `machine.sh check` probes each of those.
- `drive.py`: the server (with `DIRECTOR_REVIEW=off`) and the machine, the six messages, the
  export.
- `score.py`: the scorecard.

Everything lives in `SWARM_EVAL_DIR` (default `/private/tmp/director-swarm-eval`). macOS empties
`/private/tmp` when it restarts: `drive.py baseline` then makes the account and its machine
again. The key is not there to lose: the server takes it from the shell
(`SWARM_EVAL_ANTHROPIC_KEY`, else `ANTHROPIC_API_KEY`, and `ANTHROPIC_WORKSPACE_ID` for a key
that isn't one workspace's) as its own, and the eval's account, the first, uses it.

```sh
cargo build -p directord -p director-machine
python3 corpus.py --seed 42 --out /private/tmp/director-swarm-eval/corpus
./machine.sh check
# Once, and after a restart: the account and its machine.
python3 drive.py baseline
python3 drive.py start run1 --director claude-haiku-5-5 --fast claude-haiku-5-5 \
  --standard claude-haiku-5-5 --strong claude-haiku-5-5 --allowance 2 --cap 12
python3 drive.py finish run1
python3 score.py run1
```

The driver stops, leaving the server running, on an ask nobody is working on, a pause, the
spend cap, or 15 minutes without a change. `drive.py continue run1 [--decide allow|deny]` goes
on; `drive.py stop run1` stops the server and the machine.

## The company eval

The same driver, sandbox and scorer on a second script (`plans/company-eval.md`): a company of
five projects around `ledgerlite`, and fourteen messages in which the human gives five rules and
six decisions, changes two of them, and adds a sixth project. Two of the messages go while the
tree is still working.

- `company.py`: the company, its hidden tests and the known answers, from a seed. `company/`
  holds its templates, `company_script.py` the messages and what the scorer looks for.
- `score_company.py`: the scorecard's lines for it. `score.py` calls it for a run of this script.

```sh
python3 company.py --seed 42 --out /private/tmp/director-swarm-eval/company
./machine.sh check
python3 drive.py start c1 --script company --director claude-haiku-5-5 --fast claude-haiku-5-5 \
  --standard claude-haiku-5-5 --strong claude-haiku-5-5 --allowance 2 --cap 5
python3 drive.py finish c1
python3 score.py c1
```

That is the plan's run 1, on Haiku throughout; its Cost table has each run's estimate and cap.
`--messages 1` sends the first message alone. `start` refuses a company that another version of
the generator made: remove it and generate it again. A run may stop early at an ask, such as
the Director saving the user's rules in its agents note. `drive.py continue c1 --decide allow`
answers as the user would and drives on.

After a hidden test is fixed, generate the company again (the company itself must come out the
same), then `python3 drive.py retest c1` runs the tests on the company the run kept, and
`score.py c1` scores it again.

## The tests

None of these calls a model or costs anything:

```sh
python3 corpus_test.py    # the swarm eval's generator
python3 company_test.py   # the company's generator, about two minutes
python3 drive_test.py     # the scripts, and when a message goes
python3 score_test.py     # the company eval's scorecard, on a made-up run
```
