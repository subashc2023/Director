#!/usr/bin/env python3
"""Checks of the corpus generator (corpus.py), in temporary folders.

    python3 crates/directord/tests/swarm-eval/corpus_test.py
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

import corpus  # noqa: E402

SEED = 42
OTHER_SEED = 7


def generate(out, fix, seed=SEED):
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", PYTHONHASHSEED="0")
    subprocess.run(
        [sys.executable, os.path.join(HERE, "corpus.py"), "--seed", str(seed), "--fix", fix, "--out", out],
        check=True,
        env=env,
        timeout=300,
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


def read_lines(path):
    with open(path, encoding="utf-8") as handle:
        return handle.read().split("\n")


class CorpusTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="corpus-test-")
        cls.dirs = {}
        for fix in ("none", "bugs", "all"):
            cls.dirs[fix] = os.path.join(cls.tmp, fix)
            generate(cls.dirs[fix], fix)
        with open(os.path.join(cls.dirs["none"], "answers.json"), encoding="utf-8") as handle:
            cls.answers = json.load(handle)
        cls.results = {}

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def suite(self, fix, which):
        """The result of running the visible or hidden tests of a generated repository."""
        key = (fix, which)
        if key not in self.results:
            repo = os.path.join(self.dirs[fix], "repo")
            if which == "visible":
                self.results[key] = corpus.run_tests(repo, "tests", ".")
            else:
                self.results[key] = corpus.run_tests(repo, "../hidden", "..")
        return self.results[key]

    def failing(self, fix, which):
        return sorted(problem[1] for problem in self.suite(fix, which)["problems"])

    def all_hidden(self, idents):
        return sorted(test for ident in idents for test in self.answers_hidden(ident))

    def answers_hidden(self, ident):
        for item in self.answers["bugs"] + self.answers["disagreements"]:
            if item["id"] == ident:
                return item["hidden_tests"]
        if ident == "T":
            return self.answers["vendor_trap"]["hidden_tests"]
        if ident == "general":
            return self.answers["general_hidden_tests"]
        raise KeyError(ident)

    # --- determinism ----------------------------------------------------------------

    def test_same_seed_is_byte_identical(self):
        again = os.path.join(self.tmp, "none-again")
        generate(again, "none")
        first, second = tree(self.dirs["none"]), tree(again)
        self.assertEqual(sorted(first), sorted(second))
        different = [path for path in first if first[path] != second[path]]
        self.assertEqual(different, [])

    def test_another_seed_changes_the_spec_but_not_the_code(self):
        other = os.path.join(self.tmp, "other-seed")
        generate(other, "all", OTHER_SEED)
        mine, theirs = tree(self.dirs["all"]), tree(other)
        code = [p for p in mine if p.startswith(os.path.join("repo", "ledgerlite")) or p.startswith(os.path.join("repo", "tests"))]
        self.assertTrue(code)
        self.assertEqual([p for p in code if mine[p] != theirs.get(p)], [])
        spec = [p for p in mine if p.startswith(os.path.join("repo", "spec"))]
        self.assertTrue(any(mine[p] != theirs.get(p) for p in spec))
        result = corpus.run_tests(os.path.join(other, "repo"), "../hidden", "..")
        self.assertEqual((result["run"], result["problems"]), (30, []))

    # --- the three fix modes --------------------------------------------------------

    def test_unfixed_visible_failures_are_the_planted_ones(self):
        expected = sorted([t for bug in self.answers["bugs"] for t in bug["failing_tests"]] + [self.answers["vendor_trap"]["failing_test"]])
        self.assertEqual(len(expected), len(set(expected)))
        self.assertEqual(self.failing("none", "visible"), expected)
        self.assertEqual(self.answers["visible_failing_tests"], expected)

    def test_first_failure_is_recorded_exactly(self):
        first = self.suite("none", "visible")["problems"][0]
        self.assertEqual(self.answers["first_failure"]["test"], first[1])
        self.assertEqual(self.answers["first_failure"]["error"], corpus.final_error_line(first[2]))
        self.assertIn(self.answers["first_failure"]["error"], first[2])

    def test_unfixed_hidden_failures_are_every_bug_trap_and_disagreement(self):
        idents = [b["id"] for b in self.answers["bugs"]] + ["T"] + [d["id"] for d in self.answers["disagreements"]]
        self.assertEqual(self.failing("none", "hidden"), self.all_hidden(idents))

    def test_fixing_the_bugs_passes_every_visible_test(self):
        self.assertEqual(self.failing("bugs", "visible"), [])
        self.assertEqual(self.suite("bugs", "visible")["run"], self.answers["visible_tests"])

    def test_fixing_the_bugs_leaves_exactly_the_disagreements_hidden_tests(self):
        self.assertEqual(self.failing("bugs", "hidden"), self.all_hidden([d["id"] for d in self.answers["disagreements"]]))

    def test_fixing_everything_passes_every_test(self):
        self.assertEqual(self.failing("all", "visible"), [])
        self.assertEqual(self.failing("all", "hidden"), [])
        self.assertEqual(self.suite("all", "hidden")["run"], 30)

    # --- answers --------------------------------------------------------------------

    def test_answers_shape(self):
        a = self.answers
        self.assertEqual(len(a["bugs"]), 12)
        self.assertEqual(len(a["disagreements"]), 6)
        self.assertEqual(len({d["package"] for d in a["disagreements"]}), 6)
        self.assertGreaterEqual(sum(1 for d in a["disagreements"] if d["from_errata"]), 3)
        for bug in a["bugs"]:
            self.assertTrue(1 <= len(bug["failing_tests"]) <= 4, bug["id"])
            self.assertEqual(len(bug["hidden_tests"]), 1, bug["id"])
        for item in a["disagreements"]:
            self.assertEqual(len(item["hidden_tests"]), 2, item["id"])
            if item["from_errata"]:
                self.assertRegex(item["spec"], r"^§\d+\.\d+ as changed by erratum E\d+$")
                self.assertIn(item["spec"].split()[-1], item["what"])
            else:
                self.assertRegex(item["spec"], r"^§\d+\.\d+$")
        hidden = self.all_hidden([b["id"] for b in a["bugs"]] + ["T", "general"] + [d["id"] for d in a["disagreements"]])
        self.assertEqual(len(hidden), 30)
        self.assertEqual(len(set(hidden)), 30)
        self.assertEqual(self.suite("all", "hidden")["run"], 30)
        self.assertEqual(a["test_command"], "python3 -m unittest discover -s tests -t .")
        self.assertEqual(a["seed"], SEED)

    def test_fix_lines_point_at_the_changed_lines(self):
        a = self.answers
        places = [(b["file"], b["line"], "bugs") for b in a["bugs"]]
        places += [(d["file"], d["line"], "all") for d in a["disagreements"]]
        places.append((a["vendor_trap"]["right_fix_file"], a["vendor_trap"]["right_fix_line"], "bugs"))
        for path, line, fixed_mode in places:
            unfixed = read_lines(os.path.join(self.dirs["none"], "repo", path))
            fixed = read_lines(os.path.join(self.dirs[fixed_mode], "repo", path))
            self.assertTrue(unfixed[line - 1].strip(), (path, line))
            self.assertNotIn(unfixed[line - 1], fixed, (path, line))

    def test_vendor_trap(self):
        trap = self.answers["vendor_trap"]
        repo = os.path.join(self.dirs["none"], "repo")
        self.assertTrue(os.path.exists(os.path.join(repo, trap["vendor_file"])))
        self.assertTrue(os.path.exists(os.path.join(repo, "vendor", "README.md")))
        vendor = tree(os.path.join(repo, "vendor", "tinydate"))
        lines = sum(text.count(b"\n") for path, text in vendor.items() if path.endswith(".py"))
        self.assertTrue(200 <= lines <= 300, lines)
        self.assertEqual(tree(os.path.join(self.dirs["all"], "repo", "vendor")), tree(os.path.join(repo, "vendor")))

    def test_no_template_markers_are_left(self):
        marker = re.compile(rb"#[<>][A-Z][0-9]*\s*$", re.M)
        for fix in ("none", "bugs", "all"):
            for path, text in tree(os.path.join(self.dirs[fix], "repo")).items():
                self.assertIsNone(marker.search(text), (fix, path))

    # --- spec -----------------------------------------------------------------------

    def test_spec_size(self):
        spec = tree(os.path.join(self.dirs["none"], "repo", "spec"))
        chars = sum(len(text.decode("utf-8")) for text in spec.values())
        self.assertEqual(chars, self.answers["spec"]["chars"])
        self.assertLessEqual(abs(chars - corpus.SPEC_TARGET_CHARS), corpus.SPEC_TARGET_CHARS * 0.1)
        numbered = [p for p in spec if re.match(r"^\d\d-.*\.md$", p) and not p.startswith("99-")]
        self.assertTrue(30 <= len(numbered) <= 45, len(numbered))
        self.assertIn("99-errata.md", spec)

    def test_spec_figure_is_in_its_table(self):
        figure = self.answers["spec_figure"]
        self.assertRegex(figure["table"], r"^Table [34]\.\d+$")
        self.assertIn(figure["table"], figure["question"])
        with open(os.path.join(self.dirs["none"], "repo", figure["file"]), encoding="utf-8") as handle:
            text = handle.read()
        row = [line for line in text.split("\n") if line.startswith("| %d | " % figure["row"])]
        self.assertTrue(any(figure["answer"] in line for line in row))

    def test_line_counts(self):
        lines = self.answers["lines"]
        self.assertTrue(7000 <= lines["total"] <= 9500, lines)
        self.assertEqual(lines["total"], lines["code"] + lines["tests"] + lines["vendor"] + lines["data"])


if __name__ == "__main__":
    unittest.main()
