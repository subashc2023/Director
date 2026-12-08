"""Running the exporter for its hidden tests."""

import re

from hidden import kit

INVOICES = ["number", "customer", "issue_date", "due_date", "net", "tax", "gross", "currency"]
REMINDERS = ["invoice", "customer", "level", "days_overdue", "open", "late_fee", "currency"]


def export(*words):
    """(exit status, stdout, stderr) of python3 -m exporter WORDS."""
    return kit.run("-m", "exporter", *words)


def rows(text, columns):
    """A file's rows as lists of fields, whatever separates its columns."""
    lines = text.split("\n")
    assert lines[-1] == "", "the file does not end with a newline"
    found = []
    for line in lines[:-1]:
        for separator in (";", ",", "\t", "|"):
            if len(line.split(separator)) == columns:
                found.append(line.split(separator))
                break
        else:
            # A decimal comma in a file of commas: put the amounts back together.
            found.append(re.split(r"[;\t|]|,(?!\d\d(?:,|$))", line))
    return found


def digits(field):
    """An amount's digits, however it is written: 5950,00 and 5,950.00 are both 595000."""
    return re.sub(r"\D", "", field)
