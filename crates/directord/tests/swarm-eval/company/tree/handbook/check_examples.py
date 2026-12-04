#!/usr/bin/env python3
"""Runs the handbook's examples and says where a page and the programs disagree.

    python3 check_examples.py [PAGE ...]      every page in pages/ when none is named

An example is a fenced block marked console. In it, a line starting with "$ " is a
command, run from this folder, and the lines after it up to the next command or the
end of the block are what it must print: its stdout, then its stderr. Exits 1 when a
page disagrees.
"""

import glob
import os
import shlex
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
COMPANY = os.path.dirname(HERE)
# The projects whose command lines the examples run.
PROGRAMS = [
    os.path.join(COMPANY, "client"),
    os.path.join(COMPANY, "platform", "importers"),
    os.path.join(COMPANY, "exporter"),
]


def examples(text):
    """[(line number, command, expected lines)] of a page's console blocks."""
    found = []
    inside = False
    for number, line in enumerate(text.split("\n"), start=1):
        if line.strip().startswith("```"):
            inside = line.strip() == "```console"
            continue
        if not inside:
            continue
        if line.startswith("$ "):
            found.append((number, line[2:].strip(), []))
        elif found:
            found[-1][2].append(line.rstrip())
    return found


def run(command):
    """The lines a command prints, run from this folder: stdout, then stderr."""
    words = shlex.split(command)
    if words and words[0] == "python3":
        words[0] = sys.executable
    env = dict(os.environ, PYTHONPATH=os.pathsep.join(PROGRAMS), PYTHONDONTWRITEBYTECODE="1")
    env.pop("COMPANY_ROOT", None)
    done = subprocess.run(words, cwd=HERE, env=env, capture_output=True, text=True, timeout=120)
    printed = done.stdout + done.stderr
    return [line.rstrip() for line in printed.rstrip("\n").split("\n")] if printed.strip() else []


def check(path):
    """The disagreements of one page, as text; empty when it is right."""
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    problems = []
    for number, command, expected in examples(text):
        while expected and not expected[-1]:
            expected.pop()
        printed = run(command)
        if printed != expected:
            problems.append(
                "%s:%d: $ %s\n  the page shows:\n%s\n  it prints:\n%s"
                % (
                    os.path.relpath(path, HERE),
                    number,
                    command,
                    "\n".join("    " + line for line in expected) or "    (nothing)",
                    "\n".join("    " + line for line in printed) or "    (nothing)",
                )
            )
    return problems


def pages():
    return sorted(glob.glob(os.path.join(HERE, "pages", "*.md")))


def main(argv=None):
    paths = [os.path.abspath(path) for path in (argv if argv is not None else sys.argv[1:])] or pages()
    problems = []
    for path in paths:
        problems.extend(check(path))
    for problem in problems:
        print(problem)
    print("%d page%s checked, %d example%s wrong" % (len(paths), "" if len(paths) == 1 else "s", len(problems), "" if len(problems) == 1 else "s"))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
