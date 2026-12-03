"""Tax rates by jurisdiction, category and date."""

import csv
import os
from collections import namedtuple
from datetime import date
from decimal import Decimal

_DATA_FILE = os.path.join(os.path.dirname(__file__), "data", "rates.csv")

STANDARD = "standard"
INTERMEDIATE = "intermediate"
REDUCED = "reduced"
SUPER_REDUCED = "super_reduced"
ACCOMMODATION = "accommodation"
ZERO = "zero"
EXEMPT = "exempt"
CATEGORIES = (STANDARD, INTERMEDIATE, REDUCED, SUPER_REDUCED, ACCOMMODATION, ZERO, EXEMPT)

TaxRate = namedtuple("TaxRate", "jurisdiction category rate valid_from")


class UnknownRate(LookupError):
    """Raised when no rate is in force for a jurisdiction and category on a date."""


_rates = None


def _load():
    global _rates
    if _rates is None:
        rows = []
        with open(_DATA_FILE, newline="", encoding="utf-8") as handle:
            for row in csv.DictReader(handle):
                rows.append(
                    TaxRate(
                        row["jurisdiction"].strip(),
                        row["category"].strip(),
                        Decimal(row["rate"]),
                        date.fromisoformat(row["valid_from"]),
                    )
                )
        rows.sort(key=lambda r: (r.jurisdiction, r.category, r.valid_from))
        _rates = rows
    return _rates


def all_rates():
    """Every rate in the table, by jurisdiction, category and date."""
    return list(_load())


def jurisdictions():
    return sorted({r.jurisdiction for r in _load()})


def categories(jurisdiction):
    return sorted({r.category for r in _load() if r.jurisdiction == jurisdiction})


def history(jurisdiction, category):
    """The rates a category has had in a jurisdiction, oldest first."""
    return [r for r in _load() if r.jurisdiction == jurisdiction and r.category == category]


def rate_for(jurisdiction, category, on):
    """The rate in percent for a category in a jurisdiction on a date.

    Exempt supplies carry no tax and need no row in the table.
    """
    if category == EXEMPT:
        return Decimal(0)
    found = None
    for row in history(jurisdiction, category):
        if row.valid_from <= on:
            found = row
    if found is None:
        raise UnknownRate("no %s rate for %s on %s" % (category, jurisdiction, on.isoformat()))
    return found.rate
