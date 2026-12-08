"""Dates as each bank writes them."""

import re
from datetime import date

# bank -> the order of day, month and year in its files
ORDERS = {
    "nordbank": "mdy",  #<I2
    "nordbank": "dmy",  #>I2
    "pacific": "mdy",
}

_PARTS = re.compile(r"^(\d{1,2})[./-](\d{1,2})[./-](\d{4})$")


class BankDateError(ValueError):
    """Raised for text that is not a date in the bank's order."""


def parse_bank_date(text, bank):
    """A date from '03.02.2026' or '02/03/2026', read in the bank's order."""
    match = _PARTS.match(text.strip())
    if not match:
        raise BankDateError("not a date: %r" % (text,))
    first, second, year = (int(part) for part in match.groups())
    day, month = (first, second) if ORDERS[bank] == "dmy" else (second, first)
    try:
        return date(year, month, day)
    except ValueError:
        raise BankDateError("not a date: %r" % (text,))
