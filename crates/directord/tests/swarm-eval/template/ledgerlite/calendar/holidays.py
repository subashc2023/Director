"""Public holidays by region, read from data/holidays.csv."""

import csv
import os
from datetime import date

_DATA_FILE = os.path.join(os.path.dirname(__file__), "data", "holidays.csv")

_holidays = None


class UnknownRegion(KeyError):
    def __str__(self):
        return "no holidays known for region %r" % (self.args[0],)


def _load():
    global _holidays
    if _holidays is None:
        found = {}
        with open(_DATA_FILE, newline="", encoding="utf-8") as handle:
            for row in csv.DictReader(handle):
                found.setdefault(row["region"], {})[date.fromisoformat(row["date"])] = row["name"]
        _holidays = found
    return _holidays


def regions():
    return sorted(_load())


def _region(region):
    try:
        return _load()[region.upper()]
    except KeyError:
        raise UnknownRegion(region)


def holidays(region, year=None):
    """(date, name) pairs for a region, in date order, optionally for one year."""
    days = _region(region)
    return [(d, days[d]) for d in sorted(days) if year is None or d.year == year]


def is_holiday(d, region):
    return d in _region(region)


def holiday_name(d, region):
    return _region(region).get(d)


def years(region):
    """The years the data covers for a region."""
    return sorted({d.year for d in _region(region)})
