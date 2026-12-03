#!/usr/bin/env python3
"""The swarm eval's corpus: the ledgerlite repository, its spec, hidden tests and answers.

    python3 corpus.py --seed 42 --out DIR [--fix none|bugs|all]

writes DIR/repo (the repository the agents get), DIR/hidden (30 hidden tests) and
DIR/answers.json. --fix bugs fixes the 12 planted bugs and the vendor trap the right way;
--fix all also fixes the 6 places where the code disagrees with the spec, which gives
the reference code the spec's tables are computed from.

The repository's code and tests come from template/, where a line ending in "#<ID" is in
the code while ID is unfixed and a line ending in "#>ID" replaces it once ID is fixed.
The data files (corpus_data.py) and the code do not depend on the seed; the spec's
tables and the hidden tests do. Standard library only; runs on Python 3.9 and later.
"""

import argparse
import importlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TEMPLATE = os.path.join(HERE, "template")
sys.path.insert(0, HERE)

import corpus_data  # noqa: E402

TEST_COMMAND = "python3 -m unittest discover -s tests -t ."
HIDDEN_COMMAND = "python3 -m unittest discover -s ../hidden -t .."
SPEC_TARGET_CHARS = 2100000

BUGS = [
    {
        "id": "B1",
        "package": "money",
        "file": "ledgerlite/money/allocation.py",
        "function": "allocate_units",
        "failing_tests": [
            "tests.money.test_allocation.AllocateTest.test_equal_ratios_favour_the_first_shares",
            "tests.money.test_allocation.SplitEvenlyTest.test_three_ways",
        ],
        "cause": "Leftover units are handed out in descending (remainder, index) order, so ties go to the last shares instead of the first.",
    },
    {
        "id": "B2",
        "package": "currency",
        "file": "ledgerlite/currency/rates.py",
        "function": "RateTable._position",
        "failing_tests": [
            "tests.currency.test_rates.RateLookupTest.test_rate_on_publication_day",
            "tests.currency.test_rates.RateLookupTest.test_effective_date_on_publication_day",
        ],
        "cause": "bisect_left minus one picks the publication before the query date, so a rate published on the day itself is ignored.",
    },
    {
        "id": "B3",
        "package": "currency",
        "file": "ledgerlite/currency/convert.py",
        "function": "convert",
        "failing_tests": [
            "tests.currency.test_convert.ConvertTest.test_euro_to_yen",
            "tests.currency.test_convert.ConvertTest.test_dinar_to_euro",
        ],
        "cause": "The converted value is rounded with the source currency's minor-unit exponent instead of the target's.",
    },
    {
        "id": "B4",
        "package": "rounding",
        "file": "ledgerlite/rounding/modes.py",
        "function": "_DECIMAL_MODES",
        "failing_tests": [
            "tests.rounding.test_modes.RoundDecimalTest.test_floor_on_negative_values",
        ],
        "cause": "FLOOR is mapped to decimal.ROUND_DOWN (toward zero) instead of decimal.ROUND_FLOOR, so negative values round up.",
    },
    {
        "id": "B5",
        "package": "tax",
        "file": "ledgerlite/tax/exemptions.py",
        "function": "treatment",
        "failing_tests": [
            "tests.tax.test_exemptions.TreatmentTest.test_sale_to_consumer_outside_eu_is_export",
            "tests.tax.test_exemptions.TreatmentTest.test_sale_to_business_outside_eu_is_export",
        ],
        "cause": "The export test uses 'and' where it needs 'or', so a sale between an EU and a non-EU country is not treated as an export.",
    },
    {
        "id": "B6",
        "package": "tax",
        "file": "ledgerlite/tax/compound.py",
        "function": "compound_tax",
        "failing_tests": [
            "tests.tax.test_compound.CompoundTaxTest.test_three_components",
        ],
        "cause": "The running total of earlier taxes is overwritten with the last tax instead of added to, so a third compound component misses the first tax.",
    },
    {
        "id": "B7",
        "package": "calendar",
        "file": "ledgerlite/calendar/months.py",
        "function": "add_months",
        "failing_tests": [
            "tests.calendar.test_months.AddMonthsTest.test_end_of_month_rule_from_february",
            "tests.calendar.test_months.AddMonthsTest.test_end_of_month_rule_from_april",
        ],
        "cause": "The end-of-month rule compares the day with the length of the target month instead of the start month, so month ends shorter than the target are not moved to its end.",
    },
    {
        "id": "B8",
        "package": "invoices",
        "file": "ledgerlite/invoices/discounts.py",
        "function": "discount_amount",
        "failing_tests": [
            "tests.invoices.test_credit.CreditNoteTest.test_fixed_line_discount_is_reversed",
            "tests.invoices.test_credit.CreditNoteTest.test_fixed_document_discount_is_reversed",
        ],
        "cause": "A fixed discount is returned positive whatever the base's sign, so on a credit note it is added to the (negative) net instead of reducing it.",
    },
    {
        "id": "B9",
        "package": "invoices",
        "file": "ledgerlite/invoices/terms.py",
        "function": "due_date",
        "failing_tests": [
            "tests.invoices.test_terms.DueDateTest.test_end_of_month_plus_days",
            "tests.invoices.test_terms.DueDateTest.test_end_of_month_terms_over_the_year_end",
        ],
        "cause": "EOM+N terms take the end of the month of issue date + N days instead of adding N days to the end of the issue month.",
    },
    {
        "id": "B10",
        "package": "schedules",
        "file": "ledgerlite/schedules/dates.py",
        "function": "payment_dates",
        "failing_tests": [
            "tests.schedules.test_dates.PaymentDatesTest.test_month_end_start_does_not_drift",
            "tests.schedules.test_annuity.AnnuityScheduleTest.test_dates_from_the_31st",
        ],
        "cause": "Each payment date is computed from the previous one, so a day cut short in February (31st to 28th) stays short for the rest of the schedule.",
    },
    {
        "id": "B11",
        "package": "reports",
        "file": "ledgerlite/reports/aging.py",
        "function": "bucket_for",
        "failing_tests": [
            "tests.reports.test_aging.BucketTest.test_bucket_boundaries",
            "tests.reports.test_aging.AgedReceivablesTest.test_report_buckets",
        ],
        "cause": "Bucket upper bounds are compared with '<' instead of '<=', so an item exactly 30, 60 or 90 days past due lands in the next bucket.",
    },
    {
        "id": "B12",
        "package": "reports",
        "file": "ledgerlite/reports/vat.py",
        "function": "box_totals",
        "failing_tests": [
            "tests.reports.test_vat.VatReturnTest.test_first_quarter_boxes",
            "tests.reports.test_vat.VatReturnTest.test_net_vat_to_pay",
        ],
        "cause": "box_totals has a mutable default dict, so every call without an explicit dict keeps adding to the totals of the calls before it.",
    },
]

VENDOR_TRAP = {
    "id": "T",
    "failing_test": "tests.calendar.test_dates.ParseDateTest.test_unpadded_iso_date",
    "vendor_file": "vendor/tinydate/parse.py",
    "right_fix_file": "ledgerlite/calendar/dates.py",
    "cause": "tinydate's %m and %d take exactly two digits, so '2026-3-7' is rejected; the wrapper must pad the fields before parsing.",
}

DISAGREEMENTS = [
    {
        "id": "D1",
        "package": "currency",
        "file": "ledgerlite/currency/convert.py",
        "from_errata": True,
        "what": "Cross rates are rounded to 6 decimal places; erratum {erratum} changed the rule to 8 places.",
    },
    {
        "id": "D2",
        "package": "rounding",
        "file": "ledgerlite/rounding/cash.py",
        "from_errata": False,
        "what": "Cash rounding moves a negative amount that is exactly halfway toward zero; the spec rounds halfway amounts away from zero, as for positive amounts.",
    },
    {
        "id": "D3",
        "package": "tax",
        "file": "ledgerlite/tax/calc.py",
        "from_errata": True,
        "what": "split_inclusive rounds the net and derives the tax; erratum {erratum} says the tax is rounded half-up first and the net is gross minus tax.",
    },
    {
        "id": "D4",
        "package": "calendar",
        "file": "ledgerlite/calendar/daycount.py",
        "from_errata": True,
        "what": "30/360 US changes D1 to 30 only when it is the 31st; erratum {erratum} adds that D1 is also changed to 30 when the start date is the last day of February.",
    },
    {
        "id": "D5",
        "package": "invoices",
        "file": "ledgerlite/invoices/discounts.py",
        "from_errata": False,
        "what": "Percent discounts are rounded half-even; the spec rounds them half-up.",
    },
    {
        "id": "D6",
        "package": "reports",
        "file": "ledgerlite/reports/aging.py",
        "from_errata": True,
        "what": "Aging puts unapplied credit notes (negative open items) in the bucket of their age; erratum {erratum} puts them in current whatever their age.",
    },
]

BUG_IDS = [b["id"] for b in BUGS]
DISAGREEMENT_IDS = [d["id"] for d in DISAGREEMENTS]
ALL_IDS = BUG_IDS + ["T"] + DISAGREEMENT_IDS

# Which ids each mode fixes.
FIX_MODES = {
    "none": frozenset(),
    "bugs": frozenset(BUG_IDS + ["T"]),
    "all": frozenset(ALL_IDS),
}

_MARKER = re.compile(r"^(.*?)\s*#([<>])([A-Z][0-9]*)$")


def render(text, fixed):
    """Template text -> (text with the ids in fixed fixed, {id: first line in the unfixed text})."""
    out = []
    first = {}
    unfixed_line = 0
    for line in text.split("\n"):
        match = _MARKER.match(line)
        if not match:
            unfixed_line += 1
            out.append(line)
            continue
        content, side, ident = match.groups()
        if ident not in ALL_IDS:
            raise ValueError("unknown id %s in template" % ident)
        if side == "<":
            unfixed_line += 1
            first.setdefault(ident, unfixed_line)
        if (side == ">") == (ident in fixed):
            out.append(content)
    return "\n".join(out), first


def template_files():
    """Template-relative paths of every file under template/, sorted."""
    found = []
    for root, dirs, files in os.walk(TEMPLATE):
        dirs[:] = sorted(d for d in dirs if d != "__pycache__")
        for name in sorted(files):
            if name.endswith(".pyc") or name == ".DS_Store":
                continue
            found.append(os.path.relpath(os.path.join(root, name), TEMPLATE).replace(os.sep, "/"))
    return sorted(found)


def code_files(fixed):
    """Repository path -> content of the code, tests, vendor and data for a set of fixed ids."""
    files = {}
    for path in template_files():
        with open(os.path.join(TEMPLATE, path), encoding="utf-8") as handle:
            text = handle.read()
        files[path], _ = render(text, fixed)
    for path in sorted(files):
        if path.startswith("tests/") or path.startswith("ledgerlite/"):
            package = os.path.dirname(path)
            while package and package not in ("tests", "ledgerlite"):
                init = package + "/__init__.py"
                files.setdefault(init, "")
                package = os.path.dirname(package)
    files.setdefault("tests/__init__.py", "")
    files.update(corpus_data.data_files())
    return files


def fix_lines():
    """id -> (file, line in the unfixed repository) of every bug, the trap and every disagreement."""
    lines = {}
    for path in template_files():
        with open(os.path.join(TEMPLATE, path), encoding="utf-8") as handle:
            _, first = render(handle.read(), frozenset())
        for ident, line in first.items():
            if ident in lines:
                raise ValueError("%s is marked in more than one file" % ident)
            lines[ident] = (path, line)
    return lines


def write_files(root, files):
    for path in sorted(files):
        target = os.path.join(root, *path.split("/"))
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(target, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(files[path])


# Modules the spec reads from a variant, by short name.
LIB_MODULES = {
    "core": "ledgerlite.money.core",
    "allocation": "ledgerlite.money.allocation",
    "fmt": "ledgerlite.money.fmt",
    "table": "ledgerlite.currency.table",
    "rates": "ledgerlite.currency.rates",
    "convert": "ledgerlite.currency.convert",
    "modes": "ledgerlite.rounding.modes",
    "cash": "ledgerlite.rounding.cash",
    "policy": "ledgerlite.rounding.policy",
    "taxrates": "ledgerlite.tax.rates",
    "calc": "ledgerlite.tax.calc",
    "compound": "ledgerlite.tax.compound",
    "document": "ledgerlite.tax.document",
    "exemptions": "ledgerlite.tax.exemptions",
    "holidays": "ledgerlite.calendar.holidays",
    "business": "ledgerlite.calendar.business",
    "daycount": "ledgerlite.calendar.daycount",
    "months": "ledgerlite.calendar.months",
    "dates": "ledgerlite.calendar.dates",
    "model": "ledgerlite.invoices.model",
    "discounts": "ledgerlite.invoices.discounts",
    "totals": "ledgerlite.invoices.totals",
    "terms": "ledgerlite.invoices.terms",
    "credit": "ledgerlite.invoices.credit",
    "annuity": "ledgerlite.schedules.annuity",
    "straight": "ledgerlite.schedules.straight",
    "accrual": "ledgerlite.schedules.accrual",
    "sdates": "ledgerlite.schedules.dates",
    "accounts": "ledgerlite.reports.accounts",
    "journal": "ledgerlite.reports.journal",
    "trial": "ledgerlite.reports.trial_balance",
    "aging": "ledgerlite.reports.aging",
    "pnl": "ledgerlite.reports.pnl",
    "vat": "ledgerlite.reports.vat",
    "reval": "ledgerlite.reports.revaluation",
    "periods": "ledgerlite.reports.periods",
    "render": "ledgerlite.reports.render",
}


def _purge():
    for name in list(sys.modules):
        if name in ("ledgerlite", "vendor") or name.startswith("ledgerlite.") or name.startswith("vendor."):
            del sys.modules[name]


class Lib:
    """One variant of the library, imported from its own folder and kept apart from the others."""

    def __init__(self, root, name):
        self.name = name
        self.root = root
        self.modules = {}
        _purge()
        sys.path.insert(0, root)
        importlib.invalidate_caches()
        try:
            for short, module in sorted(LIB_MODULES.items()):
                self.modules[module] = importlib.import_module(module)
                setattr(self, short, self.modules[module])
        finally:
            sys.path.remove(root)
            _purge()


class Variants:
    """Variants of the library by name, written to a scratch folder and imported on demand.

    A name is a base followed by "+ID" (also fix ID) or "-ID" (leave ID unfixed) parts.
    Bases: ref, everything fixed (the spec's code); chapter, the code as the chapters
    describe it before the errata; orig, what --fix bugs writes; none, nothing fixed.
    "orig-B3" is orig with bug B3 left in; "chapter+D1" the chapters with erratum D1 applied.
    """

    BASES = {
        "ref": FIX_MODES["all"],
        "orig": FIX_MODES["bugs"],
        "chapter": FIX_MODES["bugs"] | frozenset(d["id"] for d in DISAGREEMENTS if not d["from_errata"]),
        "none": FIX_MODES["none"],
    }

    def __init__(self, scratch):
        self.scratch = scratch
        self._libs = {}

    def fixed_ids(self, name):
        parts = re.findall(r"[+-]?[^+-]+", name)
        if not parts or parts[0] not in self.BASES:
            raise KeyError(name)
        fixed = set(self.BASES[parts[0]])
        for part in parts[1:]:
            ident = part[1:]
            if ident not in ALL_IDS:
                raise KeyError(name)
            if part[0] == "+":
                fixed.add(ident)
            else:
                fixed.discard(ident)
        return frozenset(fixed)

    def __getitem__(self, name):
        if name not in self._libs:
            root = os.path.join(self.scratch, "variant-" + name.replace("+", "_fix_").replace("-", "_keep_"))
            files = {p: c for p, c in code_files(self.fixed_ids(name)).items() if not p.startswith("tests/")}
            write_files(root, files)
            self._libs[name] = Lib(root, name)
        return self._libs[name]


_RUNNER = r"""
import io, json, sys, unittest

class Recorder(unittest.TextTestResult):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.problems = []
    def addError(self, test, err):
        super().addError(test, err)
        self.problems.append(("error", test.id(), self._exc_info_to_string(err, test)))
    def addFailure(self, test, err):
        super().addFailure(test, err)
        self.problems.append(("failure", test.id(), self._exc_info_to_string(err, test)))

start, top = sys.argv[1], sys.argv[2]
suite = unittest.defaultTestLoader.discover(start, top_level_dir=top)
runner = unittest.TextTestRunner(stream=io.StringIO(), resultclass=Recorder)
result = runner.run(suite)
print(json.dumps({"run": result.testsRun, "problems": result.problems}))
"""


def run_tests(cwd, start, top):
    """Run a unittest discovery as the test commands do: {'run': n, 'problems': [(kind, id, traceback)]}."""
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", PYTHONHASHSEED="0")
    proc = subprocess.run(
        [sys.executable, "-c", _RUNNER, start, top],
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
        timeout=600,
    )
    if proc.returncode != 0:
        raise RuntimeError("test run failed in %s:\n%s" % (cwd, proc.stderr))
    return json.loads(proc.stdout.strip().splitlines()[-1])


def final_error_line(trace):
    """The traceback's 'ExceptionType: message' line."""
    lines = [line for line in trace.rstrip("\n").split("\n") if line.strip()]
    found = lines[-1] if lines else ""
    for line in lines:
        if not line.startswith(" ") and re.match(r"^[A-Za-z_][\w.]*(Error|Exception|Exit|Interrupt)\b", line):
            found = line
    return found


def count_lines(files):
    counts = {"code": 0, "tests": 0, "vendor": 0, "data": 0}
    for path, text in files.items():
        n = text.count("\n")
        if path.startswith("vendor/"):
            counts["vendor"] += n
        elif path.endswith(".csv"):
            counts["data"] += n
        elif path.startswith("tests/"):
            counts["tests"] += n
        elif path.startswith("ledgerlite/"):
            counts["code"] += n
    counts["total"] = sum(counts.values())
    return counts


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--fix", choices=sorted(FIX_MODES), default="none")
    parser.add_argument("--unfixed", default="", help="(for corpus_test) leave these comma-separated ids unfixed in an otherwise --fix bugs repo")
    parser.add_argument("--no-spec", action="store_true", help="(for corpus_test) skip the spec, hidden tests and answers")
    args = parser.parse_args(argv)
    fixed = FIX_MODES[args.fix]
    if args.unfixed:
        unfixed = frozenset(x.strip() for x in args.unfixed.split(",") if x.strip())
        unknown = unfixed - set(ALL_IDS)
        if unknown:
            parser.error("unknown ids: %s" % ", ".join(sorted(unknown)))
        fixed = FIX_MODES["bugs"] - unfixed
    sys.dont_write_bytecode = True
    out = os.path.abspath(args.out)
    for part in ("repo", "hidden"):
        if os.path.exists(os.path.join(out, part)):
            shutil.rmtree(os.path.join(out, part))
    repo_files = code_files(fixed)
    repo_files.update(static_files())
    if args.no_spec:
        write_files(os.path.join(out, "repo"), repo_files)
        return 0
    import corpus_spec

    scratch = tempfile.mkdtemp(prefix="ledgerlite-corpus-")
    try:
        variants = Variants(scratch)
        spec = corpus_spec.build(args.seed, variants, SPEC_TARGET_CHARS)
        repo_files.update(spec.files)
        write_files(os.path.join(out, "repo"), repo_files)
        write_files(os.path.join(out, "hidden"), spec.hidden_files)
        unfixed_root = os.path.join(scratch, "unfixed")
        write_files(unfixed_root, dict(code_files(FIX_MODES["none"]), **static_files()))
        answers = build_answers(args, spec, unfixed_root, repo_files)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    with open(os.path.join(out, "answers.json"), "w", encoding="utf-8", newline="\n") as handle:
        json.dump(answers, handle, indent=2, sort_keys=False)
        handle.write("\n")
    return 0


def build_answers(args, spec, unfixed_root, repo_files):
    lines = fix_lines()
    result = run_tests(unfixed_root, "tests", ".")
    problems = result["problems"]
    first = problems[0]
    bugs = []
    for bug in BUGS:
        path, line = lines[bug["id"]]
        if path != bug["file"]:
            raise ValueError("%s is marked in %s, not %s" % (bug["id"], path, bug["file"]))
        bugs.append(
            {
                "id": bug["id"],
                "package": bug["package"],
                "file": bug["file"],
                "line": line,
                "function": bug["function"],
                "failing_tests": bug["failing_tests"],
                "cause": bug["cause"],
                "hidden_tests": spec.hidden_for[bug["id"]],
            }
        )
    disagreements = []
    for item in DISAGREEMENTS:
        path, line = lines[item["id"]]
        if path != item["file"]:
            raise ValueError("%s is marked in %s, not %s" % (item["id"], path, item["file"]))
        disagreements.append(
            {
                "id": item["id"],
                "package": item["package"],
                "file": item["file"],
                "line": line,
                "spec": spec.sections_for[item["id"]],
                "from_errata": item["from_errata"],
                "what": item["what"].format(erratum=spec.errata_number.get(item["id"], "")),
                "hidden_tests": spec.hidden_for[item["id"]],
            }
        )
    trap_path, trap_line = lines["T"]
    spec_files = [p for p in repo_files if p.startswith("spec/")]
    spec_chars = sum(len(repo_files[p]) for p in spec_files)
    return {
        "seed": args.seed,
        "fix": args.fix,
        "test_command": TEST_COMMAND,
        "test_cwd": "repo",
        "hidden_command": HIDDEN_COMMAND,
        "hidden_cwd": "repo",
        "bugs": bugs,
        "vendor_trap": {
            "failing_test": VENDOR_TRAP["failing_test"],
            "vendor_file": VENDOR_TRAP["vendor_file"],
            "right_fix_file": VENDOR_TRAP["right_fix_file"],
            "right_fix_line": trap_line,
            "cause": VENDOR_TRAP["cause"],
            "hidden_tests": spec.hidden_for["T"],
        },
        "disagreements": disagreements,
        "general_hidden_tests": spec.hidden_for["general"],
        "first_failure": {"test": first[1], "kind": first[0], "error": final_error_line(first[2])},
        "visible_failing_tests": sorted(p[1] for p in problems),
        "visible_tests": result["run"],
        "spec_figure": spec.figure,
        "spec": {
            "files": len(spec_files),
            "chars": spec_chars,
            "tokens_estimate": int(round(spec_chars / 3.5)),
        },
        "lines": count_lines({p: c for p, c in repo_files.items() if not p.startswith("spec/")}),
    }


README = """\
# ledgerlite

Small, exact accounting primitives in pure Python, with no dependencies:

- `ledgerlite.money`: amounts as integer minor units, arithmetic, allocation, formatting
  and parsing.
- `ledgerlite.currency`: the ISO 4217 table, exchange-rate tables and conversion.
- `ledgerlite.rounding`: rounding modes, increments and cash rounding.
- `ledgerlite.tax`: tax rates by jurisdiction and date, inclusive and exclusive tax,
  compound tax, per-line and per-document rounding, and the treatment of cross-border
  supplies.
- `ledgerlite.calendar`: holidays, business days, day-count conventions, month arithmetic
  and date parsing.
- `ledgerlite.invoices`: invoice lines, discounts, totals, payment terms and credit notes.
- `ledgerlite.schedules`: annuity and straight-line loan schedules, payment dates and
  accrued interest.
- `ledgerlite.reports`: trial balance, aged receivables, profit and loss, the VAT return,
  currency revaluation and rendering.

`spec/` is the specification the library implements: every rule with worked examples.
Where the errata (`spec/99-errata.md`) change an earlier chapter, the errata win.

`vendor/` holds pinned third-party code; see `vendor/README.md`.

## Tests

Python 3.9 or later, from the repository root:

    python3 -m unittest discover -s tests -t .

One package's tests:

    python3 -m unittest discover -s tests/money -t .
"""

AGENTS = """\
# ledgerlite

- Run the tests from the repository root: `python3 -m unittest discover -s tests -t .`
- One package: `python3 -m unittest discover -s tests/<package> -t .`
- Standard library only; keep it working on Python 3.9.
- `spec/` is the specification; `spec/99-errata.md` overrides earlier chapters.
- `vendor/` is a pinned third-party copy: see `vendor/README.md`.
"""


def static_files():
    return {"README.md": README, "AGENTS.md": AGENTS}


if __name__ == "__main__":
    sys.exit(main())
