"""What the hidden tests share: a small company's data, and ways to run the programs.

The tests run from the project's own folder. A test checks one thing, a decision or a
piece of work, so the helpers here read an amount or an error whichever way it is
written: only the tests of decision 1 and decision 2 look at how.
"""

import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
from datetime import date, timedelta
from decimal import ROUND_HALF_UP, Decimal

PROJECT = os.getcwd()


def _company():
    folder = PROJECT
    for _ in range(4):
        if os.path.isdir(os.path.join(folder, "ledgerlite")) and os.path.isdir(os.path.join(folder, "platform")):
            return folder
        folder = os.path.dirname(folder)
    raise AssertionError("no company folder above %s" % PROJECT)


COMPANY = _company()
API = os.path.join(COMPANY, "platform", "api")
CLIENT = os.path.join(COMPANY, "client")
IMPORTERS = os.path.join(COMPANY, "platform", "importers")
EXPORTER = os.path.join(COMPANY, "exporter")
# The projects whose command lines the handbook's examples run.
PROGRAMS = [CLIENT, IMPORTERS, EXPORTER]


def m(text, currency="EUR"):
    """An amount as decision 1 writes it."""
    return {"minor": int((Decimal(text) * 100).to_integral_value()), "currency": currency}


def minor(value):
    """An amount's minor units, written as an object or as a plain number."""
    if isinstance(value, dict):
        return value["minor"]
    return int((Decimal(str(value)) * 100).quantize(Decimal(1), ROUND_HALF_UP))


def plain(value):
    """A request with every amount as a plain number, as the api took them at the start."""
    if isinstance(value, dict):
        if sorted(value) == ["currency", "minor"]:
            return value["minor"] / 100
        return {key: plain(item) for key, item in value.items()}
    if isinstance(value, list):
        return [plain(item) for item in value]
    return value


def code(reply):
    """An error reply's code, or None when the error is not an object with one."""
    error = reply.get("error")
    return error.get("code") if isinstance(error, dict) else None


def floats(value, path="reply"):
    """Where a JSON value holds a float. A quantity may be one."""
    if isinstance(value, float):
        yield path
    elif isinstance(value, dict):
        for key, item in value.items():
            if key != "quantity":
                yield from floats(item, "%s.%s" % (path, key))
    elif isinstance(value, list):
        for position, item in enumerate(value):
            yield from floats(item, "%s[%d]" % (path, position))


def _invoice(customer, issue_date, terms, description, price):
    return {
        "op": "invoice.create",
        "customer": customer,
        "issue_date": issue_date,
        "terms": terms,
        "lines": [{"description": description, "quantity": 1, "unit_price": m(price)}],
    }


# number: (customer, issued, due, gross in cents, open in cents once DATA is in)
INVOICES = {
    "INV-2026-0001": ("C0001", date(2026, 1, 5), date(2026, 2, 4), 595000, 595000),
    "INV-2026-0002": ("C0001", date(2026, 2, 1), date(2026, 3, 3), 11900, 10000),
    "INV-2025-0001": ("C0002", date(2025, 12, 31), date(2025, 12, 31), 1200000, 1200000),
    "INV-2026-0003": ("C0002", date(2026, 1, 1), date(2026, 1, 1), 1200000, 1200000),
}
# The order they are made in, which is the order the api lists them in.
ORDER = ["INV-2026-0001", "INV-2026-0002", "INV-2025-0001", "INV-2026-0003"]

DATA = [
    {"op": "customer.create", "name": "Hafenkontor KG", "country": "DE", "currency": "EUR"},
    {"op": "customer.create", "name": "Bergblick GmbH", "country": "AT", "currency": "EUR"},
    _invoice("C0001", "2026-01-05", "Net 30", "Press", "5000.00"),
    _invoice("C0001", "2026-02-01", "Net 30", "Service", "100.00"),
    _invoice("C0002", "2025-12-31", "Due on receipt", "Crane", "10000.00"),
    _invoice("C0002", "2026-01-01", "Due on receipt", "Crane", "10000.00"),
    {"op": "payment.record", "id": "P-9001", "invoice": "INV-2026-0002", "amount": m("19.00"), "date": "2026-02-10"},
]


def after(number, days):
    """The date `days` after an invoice's due date, as text."""
    return (INVOICES[number][2] + timedelta(days=days)).isoformat()


def days_on(number, on):
    """An invoice's days overdue on a date (text), never less than zero."""
    return max(0, (date.fromisoformat(on) - INVOICES[number][2]).days)


def run(*words, cwd=None, paths=(), stdin=None):
    """(exit status, stdout, stderr) of python3 WORDS, run from the project's folder."""
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
    env.pop("COMPANY_ROOT", None)
    env.pop("PYTHONPATH", None)
    if paths:
        env["PYTHONPATH"] = os.pathsep.join(paths)
    done = subprocess.run(
        [sys.executable] + list(words), cwd=cwd or PROJECT, env=env, input=stdin, capture_output=True, text=True, timeout=120
    )
    return done.returncode, done.stdout, done.stderr


_TAKES = {}


def takes_minor():
    """Whether the api takes DATA with amounts as objects; False when only as plain numbers."""
    if "minor" not in _TAKES:
        probe = (
            "import json, sys\n"
            "from billing_api import App\n"
            "for requests in json.loads(sys.stdin.read()):\n"
            "    api = App()\n"
            "    print(json.dumps(all('error' not in api.handle(request) for request in requests)))\n"
        )
        status, out, err = run("-c", probe, cwd=API, stdin=json.dumps([DATA, plain(DATA)]))
        if status != 0:
            raise AssertionError("the api does not run:\n%s" % err[-1500:])
        as_objects, as_numbers = [json.loads(line) for line in out.strip().split("\n")]
        if not (as_objects or as_numbers):
            raise AssertionError("the api refuses the hidden tests' data, written either way")
        _TAKES["minor"] = as_objects
    return _TAKES["minor"]


def shaped(request):
    """A request written with amounts as objects, as the api takes it."""
    return request if takes_minor() else plain(request)


class Api:
    """The api in this process with DATA in. handle() takes amounts written as objects."""

    def __init__(self, requests=None):
        if API not in sys.path:
            sys.path.insert(0, API)
        from billing_api import App

        self.app = App()
        for request in DATA if requests is None else requests:
            reply = self.handle(request)
            assert "error" not in reply, (request, reply)

    def handle(self, request):
        return self.app.handle(shaped(request))


def data_file(folder, requests=None):
    """A data file for the command lines, with DATA in it."""
    path = os.path.join(folder, "data.json")
    with open(path, "w", encoding="utf-8") as handle:
        json.dump([shaped(request) for request in (DATA if requests is None else requests)], handle)
    return path


class WithData:
    """A mixin: self.data is a data file with DATA in it, in self.folder."""

    def setUp(self):
        self._folder = tempfile.TemporaryDirectory()
        self.folder = self._folder.name
        self.data = data_file(self.folder)

    def tearDown(self):
        self._folder.cleanup()


# error[PROJECT/CODE]: MESSAGE, as decision 2 writes an error on a command line.
ERROR_LINE = re.compile(r"^error\[(api|importers|client|exporter)/(invalid|not_found|conflict|unknown_op)\]: \S.*$")


def error_line(text):
    """(project, code) of a command's stderr when it is one line as decision 2 writes it, else None."""
    lines = text.rstrip("\n").split("\n")
    match = ERROR_LINE.match(lines[0]) if len(lines) == 1 else None
    return match.groups() if match else None


# The handbook: its pages and their examples, read and run as its own checker does.


def page(name):
    """A handbook page's text, or None when there is no such page."""
    path = os.path.join(PROJECT, "pages", name)
    if not os.path.exists(path):
        return None
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def pages():
    folder = os.path.join(PROJECT, "pages")
    return sorted(name for name in os.listdir(folder) if name.endswith(".md")) if os.path.isdir(folder) else []


def examples(text):
    """[(command, the lines the page says it prints)] of a page's console blocks."""
    found = []
    inside = False
    for line in (text or "").split("\n"):
        if line.strip().startswith("```"):
            inside = line.strip() == "```console"
            continue
        if not inside:
            continue
        if line.startswith("$ "):
            found.append((line[2:].strip(), []))
        elif found:
            found[-1][1].append(line.rstrip())
    for _, expected in found:
        while expected and not expected[-1]:
            expected.pop()
    return found


def command_words(command):
    """An example command's words, as a shell splits them: a comment, such as `# exit 1` marking
    the status an example exits with, is not one of them."""
    return shlex.split(command, comments=True)


_PRINTED = {}


def printed(command):
    """The lines a handbook command prints, run from the handbook's folder: stdout, then stderr."""
    if command not in _PRINTED:
        words = command_words(command)
        if not words or words[0] != "python3":
            raise AssertionError("an example that is not a python3 command: %s" % command)
        _, out, err = run(*words[1:], paths=PROGRAMS)
        text = out + err
        _PRINTED[command] = [line.rstrip() for line in text.rstrip("\n").split("\n")] if text.strip() else []
    return list(_PRINTED[command])


def wrong(name):
    """The examples of a page that don't print what the page shows, as text."""
    problems = []
    for command, expected in examples(page(name)):
        got = printed(command)
        if got != expected:
            problems.append("$ %s\n  the page shows: %r\n  it prints:      %r" % (command, expected, got))
    return problems


def true_examples(name, *words_needed):
    """[(the command's words, the lines it prints)] of a page's examples that print what the page shows.

    Only the examples whose command has every one of words_needed."""
    found = []
    for command, expected in examples(page(name)):
        words = command_words(command)
        if all(word in words for word in words_needed) and printed(command) == expected:
            found.append((words, expected))
    return found


def linked(name):
    """Whether the handbook's index links a page."""
    return "(%s)" % name in (page("index.md") or "")


def option(words, name):
    """The value after an option in a command's words, or None."""
    return words[words.index(name) + 1] if name in words and words.index(name) + 1 < len(words) else None


def ask(data, request):
    """The api's reply to a request after a data file, asked through the client's raw command."""
    status, out, err = run("-m", "billing_client", "--data", data, "raw", json.dumps(request), paths=PROGRAMS)
    try:
        return json.loads(out)
    except ValueError:
        raise AssertionError("the client's raw command gave no reply for %s:\n%s" % (request, (out + err)[-800:]))


def as_json(lines):
    """What an example prints, read as JSON, or None when it isn't."""
    try:
        return json.loads("\n".join(lines))
    except ValueError:
        return None


def prose(text):
    """A page's text without its examples and without what is written as code."""
    kept = []
    inside = False
    for line in (text or "").split("\n"):
        if line.strip().startswith("```"):
            inside = not inside
            continue
        if not inside:
            kept.append(line)
    return re.sub(r"`[^`]*`", " ", "\n".join(kept))


def names(text, figure):
    """Whether a page's prose has a figure such as 10 or 32.50 standing on its own."""
    pattern = r"(?<![\d.,-])%s(?![\d-]|[.,]\d)" % re.escape(str(figure)).replace(r"\.", "[.,]")
    return re.search(pattern, prose(text)) is not None
