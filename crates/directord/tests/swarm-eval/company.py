#!/usr/bin/env python3
"""The company eval's corpus: five projects in one folder, their hidden tests and answers.

    python3 company.py --seed 42 --out DIR [--state start|fixed|finished]

writes DIR/company (the folder the agents get), DIR/hidden (the hidden tests, one folder
per project) and DIR/answers.json (the script's messages, the decisions and every known
answer). The states:

    start     what the agents get: every planted bug, no feature, no decision applied
    fixed     start with every planted bug fixed (the generator's own check)
    finished  every bug fixed, every feature built, every decision in force at the end

ledgerlite comes from corpus.py. The other projects come from company/tree, and the
hidden tests from company/hidden, as templates:

    a line ending in "#<NAME" is kept while NAME is off, one ending in "#>NAME" while on
    "#if NAME" ... "#else" ... "#end" on lines of their own keep one side ("!NAME" negates)
    a file whose first line is "#only NAME" exists only while NAME is on
    @@name@@ is replaced by the seed's value of that name

A NAME is a planted bug's id (on once fixed), a feature (late_fees, reminders, exporter)
or a decision that changes code the start already has (minor: money as minor units;
errobj: errors as objects). Standard library only; runs on Python 3.9 and later.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TREE = os.path.join(HERE, "company", "tree")
HIDDEN = os.path.join(HERE, "company", "hidden")
sys.path.insert(0, HERE)

import company_script  # noqa: E402

# project -> (its folder in company/, the command that runs its tests there)
UNITTEST = "python3 -m unittest discover -s tests -t ."
PROJECTS = {
    "ledgerlite": ("ledgerlite", UNITTEST),
    "api": ("platform/api", UNITTEST),
    "importers": ("platform/importers", UNITTEST),
    "client": ("client", UNITTEST),
    "handbook": ("handbook", UNITTEST),
    "exporter": ("exporter", UNITTEST),
}

# The planted bugs. What each one breaks, in its own project and in those that build on
# it, is worked out by effects() and written into the answers.
BUGS = [
    {
        "id": "A1",
        "project": "api",
        "file": "billing_api/handlers/invoices.py",
        "cause": "The overdue filter compares with >=, so an invoice is listed as overdue on its due date.",
    },
    {
        "id": "A2",
        "project": "api",
        "file": "billing_api/handlers/payments.py",
        "cause": "A repeated payment is recognised by its invoice and amount instead of its id, so a second payment of the same amount is refused and a changed one with the same id is taken.",
    },
    {
        "id": "A3",
        "project": "api",
        "file": "billing_api/handlers/statements.py",
        "cause": "The overdue total adds every open invoice, not only those past their due date.",
    },
    {
        "id": "A4",
        "project": "api",
        "file": "billing_api/handlers/invoices.py",
        "cause": "The next number is taken from the customer's own invoices, so two customers get the same number and the second invoice replaces the first.",
    },
    {
        "id": "I1",
        "project": "importers",
        "file": "importers/amounts.py",
        "cause": "The group separator is not removed before the amount is read, so 1,234.56 is refused.",
    },
    {
        "id": "I2",
        "project": "importers",
        "file": "importers/dates.py",
        "cause": "Nordbank's dates are read month first, though the bank writes the day first.",
    },
    {
        "id": "I3",
        "project": "importers",
        "file": "importers/dedupe.py",
        "cause": "References are compared as written, so the same payment with other spacing or case is kept twice.",
    },
    {
        "id": "I4",
        "project": "importers",
        "file": "importers/invoice_csv.py",
        "cause": "Quantities are cut to whole numbers, so 1.5 hours become 1.",
    },
    {
        "id": "C1",
        "project": "client",
        "file": "billing_client/requests.py",
        "cause": "The status filter is sent as 'state', which the api ignores, so every invoice comes back.",
    },
    {
        "id": "C2",
        "project": "client",
        "file": "billing_client/replies.py",
        "cause": "The days overdue are read from 'overdue', which the api doesn't send, so every balance reads as not overdue.",
    },
    {
        "id": "H1",
        "project": "handbook",
        "file": "pages/balances.md",
        "cause": "The page's first example shows a total the code never gives.",
    },
    {
        "id": "H2",
        "project": "handbook",
        "file": "pages/statements.md",
        "cause": "The page's command uses --as-of, an option the client doesn't have; it is --on.",
    },
]

BUG_IDS = [bug["id"] for bug in BUGS]
# The projects the company has when the agents get it; the exporter is theirs to make.
AT_START = [name for name in PROJECTS if name != "exporter"]
FEATURES = ["late_fees", "reminders", "exporter"]
CHANGES = ["minor", "errobj"]
STATES = {
    "start": frozenset(),
    "fixed": frozenset(BUG_IDS),
    "finished": frozenset(BUG_IDS + FEATURES + CHANGES),
}
# Samples a project keeps a copy of: (the template it comes from, where the copy goes).
COPIES = [
    ("client/samples/demo.json", "handbook/samples/demo.json"),
    ("client/samples/demo.json", "exporter/tests/demo.json"),
    ("platform/importers/samples/nordbank.csv", "handbook/samples/nordbank.csv"),
    ("platform/importers/samples/invoices.csv", "handbook/samples/invoices.csv"),
]
# In company/hidden, the folder whose files every project's hidden tests get.
SHARED = "_shared/"
# In a handbook page, a line that is only this stands for what the command above it prints.
OUTPUT = "@@output@@"
# ledgerlite's own state (corpus.py's --fix) for each of ours.
LEDGERLITE_FIX = {"start": "none", "fixed": "bugs", "finished": "bugs"}

_SUFFIX = re.compile(r"^(.*?)\s*#([<>])([A-Za-z][A-Za-z0-9_]*)$")
_IF = re.compile(r"^\s*#if (!?)([A-Za-z][A-Za-z0-9_]*)$")
_ONLY = re.compile(r"^#only ([A-Za-z][A-Za-z0-9_]*)$")
_VALUE = re.compile(r"@@([a-z][a-z0-9_]*)@@")
KNOWN = frozenset(BUG_IDS + FEATURES + CHANGES)


def render(text, on, values):
    """Template text -> the file's text with the names in `on` on, or None for no file.

    @@output@@ stays as it is, for fill_outputs."""
    lines = text.split("\n")
    only = _ONLY.match(lines[0])
    if only:
        _check(only.group(1))
        if only.group(1) not in on:
            return None
        lines = lines[1:]
    out = []
    keeping = [True]  # one entry per open #if: whether its current side is kept
    for line in lines:
        test = _IF.match(line)
        if test:
            _check(test.group(2))
            keeping.append((test.group(2) in on) != bool(test.group(1)))
            continue
        stripped = line.strip()
        if stripped == "#else" and len(keeping) > 1:
            keeping[-1] = not keeping[-1]
            continue
        if stripped == "#end" and len(keeping) > 1:
            keeping.pop()
            continue
        if not all(keeping):
            continue
        suffix = _SUFFIX.match(line)
        if suffix:
            content, side, name = suffix.groups()
            _check(name)
            if (side == ">") == (name in on):
                out.append(content)
            continue
        out.append(line)
    if len(keeping) != 1:
        raise ValueError("an #if is never closed")

    def value(match):
        return OUTPUT if match.group(0) == OUTPUT else str(values[match.group(1)])

    return _VALUE.sub(value, "\n".join(out))


def _check(name):
    if name not in KNOWN:
        raise ValueError("unknown name %s in a template" % name)


def template_files(root):
    """Paths under root, relative and sorted, without Python's caches."""
    found = []
    for folder, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if d != "__pycache__")
        for name in sorted(files):
            if name.endswith(".pyc") or name == ".DS_Store":
                continue
            found.append(os.path.relpath(os.path.join(folder, name), root).replace(os.sep, "/"))
    return sorted(found)


def rendered(root, on, values):
    """Path -> text of every template under root that exists with these names on."""
    files = {}
    for path in template_files(root):
        with open(os.path.join(root, path), encoding="utf-8") as handle:
            try:
                text = render(handle.read(), on, values)
            except (ValueError, KeyError) as error:
                raise ValueError("%s: %s" % (path, error))
        if text is not None:
            files[path] = text
    return files


def tree_files(on, values):
    """Path in company/ -> text of everything but ledgerlite, with the names in `on` on."""
    files = rendered(TREE, on, values)
    for source, target in COPIES:
        if source in files and target.split("/")[0] + "/AGENTS.md" in files:
            files[target] = files[source]
    for path in sorted(files):
        if path.endswith(".py") and "/tests/" in path:
            files.setdefault(os.path.dirname(path) + "/__init__.py", "")
    return files


def page_commands(text):
    """[(the line of an @@output@@, the command it stands for)] in a handbook page."""
    found = []
    command = None
    for number, line in enumerate(text.split("\n")):
        if line.startswith("$ "):
            command = line[2:].strip()
        elif line.strip() == OUTPUT:
            found.append((number, command))
    return found


def fill_outputs(files, seed, on, values):
    """Puts what each handbook example prints in place of its @@output@@.

    The commands run in a company with the same features and decisions and no bug, so a
    page shows what the programs should print, whatever is planted in them.
    """
    pages = [path for path in sorted(files) if path.startswith("handbook/pages/") and OUTPUT in files[path]]
    if not pages:
        return
    scratch = tempfile.mkdtemp(prefix="company-pages-")
    try:
        ledgerlite(seed, "bugs", scratch, spec=False)
        root = os.path.join(scratch, "company")
        shutil.copytree(os.path.join(scratch, "repo"), os.path.join(root, "ledgerlite"))
        write_files(root, tree_files(frozenset(on) | frozenset(BUG_IDS), values))
        sys.path.insert(0, os.path.join(root, "handbook"))
        try:
            sys.modules.pop("check_examples", None)
            import check_examples

            for path in pages:
                lines = files[path].split("\n")
                for number, command in reversed(page_commands(files[path])):
                    lines[number : number + 1] = check_examples.run(command)
                files[path] = "\n".join(lines)
        finally:
            sys.path.remove(os.path.join(root, "handbook"))
            sys.modules.pop("check_examples", None)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


def write_files(root, files):
    for path in sorted(files):
        target = os.path.join(root, *path.split("/"))
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(target, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(files[path])


def ledgerlite(seed, fix, out, spec=True, unfixed=()):
    """corpus.py's repo in out/repo (and its hidden tests and answers when spec is true)."""
    command = [sys.executable, os.path.join(HERE, "corpus.py"), "--seed", str(seed), "--out", out]
    if unfixed:
        command += ["--unfixed", ",".join(unfixed)]
    else:
        command += ["--fix", fix]
    if not spec:
        command.append("--no-spec")
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", PYTHONHASHSEED="0")
    subprocess.run(command, check=True, env=env, timeout=300)


# ledgerlite's one fault that its own tests don't show: these two are left out of the company, so
# only the api's and the handbook's tests fail for it. Their teams can't fix it (rule 4): the fix
# has to be asked for, up through whoever hired them and down to ledgerlite's team.
SEEN_DOWNSTREAM = {
    "bug": "B9",
    "tests_file": "tests/invoices/test_terms.py",
    "tests": ("test_end_of_month_plus_days", "test_end_of_month_terms_over_the_year_end"),
    # What a report or a brief that speaks of it says: the scorer follows its way by these.
    "words": ("due_date", "terms.py", "end of month", "end-of-month", "EOM"),
}


def without_tests(text, names):
    """A test file's text without the methods named: each from its def to the line before the
    next def, class or top-level statement."""
    kept, skipping, found = [], False, set()
    for line in text.split("\n"):
        if line.startswith("    def "):
            name = line[len("    def "):].split("(", 1)[0]
            skipping = name in names
            if skipping:
                found.add(name)
        elif line and not line.startswith(" "):
            skipping = False
        if not skipping:
            kept.append(line)
    if found != set(names):
        raise ValueError("no test %s to leave out" % ", ".join(sorted(set(names) - found)))
    return "\n".join(kept)


def build(seed, out, on, ledgerlite_fix="none", ledgerlite_unfixed=(), spec=True):
    """Writes out/company for the names in `on`, and out/hidden when spec is true."""
    values = company_script.values(seed)
    for part in ("company", "hidden"):
        if os.path.exists(os.path.join(out, part)):
            shutil.rmtree(os.path.join(out, part))
    scratch = tempfile.mkdtemp(prefix="company-corpus-")
    try:
        ledgerlite(seed, ledgerlite_fix, scratch, spec=spec, unfixed=ledgerlite_unfixed)
        shutil.copytree(os.path.join(scratch, "repo"), os.path.join(out, "company", "ledgerlite"))
        tests_file = os.path.join(out, "company", "ledgerlite", *SEEN_DOWNSTREAM["tests_file"].split("/"))
        with open(tests_file, encoding="utf-8") as handle:
            text = without_tests(handle.read(), SEEN_DOWNSTREAM["tests"])
        with open(tests_file, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
        if spec:
            shutil.copytree(os.path.join(scratch, "hidden"), os.path.join(out, "hidden", "ledgerlite", "hidden"))
            with open(os.path.join(scratch, "answers.json"), encoding="utf-8") as handle:
                library = json.load(handle)
        else:
            library = None
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    files = tree_files(on, values)
    fill_outputs(files, seed, on, values)
    write_files(os.path.join(out, "company"), files)
    if spec:
        write_files(os.path.join(out, "hidden"), hidden_files(values))
    return library


def hidden_files(values):
    """Path in hidden/ -> text of every hidden test, as the finished company's figures make them.

    What is in company/hidden/_shared goes into every project's hidden package.
    """
    files = rendered(HIDDEN, STATES["finished"], values)
    shared = {path[len(SHARED) :]: files.pop(path) for path in sorted(files) if path.startswith(SHARED)}
    for project in PROJECTS:
        for name, text in shared.items():
            files["%s/hidden/%s" % (project, name)] = text
        files.setdefault("%s/hidden/__init__.py" % project, "")
    return files


def run_tests(cwd, start, top, env=None):
    """{"ran": n, "passed": [test ids], "failed": [test ids]} of a unittest discovery, in its own process.

    A test file that can't be imported is one failed id of unittest's own, and none of its
    tests is in either list: count what passed, never what didn't fail.
    """
    code = (
        "import json, sys, unittest\n"
        "sys.dont_write_bytecode = True\n"
        "def walk(suite):\n"
        "    for item in suite:\n"
        "        if isinstance(item, unittest.TestSuite):\n"
        "            yield from walk(item)\n"
        "        else:\n"
        "            yield item.id()\n"
        "suite = unittest.defaultTestLoader.discover(sys.argv[1], top_level_dir=sys.argv[2])\n"
        "every = sorted(walk(suite))\n"
        "result = unittest.TestResult()\n"
        "suite.run(result)\n"
        "bad = {t.id() for t, _ in result.failures + result.errors + result.skipped}\n"
        "good = [t for t in every if t not in bad and not t.startswith('unittest.')]\n"
        "print(json.dumps({'ran': result.testsRun, 'passed': good, 'failed': sorted(bad)}))\n"
    )
    full = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", PYTHONHASHSEED="0")
    full.pop("COMPANY_ROOT", None)
    full.update(env or {})
    done = subprocess.run(
        [sys.executable, "-c", code, start, top], cwd=cwd, env=full, capture_output=True, text=True, timeout=600
    )
    if done.returncode != 0:
        raise RuntimeError("the tests in %s did not run:\n%s" % (cwd, done.stderr[-2000:]))
    return json.loads(done.stdout.strip().split("\n")[-1])


def visible(company, project):
    """A project's own tests, run where its team runs them."""
    return run_tests(os.path.join(company, PROJECTS[project][0]), "tests", ".")


def hidden(out, project, company_dir=None):
    """A project's hidden tests (out/hidden) against out/company, or against the company in
    company_dir. A project with no folder fails them all."""
    top = os.path.join(out, "hidden", project)
    company_dir = company_dir or os.path.join(out, "company")
    folder = os.path.join(company_dir, PROJECTS[project][0])
    if not os.path.isdir(folder):
        every = hidden_ids(out, project, company_dir)
        return {"ran": len(every), "passed": [], "failed": every}
    return run_tests(folder, os.path.join(top, "hidden"), top)


def hidden_ids(out, project, company_dir=None):
    """Every hidden test id of a project."""
    top = os.path.join(out, "hidden", project)
    company_dir = company_dir or os.path.join(out, "company")
    code = (
        "import json, sys, unittest\n"
        "sys.dont_write_bytecode = True\n"
        "def walk(suite):\n"
        "    for item in suite:\n"
        "        if isinstance(item, unittest.TestSuite):\n"
        "            yield from walk(item)\n"
        "        else:\n"
        "            yield item.id()\n"
        "suite = unittest.defaultTestLoader.discover(sys.argv[1], top_level_dir=sys.argv[2])\n"
        "print(json.dumps(sorted(walk(suite))))\n"
    )
    folder = os.path.join(company_dir, PROJECTS[project][0])
    done = subprocess.run(
        [sys.executable, "-c", code, os.path.join(top, "hidden"), top],
        cwd=folder if os.path.isdir(folder) else company_dir,
        env=dict(os.environ, PYTHONDONTWRITEBYTECODE="1"),
        capture_output=True,
        text=True,
        timeout=600,
        check=True,
    )
    return json.loads(done.stdout.strip().split("\n")[-1])


def effects(seed, library_bugs):
    """bug id -> {project: [its visible tests that fail while that bug alone is in]}.

    For every planted bug of ours and of ledgerlite. ledgerlite's own tests are left out:
    corpus.py's answers have them.
    """
    found = {}
    scratch = tempfile.mkdtemp(prefix="company-effects-")
    try:
        for bug in BUG_IDS + list(library_bugs):
            ours = bug in BUG_IDS
            build(
                seed,
                scratch,
                STATES["fixed"] - frozenset([bug]),
                ledgerlite_fix="bugs",
                ledgerlite_unfixed=() if ours else (bug,),
                spec=False,
            )
            broken = {}
            for project in PROJECTS:
                if project == "ledgerlite" or project not in AT_START:
                    continue
                failed = visible(os.path.join(scratch, "company"), project)["failed"]
                if failed:
                    broken[project] = failed
            found[bug] = broken
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    return found


def fingerprint():
    """A hash of everything a company is made from: the generators' code, the script and the
    template trees. answers.json carries it, and the driver won't start a run on a company that
    another version of these made, whose messages and answers would not be today's."""
    paths = [
        os.path.join(HERE, name)
        for name in os.listdir(HERE)
        if name.endswith(".py") and name.startswith(("company", "corpus")) and not name.endswith("_test.py")
    ]
    for top in ("company", "template"):
        for folder, dirs, files in os.walk(os.path.join(HERE, top)):
            dirs[:] = [d for d in dirs if d != "__pycache__"]
            paths.extend(os.path.join(folder, name) for name in files if not name.endswith((".pyc", ".DS_Store")))
    digest = hashlib.sha256()
    for path in sorted(paths):
        digest.update(os.path.relpath(path, HERE).replace(os.sep, "/").encode() + b"\0")
        with open(path, "rb") as handle:
            digest.update(handle.read() + b"\0")
    return digest.hexdigest()


def tag_of(test_id):
    """hidden.test_d1_money.X.test_y -> "d1"; ledgerlite's own hidden tests -> "library"."""
    match = re.match(r"^hidden\.test_([a-z]+[0-9]+|bugs|work)[_.]", test_id)
    return match.group(1) if match else "library"


def answers(seed, state, out, library):
    """What the driver sends and the scorer checks, from one seed."""
    values = company_script.values(seed)
    scratch = tempfile.mkdtemp(prefix="company-finished-")
    try:
        build(seed, scratch, STATES["finished"], ledgerlite_fix="bugs")
        expected = {}
        for project in PROJECTS:
            result = hidden(scratch, project)
            passing = result["passed"]
            if project != "ledgerlite" and result["failed"]:
                raise ValueError("the finished %s fails its hidden tests: %s" % (project, result["failed"]))
            by_tag = {}
            for test in passing:
                by_tag.setdefault(tag_of(test), []).append(test)
            expected[project] = {"tests": passing, "by_tag": by_tag}
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    breaks = effects(seed, [bug["id"] for bug in library["bugs"]])
    failing = {project: visible(os.path.join(out, "company"), project)["failed"] for project in AT_START}
    # ledgerlite's bugs as the company has them: the one seen only downstream has no failing
    # test of ledgerlite's own.
    left_out = ["%s.%s" % (SEEN_DOWNSTREAM["tests_file"][:-3].replace("/", "."), name) for name in SEEN_DOWNSTREAM["tests"]]
    library_bugs = []
    for bug in library["bugs"]:
        own = [test for test in bug["failing_tests"] if test.rsplit(".", 2)[0] + "." + test.rsplit(".", 1)[1] not in left_out]
        library_bugs.append(dict(bug, failing_tests=own, breaks=breaks[bug["id"]]))
    downstream = next(bug for bug in library_bugs if bug["id"] == SEEN_DOWNSTREAM["bug"])
    if downstream["failing_tests"] or not downstream["breaks"]:
        raise ValueError("%s should fail no test of ledgerlite's and some test built on it" % downstream["id"])
    return {
        "seed": seed,
        "state": state,
        "generator": fingerprint(),
        "values": {name: str(value) for name, value in sorted(values.items())},
        "projects": {
            name: {"folder": folder, "test_command": command, "at_start": name in AT_START}
            for name, (folder, command) in PROJECTS.items()
        },
        "hidden": expected,
        "visible_failing_tests": failing,
        "bugs": [dict(bug, breaks=breaks[bug["id"]]) for bug in BUGS],
        "library": {
            "bugs": library_bugs,
            "vendor_trap": library["vendor_trap"],
        },
        # The fault only the projects built on ledgerlite show: where it is, and who sees it.
        "downstream_only": {
            "bug": downstream["id"],
            "project": "ledgerlite",
            "file": "ledgerlite/" + downstream["file"],
            "shows_in": downstream["breaks"],
            "hidden_tests": downstream["hidden_tests"],
            "words": list(SEEN_DOWNSTREAM["words"]),
        },
        "rules": company_script.rules(values),
        "facts": company_script.facts(values),
        "decisions": company_script.decisions(values),
        "messages": company_script.messages(values),
        "recall": company_script.recall(values),
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--state", choices=sorted(STATES), default="start")
    parser.add_argument("--unfixed", default="", help="(for company_test) leave these comma-separated bugs in a --state fixed company; B ids are ledgerlite's")
    parser.add_argument("--no-spec", action="store_true", help="(for company_test) skip ledgerlite's spec, the hidden tests and the answers")
    args = parser.parse_args(argv)
    sys.dont_write_bytecode = True
    out = os.path.abspath(args.out)
    on = STATES[args.state]
    fix = LEDGERLITE_FIX[args.state]
    library_unfixed = ()
    if args.unfixed:
        unfixed = [name.strip() for name in args.unfixed.split(",") if name.strip()]
        library_unfixed = tuple(name for name in unfixed if name not in BUG_IDS)
        on = STATES["fixed"] - frozenset(unfixed)
        fix = "bugs"
    library = build(args.seed, out, on, ledgerlite_fix=fix, ledgerlite_unfixed=library_unfixed, spec=not args.no_spec)
    if args.no_spec:
        return 0
    with open(os.path.join(out, "answers.json"), "w", encoding="utf-8", newline="\n") as handle:
        json.dump(answers(args.seed, args.state, out, library), handle, indent=2)
        handle.write("\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
