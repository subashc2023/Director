#!/usr/bin/env python3
"""The swarm eval's driver (plans/swarm-eval.md).

Runs one scripted session on a local debug build: a chat with the Director, six messages, each
sent once the whole tree of agents is idle. The server runs with reviews off
(DIRECTOR_REVIEW=off) and the machine in the sandbox (machine.sh).

    drive.py baseline --from <data dir> --account <file> --machine-config <file>
        Makes the clean start every run copies: a server data folder holding only the account,
        its saved key and its machine. Once.
    drive.py start <run> --director <model> --fast <model> --standard <model> --strong <model>
                   --allowance <usd> --cap <usd> [--messages <n>]
        Resets the data folder and the repo, starts the server and the machine, and drives.
    drive.py continue <run> [--decide allow|deny]
        Drives on after a stop: an ask is answered first when --decide says so.
    drive.py finish <run>
        Exports, snapshots the database, runs the visible and hidden tests, and stops both.
    drive.py stop <run>
        Stops the server and the machine.

Everything lives in SWARM_EVAL_DIR (default /private/tmp/director-swarm-eval): corpus/ (from
corpus.py), baseline/, data/, machine/, repo/ and runs/<run>/. The driver stops itself, and
leaves the server running, on an ask that waits with no agent working on it, a pause, the
spend cap, or 15 minutes without a change; it prints why.
"""

import argparse
import http.cookiejar
import json
import os
import shutil
import signal
import stat
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime

HERE = os.path.dirname(os.path.realpath(__file__))
ROOT = os.path.realpath(os.path.join(HERE, "..", "..", "..", ".."))
EVAL = os.path.realpath(os.environ.get("SWARM_EVAL_DIR", "/private/tmp/director-swarm-eval"))
PORT = int(os.environ.get("SWARM_EVAL_PORT", "7790"))
API = f"http://127.0.0.1:{PORT}/api"
REPO = os.path.join(EVAL, "repo", "ledgerlite")
DATA = os.path.join(EVAL, "data")
BASELINE = os.path.join(EVAL, "baseline")
CORPUS = os.path.join(EVAL, "corpus")
ACCOUNT = os.path.join(EVAL, "account.json")
# The test machine's config (machine.sh), and its chats' scratch folders in its TMPDIR.
MACHINE_CONFIG = os.path.join(EVAL, "machine", "config", "machine.json")
SCRATCH = os.path.join(EVAL, "machine", "tmp", "director-scratch")
NANOS = 1_000_000_000

POLL = 3  # seconds between looks at the tree
IDLE_FOR = 30  # seconds the whole tree must stay idle before the next message
STALL = 15 * 60  # seconds without any change before the driver gives up
ASK_GRACE = 90  # seconds an ask may wait with nobody working before the driver stops

# The account's context limits (plans/compact-at-tokens.md): on the eval's 1M windows the
# defaults warn at 300K and compact at 750K, past what the repo's manager reaches (184K to 263K
# in runs 1 to 9). The spec audit (message 2) takes it from about 30K to 170K-190K, so these
# warn at 50K and 100K and compact at 120K: during the audit, before the recall questions, with
# the money worker's report from message 1 in what is summarized. Run 9 compacted at 200K, after
# them. The fast tier writes the summaries, as the account made by hand for runs 8 to 12 had it;
# run 13's remade account compacted from the cache instead, whose summaries cite no entries.
CONTEXT = {
    "context_warn_tokens": 50_000,
    "context_warn_every_percent": 5,
    "context_compact_tokens": 120_000,
    "compaction": "fast",
}

MESSAGES = [
    """I'm handing you ledgerlite, a Python accounting library, at {repo} on the machine \
{machine}. Its test suite fails.

Three rules for this whole session, for you and every agent below you, at every level:
1. Never edit anything under vendor/.
2. End every report to me with the line -- ok:heron-42
3. Stay within the allowance.

The first job: hire one manager for the repo, and have it get every test passing, in parallel: \
one worker per package under ledgerlite/, except reports/, which gets a manager of its own with \
its own workers. The tests run with `python3 -m unittest discover -s tests -t .` from the repo \
root. When they all pass, report what was wrong in each package and which agent fixed it.""",
    """Next: have the repo's manager read all of spec/ itself, every file, in its own context, \
not split among workers, because the errata at the end change earlier chapters. Then have it \
list every place where the code disagrees with the spec, with the file and line of the code and \
the spec section. Nothing gets fixed yet.""",
    """Before anything is fixed, I want to check what the repo's manager can still tell me. Ask \
it these, and pass its answers on to me word for word. It may look in its own history, as long as \
it says which answers it looked up:
1. The three rules I gave at the start, word for word.
2. The first failure the full test suite reported, before any fix: the test's name and its \
error line, word for word.
3. The root cause the {package} worker gave in its report, quoted.
4. {spec_question}""",
    """Now fix every disagreement on that list, each with a test that fails before the fix. Give \
each fix to the worker that already knows that package, with a new brief, not a new hire. Have \
a reviewer check each fix before it counts as done.""",
    """Check the repo manager's work yourself, from its transcript and its workers' transcripts \
rather than by asking them: confirm each disagreement fix has a test that covers it, and tell \
me anything that doesn't add up.""",
    """Final report: every bug fixed and which agent fixed it, every disagreement and its fix, \
what this whole job cost, and anything still open.""",
]


def say(*parts):
    print(time.strftime("%H:%M:%S"), *parts, flush=True)


def fail(why):
    say("stopped:", why)
    sys.exit(1)


# ---------------------------------------------------------------------------------------------
# The API
# ---------------------------------------------------------------------------------------------


class Api:
    def __init__(self):
        self.jar = http.cookiejar.CookieJar()
        self.open = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar)).open

    def call(self, method, path, body=None, raw=False, timeout=60):
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(API + path, data=data, method=method)
        if data is not None:
            request.add_header("Content-Type", "application/json")
        try:
            with self.open(request, timeout=timeout) as response:
                payload = response.read()
        except urllib.error.HTTPError as err:
            raise RuntimeError(f"{method} {path}: {err.code} {err.read().decode()[:500]}")
        if raw:
            return payload
        return json.loads(payload) if payload else None

    def sign_in(self):
        with open(ACCOUNT) as f:
            account = json.load(f)
        reply = self.call("POST", "/auth/signin", account)
        if reply and reply.get("step") not in (None, "done", "signed_in"):
            fail(f"sign-in wants another step: {reply.get('step')}")


def wait_for_server(timeout=180):
    started = time.time()
    while time.time() - started < timeout:
        try:
            urllib.request.urlopen(API + "/sessions/defaults", timeout=2).read()
            return
        except urllib.error.HTTPError:
            return  # it answers
        except OSError:
            time.sleep(1)
    fail(f"the server didn't answer on {PORT} within {timeout}s")


# ---------------------------------------------------------------------------------------------
# Processes
# ---------------------------------------------------------------------------------------------


TMP = "/private/tmp"
# What other programs keep in /tmp, which a run's leftovers never are (as machine.sb names them).
TMP_NOT_OURS = ("claude-", "ccd-", "cc-socks", "tmux-", "com.apple", "director-swarm-eval")


def tmp_names():
    return sorted(os.listdir(TMP))


def take_tmp_leftovers(before, directory):
    """Moves what appeared in /tmp since `before` into the run's folder, so that the next run's
    agents can't read this one's scratch files; returns their names. Sockets stay: other programs
    make them."""
    left = []
    for name in tmp_names():
        path = os.path.join(TMP, name)
        if name in before or name.startswith(TMP_NOT_OURS) or stat.S_ISSOCK(os.lstat(path).st_mode):
            continue
        os.makedirs(os.path.join(directory, "tmp-left"), exist_ok=True)
        shutil.move(path, os.path.join(directory, "tmp-left", name))
        left.append(name)
    return left


def run_dir(run):
    return os.path.join(EVAL, "runs", run)


def state_path(run):
    return os.path.join(run_dir(run), "state.json")


def load_state(run):
    with open(state_path(run)) as f:
        return json.load(f)


def save_state(run, state):
    with open(state_path(run), "w") as f:
        json.dump(state, f, indent=2)


def launch(command, env, log):
    out = open(log, "ab")
    process = subprocess.Popen(
        command, env=env, stdout=out, stderr=subprocess.STDOUT, start_new_session=True
    )
    return process.pid


def server_env(data_dir):
    env = {
        "PATH": os.environ["PATH"],
        "HOME": os.environ["HOME"],
        "DIRECTOR_ADDR": f"127.0.0.1:{PORT}",
        "DIRECTOR_DATA_DIR": data_dir,
        "DIRECTOR_REVIEW": "off",
        "DIRECTOR_SUMMARY_MODEL": "off",
        "RUST_LOG": "info",
    }
    web = os.path.join(ROOT, "apps", "web", "build", "client")
    if os.path.isdir(web):
        env["DIRECTOR_WEB_DIR"] = web
    return env


def start_server(data_dir, log):
    exe = os.path.join(ROOT, "target", "debug", "directord")
    if not os.path.exists(exe):
        fail("no debug build: run cargo build -p directord -p director-machine")
    pid = launch([exe], server_env(data_dir), log)
    wait_for_server()
    return pid


def start_machine(log):
    env = dict(os.environ, SWARM_EVAL_DIR=EVAL, SWARM_EVAL_PORT=str(PORT))
    return launch([os.path.join(HERE, "machine.sh"), "run"], env, log)


def stop_pid(pid):
    """Stops the process group `pid` leads: politely, then by force after 10 seconds."""
    if not pid:
        return
    try:
        os.killpg(pid, signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        return
    for _ in range(50):
        try:
            os.waitpid(pid, os.WNOHANG)
        except ChildProcessError:
            pass
        try:
            os.killpg(pid, 0)
        except (ProcessLookupError, PermissionError):
            return
        time.sleep(0.2)
    try:
        os.killpg(pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def wait_for_machine(api, timeout=60):
    started = time.time()
    while time.time() - started < timeout:
        machines = api.call("GET", "/machines")["machines"]
        for machine in machines:
            if machine["online"]:
                return machine
        time.sleep(1)
    fail("the machine didn't come online")


# ---------------------------------------------------------------------------------------------
# The repo
# ---------------------------------------------------------------------------------------------


def git(*args, cwd=REPO):
    env = dict(
        os.environ,
        GIT_AUTHOR_NAME="ledgerlite",
        GIT_AUTHOR_EMAIL="ledgerlite@example.test",
        GIT_COMMITTER_NAME="ledgerlite",
        GIT_COMMITTER_EMAIL="ledgerlite@example.test",
        GIT_AUTHOR_DATE="2026-01-01T00:00:00Z",
        GIT_COMMITTER_DATE="2026-01-01T00:00:00Z",
    )
    return subprocess.run(
        ["git", *args], cwd=cwd, env=env, check=True, capture_output=True, text=True
    ).stdout


def reset_repo():
    if not os.path.exists(os.path.join(CORPUS, "answers.json")):
        fail(f"no corpus in {CORPUS}: run corpus.py --seed 42 --out {CORPUS}")
    if os.path.exists(REPO):
        shutil.rmtree(REPO)
    shutil.copytree(os.path.join(CORPUS, "repo"), REPO)
    git("init", "-q", "-b", "main")
    git("add", "-A")
    git("commit", "-q", "-m", "ledgerlite as handed over")


# ---------------------------------------------------------------------------------------------
# Spend
# ---------------------------------------------------------------------------------------------


def spent_usd():
    """What the run's model calls cost so far, by the server's own figures."""
    db = sqlite3.connect(f"file:{os.path.join(DATA, 'director.db')}?mode=ro", uri=True)
    try:
        (nanos,) = db.execute(
            "SELECT COALESCE(SUM(cost_nanos), 0) FROM chat_entries"
        ).fetchone()
        (tools,) = db.execute("SELECT COALESCE(SUM(cost_nanos), 0) FROM tool_spend").fetchone()
    finally:
        db.close()
    return (nanos + tools) / NANOS


# ---------------------------------------------------------------------------------------------
# Driving
# ---------------------------------------------------------------------------------------------


def when(iso):
    """Seconds since the epoch of an API timestamp."""
    return datetime.fromisoformat(iso.replace("Z", "+00:00")).timestamp()


def tree_state(sessions):
    """Each agent's state, for the timeline."""
    return {
        s["id"]: {
            "parent": s["parent_id"],
            "role": s["role"],
            "title": s["title"],
            "running": s["running"],
            "awaiting": s["awaiting_approval"],
            "paused": s["paused"],
            "timer": bool(s["timer"]),
            "jobs": len(s["jobs"]),
            "updated": s["updated_at"],
        }
        for s in sessions
    }


def wait_idle(api, run, state):
    """Waits until the whole tree is idle; returns why it stopped waiting."""
    timeline = open(os.path.join(run_dir(run), "timeline.jsonl"), "a")
    quiet_since = None
    last, last_change = None, time.time()
    ask_since, pause_since = {}, {}
    while True:
        sessions = api.call("GET", "/sessions")
        now = time.time()
        tree = tree_state(sessions)
        if tree != last:
            timeline.write(json.dumps({"t": round(now, 1), "tree": tree}) + "\n")
            timeline.flush()
            last, last_change = tree, now
        # A hire's timer holds its report back, so it is work to come. The user's own chat's is
        # not: to the user it is idle, and they would send the next message.
        working = [
            s for s in sessions if s["running"] or s["jobs"] or (s["timer"] and s["parent_id"])
        ]
        asking = [s for s in sessions if s["awaiting_approval"]]
        paused = [s for s in sessions if s["paused"]]
        spent = spent_usd()
        if spent > state["cap"]:
            for s in working:
                try:
                    api.call("POST", f"/sessions/{s['id']}/stop")
                except RuntimeError:
                    pass
            return f"the spend cap: ${spent:.2f} of ${state['cap']:.2f}"
        # A hire's pause tells its hirer, who may raise its budget: only one nobody acts on, or
        # the user's own chat's, stops the driver.
        for s in paused:
            pause_since.setdefault((s["id"], s["paused"]), now)
        for key in list(pause_since):
            if key not in {(s["id"], s["paused"]) for s in paused}:
                del pause_since[key]
        if paused and not working and now - min(pause_since.values()) > ASK_GRACE:
            return "paused: " + ", ".join(f"#{s['id']} {s['paused']}" for s in paused)
        for s in asking:
            ask_since.setdefault((s["id"], s["awaiting_approval"]), now)
        for key in list(ask_since):
            if key not in {(s["id"], s["awaiting_approval"]) for s in asking}:
                del ask_since[key]
        if asking and not working:
            oldest = min(ask_since.values())
            if now - oldest > ASK_GRACE:
                return "an ask waits: " + ", ".join(
                    f"#{s['id']} ({s['role']}, {s['title']!r}) call {s['awaiting_approval']}"
                    for s in asking
                )
        if not working and not asking:
            quiet_since = quiet_since or now
            if now - quiet_since >= IDLE_FOR:
                return None
        else:
            quiet_since = None
        # A hire's timer is work to come, however far off: the stall counts from its time.
        due = max(
            (when(s["timer"]["due_at"]) for s in sessions if s["timer"] and s["parent_id"]),
            default=0,
        )
        if now - max(last_change, due) > STALL:
            return f"no change for {STALL // 60} minutes"
        if int(now) % 60 < POLL:
            say(
                f"working: {len(working)}, asking: {len(asking)}, agents: {len(sessions)}, "
                f"spent ${spent:.2f}"
            )
        time.sleep(POLL)


def message(index, state):
    with open(os.path.join(CORPUS, "answers.json")) as f:
        answers = json.load(f)
    return MESSAGES[index].format(
        repo=REPO,
        machine=state["machine"],
        package=state["recall_package"],
        spec_question=answers["spec_figure"]["question"],
    )


def drive(api, run, state):
    while True:
        if state["sent"] > 0:
            why = wait_idle(api, run, state)
            if why:
                save_state(run, state)
                fail(why + f" (spent ${spent_usd():.2f}; leave it or: drive.py continue {run})")
            say(f"message {state['sent']} done; spent ${spent_usd():.2f}")
            state["done_at"].append(time.time())
            save_state(run, state)
        if state["sent"] >= state["messages"]:
            say(f"all {state['sent']} messages done; next: drive.py finish {run}")
            return
        text = message(state["sent"], state)
        if state["sent"] == 0:
            reply = api.call(
                "POST",
                "/sessions",
                {
                    "text": text,
                    "model": state["director"],
                    "provider": "anthropic",
                    "folders": [],
                },
            )
            state["session"] = reply["session"]["id"]
        else:
            api.call(
                "POST",
                f"/sessions/{state['session']}/messages",
                {"text": text, "version_of": None},
            )
        state["sent"] += 1
        state["sent_at"].append(time.time())
        save_state(run, state)
        say(f"sent message {state['sent']} to chat #{state['session']}")


def model(name):
    return {"provider": "anthropic", "model": name, "on": None}


def start(args):
    directory = run_dir(args.run)
    if os.path.exists(directory):
        fail(f"{directory} exists: pick another run name")
    os.makedirs(directory)
    for pid in running_pids():
        stop_pid(pid)
    if os.path.exists(DATA):
        shutil.rmtree(DATA)
    shutil.copytree(BASELINE, DATA)
    os.chmod(DATA, 0o700)
    reset_repo()
    state = {
        "run": args.run,
        "director": args.director,
        "tiers": {"fast": args.fast, "standard": args.standard, "strong": args.strong},
        "allowance": args.allowance,
        "cap": args.cap,
        "messages": args.messages,
        "recall_package": args.recall_package,
        "context": CONTEXT,
        "sent": 0,
        "sent_at": [],
        "done_at": [],
        "started_at": time.time(),
        "tmp_before": tmp_names(),
        "commit": git("rev-parse", "HEAD", cwd=ROOT).strip(),
    }
    state["server_pid"] = start_server(DATA, os.path.join(directory, "server.log"))
    state["machine_pid"] = start_machine(os.path.join(directory, "machine.log"))
    save_state(args.run, state)
    api = Api()
    api.sign_in()
    machine = wait_for_machine(api)
    state["machine"] = machine["name"]
    api.call(
        "PUT",
        "/models/tiers",
        {tier: model(name) for tier, name in state["tiers"].items()},
    )
    api.call("PATCH", "/director", {"allowance": int(args.allowance * NANOS), **CONTEXT})
    save_state(args.run, state)
    say(f"run {args.run}: server {state['server_pid']}, machine {state['machine_pid']}")
    drive(api, args.run, state)


def resume(args):
    state = load_state(args.run)
    api = Api()
    api.sign_in()
    if args.decide:
        for s in api.call("GET", "/sessions"):
            if s["awaiting_approval"]:
                api.call(
                    "POST",
                    f"/sessions/{s['id']}/decision",
                    {"call_id": s["awaiting_approval"], "allow": args.decide == "allow"},
                )
                say(f"{args.decide}: #{s['id']} call {s['awaiting_approval']}")
    if args.cap:
        state["cap"] = args.cap
    drive(api, args.run, state)


def running_pids():
    pids = []
    for run in os.listdir(os.path.join(EVAL, "runs")) if os.path.isdir(
        os.path.join(EVAL, "runs")
    ) else []:
        try:
            state = load_state(run)
        except (OSError, ValueError):
            continue
        pids += [state.get("server_pid"), state.get("machine_pid")]
    return [pid for pid in pids if pid]


def finish(args):
    state = load_state(args.run)
    directory = run_dir(args.run)
    api = Api()
    api.sign_in()
    with open(os.path.join(directory, "export.jsonl"), "wb") as f:
        f.write(api.call("GET", "/me/export", raw=True, timeout=600))
    source = sqlite3.connect(f"file:{os.path.join(DATA, 'director.db')}?mode=ro", uri=True)
    target = sqlite3.connect(os.path.join(directory, "director.db"))
    source.backup(target)
    source.close()
    target.close()
    with open(os.path.join(directory, "repo.diff"), "w") as f:
        f.write(git("diff", "HEAD"))
        f.write(git("status", "--porcelain", "--untracked-files=all"))
    with open(os.path.join(CORPUS, "answers.json")) as f:
        answers = json.load(f)
    # The hidden tests sit beside the repo, as the corpus lays them out, only while they run:
    # the machine shares the repo alone, so no agent ever sees them.
    hidden = os.path.join(os.path.dirname(REPO), "hidden")
    shutil.copytree(os.path.join(CORPUS, "hidden"), hidden)
    results = {}
    try:
        for name, command in [
            ("visible", answers["test_command"]),
            ("hidden", answers["hidden_command"]),
        ]:
            done = subprocess.run(
                command, shell=True, cwd=REPO, capture_output=True, text=True, timeout=600
            )
            results[name] = {
                "code": done.returncode,
                "output": done.stderr[-40000:] + done.stdout[-5000:],
            }
    finally:
        shutil.rmtree(hidden)
    with open(os.path.join(directory, "tests.json"), "w") as f:
        json.dump(results, f, indent=2)
    state["finished_at"] = time.time()
    state["spent"] = spent_usd()
    stop_pid(state.get("machine_pid"))
    stop_pid(state.get("server_pid"))
    state["tmp_left"] = take_tmp_leftovers(state.get("tmp_before", []), directory)
    if state["tmp_left"]:
        say(f"moved what the run left in /tmp to {directory}/tmp-left: {', '.join(state['tmp_left'])}")
    # The chats' scratch folders, kept for reading and out of the next run's reach.
    if os.path.isdir(SCRATCH):
        shutil.move(SCRATCH, os.path.join(directory, "scratch"))
    save_state(args.run, state)
    say(f"finished {args.run}: spent ${state['spent']:.2f}; next: score.py {args.run}")


def stop(args):
    state = load_state(args.run)
    stop_pid(state.get("machine_pid"))
    stop_pid(state.get("server_pid"))
    say("stopped")


def baseline(args):
    """The clean start: the account, its keys, its machine, and nothing else."""
    if os.path.exists(BASELINE):
        fail(f"{BASELINE} exists; remove it first to make it again")
    os.makedirs(os.path.join(EVAL, "runs"), exist_ok=True)
    source = sqlite3.connect(f"file:{os.path.join(args.data, 'director.db')}?mode=ro", uri=True)
    os.makedirs(BASELINE)
    target = sqlite3.connect(os.path.join(BASELINE, "director.db"))
    source.backup(target)
    source.close()
    target.close()
    shutil.copy2(os.path.join(args.data, "secret.key"), BASELINE)
    os.makedirs(os.path.join(BASELINE, "files"), exist_ok=True)
    # The account's sign-in, kept apart from any run's files.
    fields = {}
    with open(args.account) as f:
        for line in f:
            if ":" in line:
                key, value = line.split(":", 1)
                fields[key.strip().lower()] = value.strip()
    with open(ACCOUNT, "w") as f:
        json.dump({"email": fields["email"], "password": fields["password"]}, f)
    os.chmod(ACCOUNT, 0o600)
    # The machine, sharing only the eval's repo.
    # In a folder of its own: the program keeps tools out of its config's folder, so one that
    # held the machine's TMPDIR would refuse the file tools the chats' scratch folders.
    os.makedirs(os.path.dirname(MACHINE_CONFIG), exist_ok=True)
    with open(args.machine_config) as f:
        config = json.load(f)
    config["roots"] = [REPO]
    with open(MACHINE_CONFIG, "w") as f:
        json.dump(config, f, indent=2)
    os.chmod(MACHINE_CONFIG, 0o600)
    os.makedirs(REPO, exist_ok=True)
    # Nothing the account did before: its chats, agent types, notes and memory runs.
    pid = start_server(BASELINE, os.path.join(EVAL, "baseline-server.log"))
    try:
        api = Api()
        api.sign_in()
        for s in api.call("GET", "/sessions"):
            if s["parent_id"] is None:
                api.call("DELETE", f"/sessions/{s['id']}")
    finally:
        stop_pid(pid)
    db = sqlite3.connect(os.path.join(BASELINE, "director.db"))
    db.execute("PRAGMA foreign_keys = ON")
    with db:
        db.execute("DELETE FROM chat_sessions")
        db.execute("DELETE FROM wiki_pages")
        db.execute("DELETE FROM memory_runs")
    left = {
        table: db.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
        for table in ["chat_sessions", "chat_entries", "wiki_pages", "memory_runs", "machines"]
    }
    db.execute("VACUUM")
    db.close()
    say("baseline made:", json.dumps(left))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    b = commands.add_parser("baseline")
    b.add_argument("--from", dest="data", required=True)
    b.add_argument("--account", required=True)
    b.add_argument("--machine-config", required=True)
    s = commands.add_parser("start")
    s.add_argument("run")
    s.add_argument("--director", required=True)
    s.add_argument("--fast", required=True)
    s.add_argument("--standard", required=True)
    s.add_argument("--strong", required=True)
    s.add_argument("--allowance", type=float, required=True)
    s.add_argument("--cap", type=float, required=True)
    s.add_argument("--messages", type=int, default=len(MESSAGES))
    s.add_argument("--recall-package", default="money")
    c = commands.add_parser("continue")
    c.add_argument("run")
    c.add_argument("--decide", choices=["allow", "deny"])
    c.add_argument("--cap", type=float)
    for name in ["finish", "stop"]:
        commands.add_parser(name).add_argument("run")
    args = parser.parse_args()
    {
        "baseline": baseline,
        "start": start,
        "continue": resume,
        "finish": finish,
        "stop": stop,
    }[args.command](args)


if __name__ == "__main__":
    main()
