"""The late-fee examples of the handbook's page, with what the api says of their invoices."""

import re

from hidden import kit

# A fee's line, whatever words it starts with: how the line is worded is the client's to get
# right, and its own tests check that. Here it is read for its invoice, date, fee and days.
LINE = re.compile(r"^(?:.*\s)?(\S+) on (\d{4}-\d\d-\d\d): ([\d,]+\.\d\d) [A-Z]{3} \((\d+) days? overdue\)$")
PAGE = "late-fees.md"
_FOUND = []


def examples():
    """One dict per late-fee example of the page that prints what the page shows:
    days, fee, gross and open (in cents) and year (the invoice's year of issue)."""
    if not _FOUND:
        found = []
        for words, lines in kit.true_examples(PAGE, "late-fee"):
            match = LINE.match(lines[0]) if len(lines) == 1 else None
            data = kit.option(words, "--data")
            if not match or not data:
                continue
            number, on, fee, days = match.groups()
            invoice = kit.ask(data, {"op": "invoice.get", "number": number})["invoice"]
            balance = kit.ask(data, {"op": "invoice.balance", "number": number, "on": on})["balance"]
            found.append(
                {
                    "number": number,
                    "days": int(days),
                    "fee": int(re.sub(r"\D", "", fee)),
                    "gross": kit.minor(invoice["gross"]),
                    "open": kit.minor(balance["due"]),
                    "year": int(invoice["issue_date"][:4]),
                }
            )
        _FOUND.append(found)
    return _FOUND[0]
