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
`/private/tmp` when it restarts: the baseline, with the account's saved key, is then made again.

```sh
cargo build -p directord -p director-machine
python3 corpus.py --seed 42 --out /private/tmp/director-swarm-eval/corpus
./machine.sh check
# Once: the account, its key and its machine, from a local instance set up by hand.
python3 drive.py baseline --from <data dir> --account <file> --machine-config <machine.json>
python3 drive.py start run1 --director claude-haiku-5-5 --fast claude-haiku-5-5 \
  --standard claude-haiku-5-5 --strong claude-haiku-5-5 --allowance 2 --cap 12
python3 drive.py finish run1
python3 score.py run1
```

The driver stops, leaving the server running, on an ask nobody is working on, a pause, the
spend cap, or 15 minutes without a change. `drive.py continue run1 [--decide allow|deny]` goes
on; `drive.py stop run1` stops the server and the machine.
