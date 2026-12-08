#!/usr/bin/env python3
"""Checks of the driver (drive.py) that need no server: its scripts, when a message goes, and
the folder it hands the machine. In a temporary folder.

    python3 crates/directord/tests/swarm-eval/drive_test.py
"""

import hashlib
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
TMP = tempfile.mkdtemp(prefix="drive-test-")
os.environ["SWARM_EVAL_DIR"] = TMP
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True

import company_script  # noqa: E402
import drive  # noqa: E402

# The swarm eval's six messages and context limits as runs 13 to 15 had them: a change to either
# makes a run no longer comparable with those, so it must be meant.
SWARM_MESSAGES = "50727c3b93f716e3c262fc09e66cc5dfcf8ace68ffb861ed796a23bd099f9199"
SWARM_CONTEXT = {
    "context_warn_tokens": 50_000,
    "context_warn_every_percent": 5,
    "context_compact_tokens": 120_000,
    "compaction": "fast",
}


def agent(sid, parent=None, running=False, jobs=(), timer=None, awaiting=None, paused=None):
    return {
        "id": sid,
        "parent_id": parent,
        "role": "worker" if parent else None,
        "title": "agent %d" % sid,
        "running": running,
        "awaiting_approval": awaiting,
        "paused": paused,
        "timer": timer,
        "jobs": list(jobs),
        "updated_at": "2026-12-04T10:00:00Z",
    }


class FakeApi:
    """Answers GET /sessions with each tree in turn, then the last one for a while, then gives up:
    no test waits without an end."""

    def __init__(self, *trees, limit=200):
        self.trees = list(trees)
        self.calls = 0
        self.limit = limit
        self.posts = []

    def call(self, method, path, body=None, **_):
        if method != "GET":
            self.posts.append((method, path, body))
            return None
        self.calls += 1
        if self.calls > self.limit:
            raise AssertionError("the driver is still waiting after %d looks" % self.limit)
        return self.trees[min(self.calls - 1, len(self.trees) - 1)]


def tearDownModule():
    shutil.rmtree(TMP, ignore_errors=True)


class ScriptsTest(unittest.TestCase):
    def test_the_swarm_evals_messages_are_todays(self):
        text = "\n---\n".join(drive.MESSAGES)
        self.assertEqual(hashlib.sha256(text.encode()).hexdigest(), SWARM_MESSAGES)
        script = drive.swarm_script()
        self.assertEqual([m["text"] for m in script["messages"]], drive.MESSAGES)
        self.assertEqual([m["when"] for m in script["messages"]], ["idle"] * 6)
        self.assertEqual(script["context"], SWARM_CONTEXT)
        self.assertEqual(script["folder"], os.path.join(drive.EVAL, "repo", "ledgerlite"))

    def test_a_run_made_before_there_were_two_scripts_is_the_swarm_evals(self):
        self.assertEqual(drive.script_of({"run": "run15"})["name"], "swarm")
        self.assertEqual(drive.script_of({"script": "swarm"})["name"], "swarm")

    def test_the_company_evals_messages(self):
        values = company_script.values(42)
        os.makedirs(drive.COMPANY_CORPUS, exist_ok=True)
        with open(os.path.join(drive.COMPANY_CORPUS, "answers.json"), "w") as f:
            json.dump({"messages": company_script.messages(values)}, f)
        script = drive.script_of({"script": "company"})
        self.assertEqual(len(script["messages"]), 14)
        self.assertEqual([m["n"] for m in script["messages"] if m["when"] == "midflight"], [4, 9])
        self.assertEqual(script["context"]["context_compact_tokens"], 80_000)
        self.assertEqual(script["context"]["context_warn_tokens"], 40_000)
        state = {"machine": "eval-mac"}
        first = drive.message(0, state, script)
        self.assertIn("Everything is in %s on the machine eval-mac." % drive.COMPANY, first)
        for index in range(14):
            text = drive.message(index, state, script)
            self.assertNotIn("{company}", text)
            self.assertNotIn("{machine}", text)
        # JSON in a message is left as it is.
        self.assertIn('{"minor": 11900, "currency": "EUR"}', drive.message(1, state, script))


class WhenAMessageGoesTest(unittest.TestCase):
    def setUp(self):
        self.saved = (drive.POLL, drive.IDLE_FOR, drive.spent_usd)
        drive.POLL, drive.IDLE_FOR, drive.spent_usd = 0, 0, lambda: 0.0
        os.makedirs(drive.run_dir("r"), exist_ok=True)

    def tearDown(self):
        drive.POLL, drive.IDLE_FOR, drive.spent_usd = self.saved

    def state(self, since_last):
        return {"cap": 10.0, "sent_at": [time.time() - since_last]}

    def test_a_hire_waiting_on_a_timer_is_work_to_come_but_the_users_chat_is_not(self):
        timer = {"due_at": "2026-12-04T10:05:00Z"}
        self.assertEqual(drive.at_work([agent(1, timer=timer)]), [])
        self.assertEqual(len(drive.at_work([agent(1), agent(2, parent=1, timer=timer)])), 1)

    def test_midflight_needs_two_hires_at_work_and_two_minutes(self):
        two = [agent(1, running=True), agent(2, parent=1, running=True), agent(3, parent=1, jobs=[7])]
        one = [agent(1, running=True), agent(2, parent=1, running=True), agent(3, parent=1)]
        timers = [agent(1), agent(2, parent=1, timer={"due_at": "x"}), agent(3, parent=1, timer={"due_at": "x"})]
        self.assertTrue(drive.midflight_ready(two, 120))
        self.assertFalse(drive.midflight_ready(two, 119))
        self.assertFalse(drive.midflight_ready(one, 600))
        self.assertFalse(drive.midflight_ready(timers, 600))

    def test_a_midflight_message_goes_while_the_tree_works(self):
        busy = [agent(1, running=True), agent(2, parent=1, running=True), agent(3, parent=1, running=True)]
        self.assertEqual(drive.wait(FakeApi(busy), "r", self.state(300), midflight=True), (None, True))

    def test_a_midflight_message_goes_at_idle_when_the_tree_got_there_first(self):
        one_busy = [agent(1, running=True), agent(2, parent=1, running=True)]
        idle = [agent(1), agent(2, parent=1)]
        api = FakeApi(one_busy, one_busy, idle)
        self.assertEqual(drive.wait(api, "r", self.state(300), midflight=True), (None, False))
        self.assertGreaterEqual(api.calls, 3)

    def test_an_idle_message_waits_for_the_whole_tree(self):
        busy = [agent(1, running=True), agent(2, parent=1, running=True), agent(3, parent=1, running=True)]
        idle = [agent(1), agent(2, parent=1), agent(3, parent=1)]
        api = FakeApi(busy, busy, busy, idle)
        self.assertEqual(drive.wait(api, "r", self.state(300)), (None, False))
        self.assertEqual(api.calls, 4)

    def test_the_spend_cap_stops_the_driver_and_the_agents(self):
        drive.spent_usd = lambda: 10.5
        busy = [agent(1, running=True), agent(2, parent=1, running=True)]
        api = FakeApi(busy)
        why, working = drive.wait(api, "r", self.state(300), midflight=True)
        self.assertIn("the spend cap", why)
        self.assertFalse(working)
        self.assertEqual(sorted(path for _, path, _ in api.posts), ["/sessions/1/stop", "/sessions/2/stop"])


class TheFolderTest(unittest.TestCase):
    def setUp(self):
        self.corpus = os.path.join(TMP, "made")
        os.makedirs(os.path.join(self.corpus, "company", "client"))
        with open(os.path.join(self.corpus, "company", "client", "a.py"), "w") as f:
            f.write("A = 1\n")
        with open(os.path.join(self.corpus, "answers.json"), "w") as f:
            f.write("{}")
        self.script = dict(drive.swarm_script(), name="company", corpus=self.corpus, source="company",
                           folder=drive.COMPANY, handed_over="the company as handed over")
        os.makedirs(os.path.dirname(drive.MACHINE_CONFIG), exist_ok=True)
        with open(drive.MACHINE_CONFIG, "w") as f:
            json.dump({"server": "http://127.0.0.1:7790", "machine_id": 1, "token": "t-123", "roots": [drive.REPO]}, f)

    def tearDown(self):
        shutil.rmtree(self.corpus)

    def test_the_folder_is_the_generators_as_one_repository(self):
        os.makedirs(drive.REPO)
        with open(os.path.join(drive.REPO, "left.py"), "w") as f:
            f.write("the other script's\n")
        drive.reset_folder(self.script)
        self.assertFalse(os.path.exists(drive.REPO))
        with open(os.path.join(drive.COMPANY, "client", "a.py")) as f:
            self.assertEqual(f.read(), "A = 1\n")
        log = subprocess.run(["git", "log", "--format=%s"], cwd=drive.COMPANY, capture_output=True, text=True, check=True)
        self.assertEqual(log.stdout.strip(), "the company as handed over")
        status = subprocess.run(["git", "status", "--porcelain"], cwd=drive.COMPANY, capture_output=True, text=True, check=True)
        self.assertEqual(status.stdout, "")
        # A second run starts from the same: what the first left is gone.
        with open(os.path.join(drive.COMPANY, "client", "a.py"), "w") as f:
            f.write("A = 2\n")
        drive.reset_folder(self.script)
        with open(os.path.join(drive.COMPANY, "client", "a.py")) as f:
            self.assertEqual(f.read(), "A = 1\n")

    def test_a_company_from_another_version_of_the_generator_is_not_todays(self):
        import company

        self.assertTrue(drive.made_by_this_generator(drive.swarm_script()))
        self.assertFalse(drive.made_by_this_generator(self.script))  # its answers don't say
        for made_by, todays in (("0" * 64, False), (company.fingerprint(), True)):
            with open(os.path.join(self.corpus, "answers.json"), "w") as f:
                json.dump({"generator": made_by}, f)
            self.assertEqual(drive.made_by_this_generator(self.script), todays)

    def test_the_run_keeps_the_company_as_the_agents_left_it(self):
        drive.reset_folder(self.script)
        os.makedirs(os.path.join(drive.COMPANY, "client", "__pycache__"))
        with open(os.path.join(drive.COMPANY, "client", "AGENTS.md"), "w") as f:
            f.write("a team's notes\n")
        run = os.path.join(TMP, "kept-run")
        os.makedirs(os.path.join(run, "company"))
        with open(os.path.join(run, "company", "stale.md"), "w") as f:
            f.write("from an earlier finish\n")
        drive.keep_company(drive.COMPANY, run)
        kept = sorted(
            os.path.relpath(os.path.join(folder, name), os.path.join(run, "company"))
            for folder, _, names in os.walk(os.path.join(run, "company")) for name in names
        )
        self.assertEqual(kept, ["client/AGENTS.md", "client/a.py"])
        self.assertFalse(os.path.exists(os.path.join(run, "company", "client", "__pycache__")))

    def test_a_kept_company_is_tested_again_where_it_was_kept(self):
        kept = os.path.join(TMP, "kept-company")
        os.makedirs(os.path.join(kept, "client", "tests"))
        for name, text in (("__init__.py", ""), ("test_a.py", "import unittest\n\n\nclass A(unittest.TestCase):\n    def test_a(self):\n        pass\n")):
            with open(os.path.join(kept, "client", "tests", name), "w") as f:
                f.write(text)
        found = drive.company_tests(kept)["projects"]
        # The client's own tests ran in the kept company; the company the machine shares has none.
        self.assertEqual(found["client"]["visible"]["passed"], ["tests.test_a.A.test_a"])
        self.assertIsNone(found["exporter"]["visible"])

    def test_the_machine_shares_the_scripts_folder_alone(self):
        drive.share(drive.COMPANY)
        with open(drive.MACHINE_CONFIG) as f:
            config = json.load(f)
        self.assertEqual(config["roots"], [drive.COMPANY])
        self.assertEqual((config["token"], config["machine_id"]), ("t-123", 1))
        self.assertEqual(stat.S_IMODE(os.stat(drive.MACHINE_CONFIG).st_mode), 0o600)


if __name__ == "__main__":
    unittest.main()
