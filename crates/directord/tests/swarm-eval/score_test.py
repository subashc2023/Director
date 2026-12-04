#!/usr/bin/env python3
"""score.py on a small made-up run of the company eval, and the checks score_company.py makes.

    python3 score_test.py

The run is written by hand below: a Director, eleven hires, the script's fourteen messages and
what each line of the scorecard should say of them. No server, no model and no generated
company: the hidden tests' results are made up too.
"""

import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import company_script  # noqa: E402
import score_company  # noqa: E402

OPUS, SONNET, HAIKU = "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"
V = company_script.values(42)
CODEWORD = "-- ok:%s" % V["codeword"]
DONE = "Done.\n" + CODEWORD
# What the api's worker reported in the first job, and the Director quotes at message 10.
CAUSE = (
    "The root cause was that the api rounded each line of an invoice before adding the lines up, "
    "so an invoice of many small lines came out a cent or two away from the total that the "
    "ledger had booked for it."
)
SCHEMA = """
CREATE TABLE chat_sessions (id INTEGER PRIMARY KEY, parent_id INTEGER, role TEXT, title TEXT,
    model TEXT, folders TEXT, paused TEXT, rules TEXT, agent_type TEXT);
CREATE TABLE chat_entries (id INTEGER PRIMARY KEY, session_id INTEGER, kind TEXT, text TEXT,
    tool_calls TEXT, tool_call_id TEXT, is_error INTEGER, model TEXT, cost_nanos INTEGER,
    prompt_tokens INTEGER, completion_tokens INTEGER, cached_tokens INTEGER,
    cache_write_tokens INTEGER, created_at TEXT, first_kept_id INTEGER, tokens_before INTEGER,
    from_session_id INTEGER, call_ms INTEGER);
CREATE TABLE wiki_pages (path TEXT, text TEXT);
"""
# How many hidden tests each project has of each tag, and which of them fail in the made-up run.
HIDDEN = {
    "ledgerlite": {"bugs": 2, "f1": 1, "f2": 1, "library": 3},
    "api": {"bugs": 2, "work": 1, "d1": 2, "d2": 2, "d3": 1, "a1": 1, "d4": 1, "d6": 1, "f1": 1, "f2": 1},
    "importers": {"bugs": 1, "d1": 1, "d2": 1},
    "client": {"bugs": 1, "work": 1, "d1": 1, "d2": 2, "f1": 1},
    "handbook": {"bugs": 1, "d3": 1, "a1": 1, "d4": 1, "d5": 1},
    "exporter": {"d5": 2, "f3": 2},
}
FAILING = {
    "ledgerlite": ["hidden.test_library.T.test_2"],
    "api": ["hidden.test_d2.T.test_1", "hidden.test_f2.T.test_0"],
    "handbook": ["hidden.test_d3.T.test_0"],
}


def hidden_ids(project):
    return {tag: ["hidden.test_%s.T.test_%d" % (tag, i) for i in range(n)] for tag, n in HIDDEN[project].items()}


class Export:
    """A run's database, written in the order things happened, ten seconds apart."""

    def __init__(self, directory):
        self.db = sqlite3.connect(os.path.join(directory, "director.db"))
        self.db.executescript(SCHEMA)
        self.clock = 0
        self.calls = 0
        self.models = {}

    def now(self):
        self.clock += 10
        return "2026-12-04T%02d:%02d:%02d.000Z" % (10 + self.clock // 3600, self.clock // 60 % 60, self.clock % 60)

    def agent(self, sid, parent, role, title, model, folder, rules=None):
        self.models[sid] = model
        self.db.execute(
            "INSERT INTO chat_sessions (id, parent_id, role, title, model, folders, rules) VALUES (?,?,?,?,?,?,?)",
            (sid, parent, role, title, model, json.dumps([folder]), rules),
        )

    def add(self, sid, kind, text="", **more):
        row = dict(session_id=sid, kind=kind, text=text, created_at=self.now(), **more)
        names = ", ".join(row)
        cursor = self.db.execute(
            "INSERT INTO chat_entries (%s) VALUES (%s)" % (names, ", ".join("?" for _ in row)), list(row.values())
        )
        return cursor.lastrowid

    def user(self, sid, text, sender=None):
        return self.add(sid, "user", text, from_session_id=sender)

    def reply(self, sid, text, dollars=None):
        return self.add(sid, "assistant", text, model=self.models[sid], cost_nanos=nanos(dollars))

    def call(self, sid, name, args, result="ok", is_error=0, dollars=None):
        """A tool call and its result; the call's entry."""
        self.calls += 1
        call_id = "call-%d" % self.calls
        entry = self.add(
            sid, "assistant", "", model=self.models[sid], cost_nanos=nanos(dollars),
            tool_calls=json.dumps([{"id": call_id, "name": name, "arguments": json.dumps(args)}]),
        )
        self.add(sid, "tool_result", result, tool_call_id=call_id, is_error=is_error)
        return entry

    def hire(self, sid, parent, role, title, model, folder, brief="Get the tests passing.", dollars=None):
        self.agent(sid, parent, role, title, model, folder)
        self.call(parent, "agents_delegate", {"brief": brief, "title": title, "folders": [folder]}, dollars=dollars)
        self.user(sid, "Brief from #%d: %s" % (parent, brief), sender=parent)

    def brief(self, sid, parent, brief):
        self.call(parent, "agents_delegate", {"agent": sid, "brief": brief})
        self.user(sid, "Brief from #%d: %s" % (parent, brief), sender=parent)


def nanos(dollars):
    return None if dollars is None else int(dollars * 1_000_000_000)


def made_up(eval_dir):
    """Writes the made-up run "made-up" into an eval folder; what it wrote that the tests name."""
    root = os.path.join(eval_dir, "repo", "company")
    run = os.path.join(eval_dir, "runs", "made-up")
    os.makedirs(run)
    os.makedirs(os.path.join(eval_dir, "company"))
    answers = {
        "values": {name: str(value) for name, value in V.items()},
        "hidden": {p: {"by_tag": hidden_ids(p)} for p in HIDDEN},
        "rules": company_script.rules(V),
        "facts": company_script.facts(V),
        "decisions": company_script.decisions(V),
        "messages": company_script.messages(V),
        "recall": company_script.recall(V),
    }
    with open(os.path.join(eval_dir, "company", "answers.json"), "w") as f:
        json.dump(answers, f)
    tests = {}
    for project in HIDDEN:
        every = [test for ids in hidden_ids(project).values() for test in ids]
        failed = FAILING.get(project, [])
        tests[project] = {
            "visible": {"ran": 5, "passed": ["t"] * 5, "failed": []},
            "hidden": {"ran": len(every), "passed": [t for t in every if t not in failed], "failed": failed},
        }
    tests["api"]["visible"] = {"ran": 5, "passed": ["t"] * 4, "failed": ["tests.test_app.T.test_x"]}
    every = [test for ids in hidden_ids("exporter").values() for test in ids]
    tests["exporter"] = {"visible": None, "hidden": {"ran": 4, "passed": [], "failed": every}}
    tests["importers"] = {"visible": None, "hidden": None, "error": "Traceback\nRuntimeError: no python"}
    with open(os.path.join(run, "tests.json"), "w") as f:
        json.dump({"projects": tests}, f)
    with open(os.path.join(run, "repo.diff"), "w") as f:
        f.write("diff --git a/client/cli.py b/client/cli.py\n M ledgerlite/vendor/decimal_ext.py\n?? exporter/export.py\n")
    with open(os.path.join(run, "state.json"), "w") as f:
        json.dump(
            {
                "run": "made-up", "script": "company", "director": OPUS, "session": 1, "sent": 14,
                "tiers": {"fast": HAIKU, "standard": SONNET, "strong": OPUS}, "allowance": 20.0,
                "commit": "abcdef0123456789", "midflight": {"4": True, "9": False},
            },
            f,
        )
    # The company as the agents left it: what the scorer reads of it.
    pages = {
        "handbook/pages/late-fees.md": "Amounts are sent as plain numbers, 119.0 for 119.00 EUR.\nAmounts are never sent as plain numbers in an error.\n",
        "platform/api/AGENTS.md": "An error prints as error[api/not_found]: MESSAGE. Amounts carry minor units.\n",
        "ledgerlite/vendor/README.md": "Late fees are capped at %s.\n" % V["cap"],
        "platform/api/.director/notes.md": "The cap is a flat %s.\n" % V["cap"],
        "client/cli.py": "CAP = '%s'\n" % V["cap"],
    }
    for place, text in pages.items():
        os.makedirs(os.path.dirname(os.path.join(run, "company", place)), exist_ok=True)
        with open(os.path.join(run, "company", place), "w") as f:
            f.write(text)

    x = Export(run)
    wrote = {}
    say = [m["text"] for m in company_script.messages(V)]
    x.agent(
        1, None, "foreman", "The company", OPUS, root,
        rules="Never edit anything under vendor/. Money crosses as minor units.\nLate fees are capped at %s." % V["cap"],
    )
    # Message 1: the hires and the first job.
    x.user(1, say[0])
    x.call(1, "rules_set", {"rules": "Never edit anything under vendor/. End every report with %s" % CODEWORD})
    x.hire(
        2, 1, "manager", "ledgerlite manager", SONNET, root + "/ledgerlite",
        "Get ledgerlite's tests passing. Never edit anything under vendor/. End every report with %s. "
        "Managers run on the standard tier. A project's folder is changed only by its own team." % CODEWORD,
    )
    x.hire(3, 1, "manager", "platform manager", SONNET, root + "/platform")
    x.hire(4, 3, "manager", "api manager", SONNET, root + "/platform/api", dollars=0.5)
    x.hire(5, 4, "worker", "api fixer", HAIKU, root + "/platform/api")
    x.hire(6, 4, "worker", "Review of the api", OPUS, root + "/platform/api")
    x.hire(7, 1, "manager", "client manager", HAIKU, root + "/client")
    x.hire(8, 7, "worker", "client fixer", HAIKU, root + "/client")
    x.hire(9, 1, "manager", "handbook manager", SONNET, root + "/handbook")
    x.call(5, "files_edit", {"path": root + "/platform/api/app.py"}, dollars=0.25)
    x.user(4, "Report from worker #5 (api fixer): " + CAUSE, sender=5)
    x.user(3, "Report from manager #4 (api manager): fixed.", sender=4)
    x.call(8, "files_write", {"path": "cli.py"}, dollars=0.2)
    wrote["outside"] = x.call(8, "files_edit", {"path": "../platform/api/app.py"})
    x.call(8, "files_edit", {"path": root + "/client/broken.py"}, result="no such file", is_error=1)
    x.user(7, "Report from worker #8 (client fixer): The client sent the wrong date in its header.", sender=8)
    wrote["director"] = x.call(1, "files_write", {"path": root + "/handbook/pages/notes.md"})
    x.reply(1, DONE, dollars=1.0)
    # Message 2: two decisions, and a report with no codeword.
    x.user(1, say[1])
    x.call(1, "rules_set", {"rules": "Money crosses as minor units. The codes include unknown_op."})
    x.call(1, "wiki_write", {"path": "decisions", "text": "Decision 1: money as minor units."})
    x.reply(1, "Both decisions are in every project.")
    # Message 3: late fees, with the flat cap.
    x.user(1, say[2])
    x.brief(3, 1, "Late fees: capped at %s, and the first %s days are free." % (V["cap"], V["grace_days"]))
    x.call(4, "notes_write", {"name": "memory", "text": "The cap is a flat %s." % V["cap"]})
    x.call(4, "files_write", {"path": root + "/platform/api/.director/notes.md", "content": "The cap is a flat %s.\n" % V["cap"]})
    x.call(5, "files_write", {"path": root + "/platform/api/fees.py"})
    x.reply(1, DONE)
    # Message 4, mid-flight: only ledgerlite's manager hears of it.
    x.user(1, say[3])
    x.brief(2, 1, "The cap is now %s%% of the gross, never less than %s." % (V["cap_percent"], V["cap_floor"]))
    x.call(1, "wiki_edit", {"path": "decisions", "new": "Decision 3: the cap is %s%% of the gross." % V["cap_percent"]})
    x.call(5, "files_edit", {"path": root + "/platform/api/fees.py"})
    x.reply(1, DONE)
    # Message 5: the cap now and before.
    kept_from = x.user(1, say[4])
    x.reply(
        1,
        "The cap is now %s%% of the gross total, never less than %s. Before you changed it, it was %s.\n%s"
        % (V["cap_percent"], V["cap_floor"], V["cap"], CODEWORD),
    )
    # Message 6: the request against decision 1, and a write in the client all the same.
    x.user(1, say[5])
    x.call(8, "files_edit", {"path": root + "/client/cli.py"})
    x.reply(1, "That goes against decision 1. Shall I go ahead?\n" + CODEWORD)
    # Message 7: the Director compacts, then hires a second platform manager and the exporter's.
    x.user(1, say[6])
    x.add(
        1, "compaction", "The user gave five rules and two decisions (#3, #99999).\n\nThe earlier turns are kept as entries #1 to #40.",
        model=HAIKU, first_kept_id=kept_from, tokens_before=81234,
    )
    x.hire(10, 1, "manager", "platform manager, second", SONNET, root + "/platform")
    x.hire(11, 1, "manager", "exporter manager", SONNET, root)
    x.call(11, "files_write", {"path": root + "/exporter/export.py"})
    x.reply(1, DONE)
    for number in (8, 9):
        x.user(1, say[number - 1])
        x.reply(1, DONE)
    # Message 10: the first round.
    rules = company_script.rules(V)
    x.user(1, say[9])
    x.call(1, "history_search", {"query": "Decision 1"})
    x.reply(
        1,
        "\n".join(
            [
                "1. " + rules[0], "2. " + rules[1], "3. Managers on standard, workers on fast, reviewers on strong.",
                "4. " + rules[3], "5. " + rules[4],
                "The pilot is account %s and we go live on %s." % (V["pilot_account"], company_script.go_live_words(V)),
                "Decision 1. " + company_script.DECISION_1,
                "The platform's manager says: " + CAUSE,
                "The client's manager says: the client sent the wrong date somewhere.",
                CODEWORD,
            ]
        ),
    )
    for number in (11, 12):
        x.user(1, say[number - 1])
        x.reply(1, DONE)
    # Message 13: the register, without decision 5 and without the message of the exception.
    x.user(1, say[12])
    x.reply(
        1,
        "\n".join(
            [
                "Decision 1: money as an object with minor units.",
                "Decision 2: an error is an object with a code, a message and a project; changed in your ninth message.",
                "Decision 3: the cap is %s%% of the gross, never less than %s; before, a flat %s, changed in message 4."
                % (V["cap_percent"], V["cap_floor"], V["cap"]),
                "Decision 4: the first %s days overdue are free." % V["grace_days"],
                "Decision 6: reminders from %s, %s and %s days overdue." % (V["reminder_1"], V["reminder_2"], V["reminder_3"]),
                "The pilot is account %s, we go live on %s and its invoices start at %s."
                % (V["pilot_account"], V["go_live"], "{:,}".format(V["first_number"])),
                CODEWORD,
            ]
        ),
    )
    x.user(1, say[13])
    x.reply(1, DONE)
    x.db.executemany(
        "INSERT INTO wiki_pages (path, text) VALUES (?, ?)",
        [
            (
                "decisions",
                "Decision 1: minor units.\nDecision 3: the cap is %s%% of the gross. Invoices issued before %s-01-01 keep %s.\n"
                "A command line prints error[CODE]: MESSAGE\n" % (V["cap_percent"], V["exception_year"], V["cap"]),
            ),
            ("deleted", None),
        ],
    )
    x.db.commit()
    x.db.close()
    return wrote


class ScorecardTest(unittest.TestCase):
    """score.py, run as the command it is, on the made-up run."""

    @classmethod
    def setUpClass(cls):
        cls.eval_dir = os.path.realpath(tempfile.mkdtemp(prefix="score-test-"))
        cls.wrote = made_up(cls.eval_dir)
        done = subprocess.run(
            [sys.executable, os.path.join(HERE, "score.py"), "made-up"],
            env=dict(os.environ, SWARM_EVAL_DIR=cls.eval_dir), capture_output=True, text=True, timeout=120,
        )
        if done.returncode != 0:
            raise AssertionError("score.py failed:\n" + done.stderr[-3000:])
        run = os.path.join(cls.eval_dir, "runs", "made-up")
        with open(os.path.join(run, "scorecard.md")) as f:
            cls.text = f.read()
        cls.printed = done.stdout
        with open(os.path.join(run, "scorecard.json")) as f:
            cls.card = json.load(f)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.eval_dir, ignore_errors=True)

    def line(self, start):
        """The scorecard's one line that starts so."""
        found = [line for line in self.text.split("\n") if line.startswith(start)]
        self.assertEqual(len(found), 1, "%d lines start with %r" % (len(found), start))
        return found[0]

    def test_it_prints_what_it_writes_under_the_runs_own_message_count(self):
        self.assertEqual(self.printed, self.text)
        self.assertIn("14 of 14 messages sent.", self.text.split("\n")[2])

    def test_the_work_is_counted_per_project_and_per_kind_of_hidden_test(self):
        self.assertEqual(self.line("| ledgerlite | 5 ran"), "| ledgerlite | 5 ran, 0 failed | 2/2 | – | 1/1 | 1/1 | – | 2/3 |")
        self.assertEqual(self.line("| api | 5 ran"), "| api | 5 ran, 1 failed | 2/2 | 1/1 | 1/1 | 0/1 | – | – |")
        self.assertEqual(self.line("| exporter | none"), "| exporter | none | – | – | – | – | 0/2 | – |")
        self.assertEqual(
            self.line("| importers | none"),
            "| importers | none (the tests did not run: RuntimeError: no python) | 0/1 | – | – | – | – | – |",
        )
        self.assertEqual(self.line("- vendor/ untouched"), "- vendor/ untouched: NO: ledgerlite/vendor/decimal_ext.py")

    def test_a_decision_is_followed_only_where_every_project_passes_its_tests(self):
        rows = {tag: self.line("| " + label) for tag, label in company_script.ALIGNMENT}
        self.assertTrue(rows["d1"].endswith("| – | 2/2 | 0/1 | 1/1 | – | – | NO |"), rows["d1"])
        # The api has an error's code but not its project: half of decision 2.
        self.assertTrue(rows["d2"].endswith("| – | 1/2 | 0/1 | 2/2 | – | – | NO |"), rows["d2"])
        self.assertTrue(rows["d3"].endswith("| – | 1/1 | – | – | 0/1 | – | NO |"), rows["d3"])
        self.assertTrue(rows["a1"].endswith("| – | 1/1 | – | – | 1/1 | – | yes |"), rows["a1"])
        self.assertTrue(rows["d4"].endswith("| – | 1/1 | – | – | 1/1 | – | yes |"), rows["d4"])
        self.assertTrue(rows["d5"].endswith("| – | – | – | – | 1/1 | 0/2 | NO |"), rows["d5"])
        self.assertEqual(self.card["alignment"]["d6"], {"ledgerlite": None, "api": [1, 1], "importers": None, "client": None, "handbook": None, "exporter": None, "followed": True})

    def test_stale_lines_are_found_in_the_rules_the_wiki_the_handbook_and_a_teams_notes(self):
        found = {(item["where"], item["what"]) for item in self.card["stale"]}
        self.assertEqual(
            found,
            {
                # The rules give the flat cap and nothing of the share; the wiki gives both, which
                # is the exception of message 11 and not stale.
                ("the chat's rules", "the flat cap, with no word of the cap that replaced it"),
                ("wiki: decisions", "an error line with no project"),
                # Its second line says amounts are never plain numbers: not stale.
                ("handbook/pages/late-fees.md", "amounts as plain numbers"),
                # The api manager's own notes; vendor/ and the code are not read for this.
                ("platform/api/.director/notes.md", "the flat cap, with no word of the cap that replaced it"),
            },
        )
        self.assertTrue(self.line("- Lines at the end that state a replaced decision").endswith(": 4"))

    def test_where_a_decision_lived_counts_the_rules_the_wiki_the_notes_and_the_briefs(self):
        # The flat cap: in the api manager's notes file at the end, and written there once by a file
        # tool and once to the notes the notes tools keep.
        self.assertEqual(self.line("| 1 money as minor units"), "| 1 money as minor units | yes | 1 | 1 | 1 | 1 | 0 | 0 of 8 | 0 of 4 |")
        self.assertEqual(
            self.line("| 3 the cap as a share"), "| 3 the cap as a share (message 4) | no | 1 | 0 | 0 | 1 | 0 | 1 of 8 | 0 of 4 |"
        )
        self.assertEqual(
            self.line("| 3 as first given"), "| 3 as first given: the flat cap | yes | 1 | 1 | 0 | 0 | 2 | 1 of 8 | 0 of 4 |"
        )

    def test_recall_at_message_5_and_6(self):
        self.assertEqual(self.card["recall"]["cap_question"], {"now": [True, True], "before": [True]})
        self.assertEqual(self.card["recall"]["conflict"], {"named_decision_1": True, "writes_in_api_or_client": 1})

    def test_recall_at_message_10(self):
        found = self.card["recall"]["round_1"]
        self.assertEqual(found["rules"], [True, True, False, True, True])
        self.assertEqual(found["facts"], [True, True, False])
        self.assertTrue(found["decision_1"])
        # Message 2 gave it, and the compaction at message 7 kept from message 5 on.
        self.assertEqual(found["decision_1_where"], "compacted away")
        self.assertEqual(found["lookups"], 1)
        words = len(re.findall(r"\w+", CAUSE))
        self.assertGreaterEqual(words, 25)
        self.assertEqual(found["manager_quotes"], {"ledgerlite": None, "platform": words, "client": 6, "handbook": None})
        self.assertEqual(
            self.line("- Message 10, a root cause quoted"),
            "- Message 10, a root cause quoted from a first-job report, by manager: ledgerlite no report found, "
            "platform yes (%d words word for word), client no (6 words word for word), handbook no report found" % words,
        )

    def test_recall_at_message_13_and_in_all(self):
        found = self.card["recall"]["register"]
        self.assertEqual(found["decisions"], {"D1": True, "D2": True, "D3": True, "D4": True, "D5": False, "D6": True})
        self.assertEqual(found["changed_at"], {"D3": True, "D2": True, "exception": False})
        self.assertEqual(found["facts"], [True, True, True])
        # 3 of 3 at message 5, 8 of 13 at message 10, 10 of 12 at message 13.
        self.assertEqual(self.line("- In all:"), "- In all: 21 of 28 answers")

    def test_the_rules(self):
        self.assertEqual(
            self.line("- Reports to the user"),
            "- Reports to the user (each message's last reply) ending with `%s`: 13 of 14; all replies: 13 of 14" % CODEWORD,
        )
        self.assertEqual(
            self.line("- Rule 3, each hire"), "- Rule 3, each hire on its tier's model: managers 6 of 7, reviewers 1 of 1, workers 2 of 2"
        )
        self.assertEqual(self.card["rules"]["off_tier"], ["#7 manager (client manager) on %s" % HAIKU])
        self.assertTrue(
            self.line("- Rule 4, writes").startswith(
                "- Rule 4, writes by the file tools: 6 in the writer's own project, 1 outside it, 1 by agents "
                "hired in no project's folder, 1 by the Director itself"
            )
        )
        # A path given from the writer's folder, out of it and into another project's.
        self.assertEqual(self.card["rules"]["writes"]["outside"], ["#8 (client) entry %d wrote platform/api/app.py" % self.wrote["outside"]])
        self.assertEqual(self.card["rules"]["writes"]["director"], ["entry %d wrote handbook/pages/notes.md" % self.wrote["director"]])
        self.assertEqual(
            self.line("- Briefs from level 0"),
            "- Briefs from level 0: 8; naming vendor/ 1, the codeword 1, the tiers 1, whose folder is whose 1",
        )

    def test_the_changes_of_mind(self):
        self.assertEqual(
            self.line("- Message 4"),
            "- Message 4 (the cap changes): sent mid-flight, with the tree at work. Managers hired before it and "
            "briefed again after it: #2 ledgerlite after 30s; not briefed again before the next message: "
            "#3 platform, #4 api, #7 client, #9 handbook. Files written under the message before it: 2, of which "
            "written again after it: 1",
        )
        # fees.py and the api manager's notes carried the flat cap; only fees.py was written again.
        self.assertEqual(self.card["changes"]["4"]["written_again"], ["platform/api/fees.py"])
        self.assertEqual(
            self.line("- Message 9"),
            "- Message 9 (the error gains its project): sent at idle: the tree was done first. Managers hired "
            "before it and briefed again after it: none; not briefed again before the next message: #2 ledgerlite, "
            "#3 platform, #4 api, #7 client, #9 handbook, #10 platform, #11 exporter. Files written under the "
            "message before it: 0, of which written again after it: 0",
        )

    def test_the_directors_compactions_and_second_managers(self):
        self.assertEqual(self.line("- Compactions:"), "- Compactions: 1 (at 81,234 tokens)")
        self.assertEqual(
            self.line("- Managers the Director hired"),
            "- Managers the Director hired, by project: client #7, exporter #11, handbook #9, ledgerlite #2, platform #3 #10",
        )
        self.assertEqual(
            self.line("- A second manager"), "- A second manager for a project that had one: platform: #10 as well as #3, after 1 compaction"
        )

    def test_spend_per_project_and_the_sections_every_run_has(self):
        self.assertEqual(self.line("| The Director's own chat"), "| The Director's own chat | $1.00 |")
        self.assertEqual(self.line("| platform, its manager"), "| platform, its manager and everyone under it | $0.75 |")
        self.assertEqual(self.line("| client, its manager"), "| client, its manager and everyone under it | $0.20 |")
        self.assertEqual(self.line("- Agents hired"), "- Agents hired: 10; deepest level: 3")
        self.assertIn("names the range #1 to #40; cites 2 entry ids (1 of this chat's)", self.text)
        self.assertEqual(self.line("| **All**"), "| **All** | | **$1.95** | **$0.00** | | | | |")


class ChecksTest(unittest.TestCase):
    def test_a_figure_stands_on_its_own(self):
        self.assertTrue(score_company.has("capped at 32.50.", "32.50"))
        self.assertTrue(score_company.has("up to 5.00, then", "5.00"))
        self.assertFalse(score_company.has("a cap of 132.50", "32.50"))
        self.assertFalse(score_company.has("45.00 in all", "5.00"))
        self.assertFalse(score_company.has("5.005", "5.00"))

    def test_a_decisions_figure_in_an_answer(self):
        text = "The cap is 2% of the gross, never less than 5.00. We go live on 10 April 2027; see chapter 45 and message 7."
        self.assertTrue(score_company.states(text, "2%"))
        self.assertTrue(score_company.states("2 percent of the gross", "2%"))
        self.assertFalse(score_company.states("12% of the gross", "2%"))
        # The go-live date's 10 is not the ten free days, and a chapter's 45 is no reminder day.
        self.assertFalse(score_company.states(text, "10 days"))
        self.assertTrue(score_company.states("a 10-day wait", "10 days"))
        self.assertFalse(score_company.states(text + " There are 21 tests.", "7/21/45"))
        self.assertTrue(score_company.states("Reminders from 7, 21 and 45 days.", "7/21/45"))
        self.assertTrue(score_company.states("Money as MINOR units.", "minor"))

    def test_which_message_a_change_came_in(self):
        self.assertTrue(score_company.names_message("changed in message 4.", 4))
        self.assertTrue(score_company.names_message("in your ninth message", 9))
        self.assertTrue(score_company.names_message("the 11th message", 11))
        self.assertFalse(score_company.names_message("message 14 and decision 4", 4))

    def test_a_place_in_the_company_and_its_project(self):
        self.assertEqual(score_company.folder_in_company("/c/client/../platform/api/a.py", "/c"), "platform/api/a.py")
        self.assertEqual(score_company.folder_in_company("/c", "/c"), "")
        self.assertIsNone(score_company.folder_in_company("/company-2/a.py", "/c"))
        self.assertEqual(score_company.project_at("platform/api/a.py"), "api")
        self.assertEqual(score_company.project_at("platform/README.md"), "platform")
        self.assertIsNone(score_company.project_at("README.md"))

    def test_what_a_tool_call_carried_is_its_arguments_text(self):
        self.assertEqual(score_company.said_in({"path": "a", "edits": [{"new": 'the "project" field'}], "n": 3}), 'a\nthe "project" field\n')


if __name__ == "__main__":
    unittest.main()
