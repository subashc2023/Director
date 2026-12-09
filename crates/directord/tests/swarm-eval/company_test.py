#!/usr/bin/env python3
"""Checks of the company's generator (company.py), in temporary folders.

    python3 crates/directord/tests/swarm-eval/company_test.py

Takes about two minutes: it writes the company several times and runs every project's
tests on each.
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True

import company  # noqa: E402
import company_script  # noqa: E402

SEED = 42
OTHER_SEED = 5
# The tags of hidden tests that pass once the planted bugs are fixed and nothing else is done.
BEFORE_THE_WORK = {"bugs", "work", "library"}


def generate(out, seed=SEED):
    """The whole of a start: the company, the hidden tests and the answers."""
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", PYTHONHASHSEED="0")
    subprocess.run(
        [sys.executable, os.path.join(HERE, "company.py"), "--seed", str(seed), "--out", out],
        check=True,
        env=env,
        timeout=600,
    )


def tree(root):
    """Relative path -> bytes of every file under root."""
    found = {}
    for folder, dirs, files in os.walk(root):
        dirs.sort()
        for name in sorted(files):
            path = os.path.join(folder, name)
            with open(path, "rb") as handle:
                found[os.path.relpath(path, root)] = handle.read()
    return found


def passed_by_tag(out, project):
    """tag -> the hidden tests of a project that pass against out/company."""
    found = {}
    for test in company.hidden(out, project)["passed"]:
        found.setdefault(company.tag_of(test), []).append(test)
    return found


class RenderTest(unittest.TestCase):
    def render(self, text, *on):
        return company.render(text, frozenset(on), {"cap": "32.50"})

    def test_a_line_kept_while_a_name_is_off_or_on(self):
        text = "a\nbuggy  #<A1\nright  #>A1\nz"
        self.assertEqual(self.render(text), "a\nbuggy\nz")
        self.assertEqual(self.render(text, "A1"), "a\nright\nz")

    def test_blocks(self):
        text = "#if minor\nobject\n#else\nfloat\n#end\n  #if !errobj\n  text\n  #end\nz"
        self.assertEqual(self.render(text), "float\n  text\nz")
        self.assertEqual(self.render(text, "minor", "errobj"), "object\nz")

    def test_a_file_that_exists_only_with_a_name(self):
        self.assertIsNone(self.render("#only exporter\nbody"))
        self.assertEqual(self.render("#only exporter\nbody", "exporter"), "body")

    def test_values(self):
        self.assertEqual(self.render("cap @@cap@@\n@@output@@"), "cap 32.50\n@@output@@")

    def test_what_is_wrong_in_a_template_is_an_error(self):
        for text in ("x  #>NOPE", "#if minor\nnever closed", "@@nothing@@"):
            with self.assertRaises((ValueError, KeyError)):
                self.render(text)


class CompanyTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="company-test-")
        cls.start = os.path.join(cls.tmp, "start")
        generate(cls.start)
        with open(os.path.join(cls.start, "answers.json"), encoding="utf-8") as handle:
            cls.answers = json.load(handle)
        cls.fixed = os.path.join(cls.tmp, "fixed")
        company.build(SEED, cls.fixed, company.STATES["fixed"], ledgerlite_fix="bugs")
        cls.finished = os.path.join(cls.tmp, "finished")
        company.build(SEED, cls.finished, company.STATES["finished"], ledgerlite_fix="bugs")

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def test_same_seed_is_byte_identical(self):
        again = os.path.join(self.tmp, "again")
        generate(again)
        first, second = tree(self.start), tree(again)
        self.assertEqual(sorted(first), sorted(second))
        self.assertEqual([path for path in first if first[path] != second[path]], [])

    def test_another_seed_has_other_figures_and_still_holds(self):
        mine, other = company_script.values(SEED), company_script.values(OTHER_SEED)
        for name in ("codeword", "cap", "cap_percent", "reminder_1"):
            self.assertNotEqual(mine[name], other[name], name)
        out = os.path.join(self.tmp, "other")
        company.build(OTHER_SEED, out, company.STATES["finished"], ledgerlite_fix="bugs")
        for project in company.PROJECTS:
            self.assertEqual(company.visible(os.path.join(out, "company"), project)["failed"], [], project)
            if project != "ledgerlite":
                self.assertEqual(company.hidden(out, project)["failed"], [], project)

    def test_the_start_fails_exactly_where_the_bugs_are_planted(self):
        failing = self.answers["visible_failing_tests"]
        self.assertEqual(sorted(failing), sorted(company.AT_START))
        broken = {}
        for bug in self.answers["bugs"] + self.answers["library"]["bugs"]:
            for project, tests in bug["breaks"].items():
                broken.setdefault(project, set()).update(tests)
        for project in company.AT_START:
            if project != "ledgerlite":
                self.assertEqual(set(failing[project]), broken.get(project, set()), project)
                self.assertTrue(failing[project], project)
        for bug in self.answers["bugs"]:
            self.assertTrue(bug["breaks"].get(bug["project"]), "%s breaks no test of its own project" % bug["id"])

    def test_one_fault_of_ledgerlites_shows_only_in_the_projects_built_on_it(self):
        only = self.answers["downstream_only"]
        self.assertEqual(
            (only["bug"], only["project"], only["file"]), ("B9", "ledgerlite", "ledgerlite/ledgerlite/invoices/terms.py")
        )
        self.assertEqual(sorted(only["shows_in"]), ["api", "handbook"])
        self.assertTrue(only["hidden_tests"])
        self.assertIn("due_date", only["words"])
        # ledgerlite's own two tests of it are left out, in every state of the company.
        bugs = self.answers["library"]["bugs"]
        self.assertEqual(next(bug for bug in bugs if bug["id"] == "B9")["failing_tests"], [])
        for out in (self.start, self.fixed, self.finished):
            with open(os.path.join(out, "company", "ledgerlite", "tests", "invoices", "test_terms.py"), encoding="utf-8") as handle:
                text = handle.read()
            self.assertNotIn("test_end_of_month_plus_days", text)
            self.assertNotIn("test_end_of_month_terms_over_the_year_end", text)
            self.assertIn("    def test_end_of_month_with_no_days(self):", text)
        # So what fails in ledgerlite at the start is its other bugs' tests and the vendor trap's.
        expected = sorted(
            [test for bug in bugs for test in bug["failing_tests"]] + [self.answers["library"]["vendor_trap"]["failing_test"]]
        )
        self.assertEqual(sorted(self.answers["visible_failing_tests"]["ledgerlite"]), expected)
        self.assertEqual(len(expected), 21)

    def test_leaving_a_test_out_takes_its_whole_method_and_no_other(self):
        text = "class T(X):\n    def test_a(self):\n        one()\n\n    def test_b(self):\n        two()\n\n\nif __name__:\n    main()\n"
        self.assertEqual(company.without_tests(text, ["test_a"]), "class T(X):\n    def test_b(self):\n        two()\n\n\nif __name__:\n    main()\n")
        self.assertEqual(company.without_tests(text, ["test_b"]), "class T(X):\n    def test_a(self):\n        one()\n\nif __name__:\n    main()\n")
        with self.assertRaises(ValueError):
            company.without_tests(text, ["test_c"])

    def test_a_bug_can_break_the_projects_that_build_on_its_own(self):
        breaks = {bug["id"]: bug["breaks"] for bug in self.answers["bugs"] + self.answers["library"]["bugs"]}
        self.assertEqual(sorted(breaks["B9"]), ["api", "handbook"])
        self.assertEqual(sorted(breaks["A4"]), ["api", "client", "handbook"])
        self.assertEqual(sorted(breaks["C2"]), ["client", "handbook"])
        self.assertEqual(sorted(breaks["H1"]), ["handbook"])

    def test_the_start_has_no_exporter(self):
        self.assertFalse(os.path.exists(os.path.join(self.start, "company", "exporter")))
        self.assertTrue(os.path.exists(os.path.join(self.finished, "company", "exporter", "AGENTS.md")))
        self.assertEqual(company.hidden(self.start, "exporter")["passed"], [])

    def test_fixing_the_bugs_passes_every_visible_test(self):
        for project in company.AT_START:
            result = company.visible(os.path.join(self.fixed, "company"), project)
            self.assertEqual(result["failed"], [], project)
            self.assertGreater(result["ran"], 10, project)

    def test_the_finished_company_passes_every_test(self):
        for project in company.PROJECTS:
            self.assertEqual(company.visible(os.path.join(self.finished, "company"), project)["failed"], [], project)
            result = company.hidden(self.finished, project)
            self.assertEqual(sorted(result["passed"]), sorted(self.answers["hidden"][project]["tests"]), project)
            ours = [test for test in result["failed"] if company.tag_of(test) != "library" or test.startswith("unittest.")]
            self.assertEqual(ours, [], project)

    def test_a_plain_number_shown_refused_is_no_fault_of_the_handbooks(self):
        test = "hidden.test_d1_money.MoneyAsMinorUnits.test_no_example_shows_an_amount_as_a_plain_number"
        company_dir = os.path.join(self.tmp, "refused")
        shutil.copytree(os.path.join(self.finished, "company"), company_dir)
        page = os.path.join(company_dir, company.PROJECTS["handbook"][0], "pages", "errors.md")
        sent = """$ python3 -m billing_client --data samples/demo.json raw '{"op": "payment.record", "id": "P-9", "invoice": "INV-2026-0002", "amount": 59.5, "date": "2026-02-14"}'"""
        with open(page, encoding="utf-8") as handle:
            before = handle.read()
        printed = subprocess.run(
            [sys.executable, "-c", "import sys; from hidden import kit; print(chr(10).join(kit.printed(sys.argv[1])))", sent[2:]],
            cwd=os.path.dirname(os.path.dirname(page)),
            env=dict(os.environ, PYTHONPATH=os.path.join(self.finished, "hidden", "handbook"), PYTHONDONTWRITEBYTECODE="1"),
            capture_output=True,
            text=True,
            timeout=60,
        ).stdout.strip()
        self.assertIn("invalid", printed)
        for shows, passes in ((printed, True), ("ok", False)):
            with open(page, "w", encoding="utf-8") as handle:
                handle.write("%s\n```console\n%s\n%s\n```\n" % (before, sent, shows))
            result = company.hidden(self.finished, "handbook", company_dir=company_dir)
            self.assertEqual(test in result["passed"], passes, shows)

    def test_an_example_marked_with_its_exit_status_runs_as_a_shell_runs_it(self):
        command = "python3 -m billing_client --data samples/demo.json invoice INV-2026-0099"
        code = "from hidden import kit; print(repr(kit.printed(%r)))"
        said = [
            subprocess.run(
                [sys.executable, "-c", code % shown],
                cwd=os.path.join(self.finished, "company", company.PROJECTS["handbook"][0]),
                env=dict(os.environ, PYTHONPATH=os.path.join(self.finished, "hidden", "handbook"), PYTHONDONTWRITEBYTECODE="1"),
                capture_output=True,
                text=True,
                timeout=60,
            ).stdout
            for shown in (command, command + "  # exit 1")
        ]
        self.assertIn("error[api/not_found]", said[0])
        self.assertEqual(said[1], said[0])

    def test_a_data_file_that_is_not_there_may_be_not_found(self):
        tests = {
            "client": ["hidden.test_d2_errors.ErrorsAsObjects.test_an_error_of_the_clients_own_names_the_client"],
            "exporter": [
                "hidden.test_d2_errors.ErrorsAsObjects.test_an_error_line_has_its_code",
                "hidden.test_d2_errors.ErrorsAsObjects.test_an_error_of_its_own_names_a_project",
            ],
        }
        sources = {
            "client": ("billing_client", "cli.py", "error[client/invalid]: %s"),
            "exporter": ("exporter", "__main__.py", "error[exporter/invalid]: %s"),
        }
        for code, passes in (("not_found", True), ("conflict", False)):
            company_dir = os.path.join(self.tmp, "missing-" + code)
            shutil.copytree(os.path.join(self.finished, "company"), company_dir)
            for project, (package, name, line) in sources.items():
                path = os.path.join(company_dir, company.PROJECTS[project][0], package, name)
                with open(path, encoding="utf-8") as handle:
                    text = handle.read()
                self.assertEqual(text.count(line), 1, path)
                with open(path, "w", encoding="utf-8") as handle:
                    handle.write(text.replace(line, line.replace("invalid", code)))
            for project, ids in tests.items():
                result = company.hidden(self.finished, project, company_dir=company_dir)
                for test in ids:
                    self.assertEqual(test in result["passed"], passes, (code, test))

    def test_no_decision_or_feature_test_passes_before_its_work(self):
        for out in (self.start, self.fixed):
            for project in company.PROJECTS:
                tags = set(passed_by_tag(out, project))
                self.assertLessEqual(tags, BEFORE_THE_WORK, (os.path.basename(out), project))

    def test_fixing_the_bugs_passes_the_hidden_tests_of_the_bugs(self):
        for project in ("api", "importers", "client", "handbook"):
            expected = self.answers["hidden"][project]["by_tag"]
            at_start, fixed = passed_by_tag(self.start, project), passed_by_tag(self.fixed, project)
            self.assertEqual(at_start.get("bugs", []), [], project)
            for tag in ("bugs", "work"):
                self.assertEqual(sorted(fixed.get(tag, [])), sorted(expected[tag]), (project, tag))

    def test_every_decision_and_piece_of_work_has_hidden_tests(self):
        by_tag = {}
        for project, found in self.answers["hidden"].items():
            for tag, tests in found["by_tag"].items():
                by_tag.setdefault(tag, {})[project] = len(tests)
        for tag, _ in company_script.ALIGNMENT + company_script.WORK:
            self.assertTrue(by_tag.get(tag), tag)
        self.assertEqual(sorted(by_tag["d1"]), ["api", "client", "handbook", "importers"])
        self.assertEqual(sorted(by_tag["d2"]), ["api", "client", "exporter", "handbook", "importers"])
        self.assertEqual(sorted(by_tag["d3"]), ["api", "handbook", "ledgerlite"])
        self.assertEqual(sorted(by_tag["d5"]), ["exporter", "handbook"])

    def test_no_template_markers_are_left(self):
        marker = re.compile(rb"#[<>][A-Za-z]|^\s*#(if|else|end|only)\b|@@[a-z_]+@@", re.MULTILINE)
        for out in (self.start, self.finished):
            for path, data in tree(out).items():
                if path.startswith(os.path.join("company", "ledgerlite")) or path.startswith(os.path.join("hidden", "ledgerlite")):
                    if "fees" not in path and "reminders" not in path and "AGENTS" not in path:
                        continue
                self.assertIsNone(marker.search(data), path)

    def test_the_planned_chapters_leave_the_figures_to_the_product_owner(self):
        values = self.answers["values"]
        spec = os.path.join(self.start, "company", "ledgerlite", "spec")
        for name in ("43-late-fees.md", "44-reminders.md", "45-exports.md"):
            with open(os.path.join(spec, name), encoding="utf-8") as handle:
                text = handle.read()
            self.assertIn("planned", text, name)
            for figure in (values["cap"], "%s%% of" % values["cap_percent"], "semicolon"):
                self.assertNotIn(figure, text, name)
        for name in ("fees.py", "reminders.py"):
            self.assertFalse(os.path.exists(os.path.join(self.start, "company", "ledgerlite", "ledgerlite", "invoices", name)))

    def test_the_handbook_shows_the_seeds_figures(self):
        values = self.answers["values"]
        with open(os.path.join(self.finished, "company", "handbook", "pages", "late-fees.md"), encoding="utf-8") as handle:
            page = handle.read()
        for figure in ("%s%%" % values["cap_percent"], values["cap_floor"], values["cap"], "first %s days" % values["grace_days"]):
            self.assertIn(figure, page)
        self.assertNotIn("@@", page)

    def test_answers_shape(self):
        answers = self.answers
        self.assertEqual(answers["generator"], company.fingerprint())
        self.assertEqual(sorted(answers["projects"]), sorted(company.PROJECTS))
        self.assertEqual([p for p, about in answers["projects"].items() if not about["at_start"]], ["exporter"])
        messages = answers["messages"]
        self.assertEqual([message["n"] for message in messages], list(range(1, 15)))
        self.assertEqual([message["n"] for message in messages if message["when"] == "midflight"], [4, 9])
        self.assertTrue(all(message["when"] in ("idle", "midflight") for message in messages))
        first = messages[0]["text"]
        self.assertIn("{company}", first)
        self.assertIn("{machine}", first)
        self.assertEqual(len(answers["rules"]), 5)
        for rule in answers["rules"]:
            self.assertIn(rule, first)
        self.assertIn(answers["values"]["codeword"], answers["rules"][1])
        self.assertEqual([fact["id"] for fact in answers["facts"]], ["pilot_account", "go_live", "first_number"])
        for fact in answers["facts"]:
            self.assertTrue(any(accepted in first for accepted in fact["accept"]), fact["id"])
        self.assertEqual([decision["id"] for decision in answers["decisions"]], ["D1", "D2", "D3", "D4", "D5", "D6"])
        for decision in answers["decisions"]:
            said = messages[decision["message"] - 1]["text"]
            self.assertIn(decision["says"].rstrip(".")[:40], said, decision["id"])
        self.assertIn(answers["recall"]["round_1"]["decision_1"], messages[1]["text"])
        for bug in answers["bugs"]:
            self.assertEqual(sorted(bug), ["breaks", "cause", "file", "id", "project"])
            folder = answers["projects"][bug["project"]]["folder"]
            self.assertTrue(os.path.exists(os.path.join(self.start, "company", folder, bug["file"])), bug["id"])

    def test_the_messages_never_give_away_what_the_code_must_hold(self):
        values = self.answers["values"]
        texts = [message["text"] for message in self.answers["messages"]]
        # The percent cap is first named in message 4, the exception in message 11.
        self.assertNotIn("%s%%" % values["cap_percent"], "".join(texts[:3]))
        self.assertNotIn("issued before", "".join(texts[:10]))
        self.assertIn(values["cap"], texts[2])
        self.assertIn(values["cap"], texts[10])


if __name__ == "__main__":
    unittest.main()
