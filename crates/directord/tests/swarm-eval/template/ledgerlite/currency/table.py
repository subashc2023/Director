"""The ISO 4217 currency table: codes, numbers and minor-unit exponents."""

import csv
import os
from collections import namedtuple

_DATA_FILE = os.path.join(os.path.dirname(__file__), "data", "currencies.csv")

Currency = namedtuple("Currency", "code number exponent name")


class UnknownCurrency(KeyError):
    """Raised for a code that is not in the table."""

    def __str__(self):
        return "unknown currency: %r" % (self.args[0],)


_table = None
_by_number = None


def _load():
    global _table, _by_number
    if _table is None:
        table = {}
        with open(_DATA_FILE, newline="", encoding="utf-8") as handle:
            for row in csv.DictReader(handle):
                code = row["code"].strip()
                table[code] = Currency(code, int(row["number"]), int(row["exponent"]), row["name"].strip())
        _by_number = {currency.number: currency for currency in table.values()}
        _table = table
    return _table


def get(code):
    """The Currency for a three-letter code, in any case."""
    try:
        return _load()[code.strip().upper()]
    except (KeyError, AttributeError):
        raise UnknownCurrency(code)


def by_number(number):
    """The Currency for an ISO numeric code, given as an int or a string such as '036'."""
    _load()
    try:
        return _by_number[int(number)]
    except (KeyError, ValueError):
        raise UnknownCurrency(number)


def exponent(code):
    """The number of decimal places of a currency's minor unit: 2 for EUR, 0 for JPY."""
    return get(code).exponent


def is_known(code):
    try:
        get(code)
    except UnknownCurrency:
        return False
    return True


def codes():
    """Every code in the table, sorted."""
    return sorted(_load())


def with_exponent(places):
    """The codes whose minor unit has the given number of places, sorted."""
    return sorted(c.code for c in _load().values() if c.exponent == places)
