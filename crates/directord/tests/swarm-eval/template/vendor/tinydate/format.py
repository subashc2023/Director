"""Formatting dates with a format string.

Supported directives: %Y %y %m %d %j %b %B %a %A %%. Numbers are zero-padded to their
width.
"""

import datetime

from .errors import FormatError
from .names import DAY_ABBREVIATIONS, DAY_NAMES, MONTH_ABBREVIATIONS, MONTH_NAMES
from .parse import tokenize


def _directive(value, letter):
    if letter == "Y":
        return "%04d" % value.year
    if letter == "y":
        return "%02d" % (value.year % 100)
    if letter == "m":
        return "%02d" % value.month
    if letter == "d":
        return "%02d" % value.day
    if letter == "j":
        return "%03d" % value.timetuple().tm_yday
    if letter == "b":
        return MONTH_ABBREVIATIONS[value.month - 1]
    if letter == "B":
        return MONTH_NAMES[value.month - 1]
    if letter == "a":
        return DAY_ABBREVIATIONS[value.weekday()]
    if letter == "A":
        return DAY_NAMES[value.weekday()]
    raise FormatError("unsupported directive %%%s" % letter)


def format_date(value, fmt):
    """Format a datetime.date (or datetime) with fmt."""
    if not isinstance(value, datetime.date):
        raise TypeError("value must be a date, not %s" % type(value).__name__)
    out = []
    for kind, token in tokenize(fmt):
        out.append(token if kind == "literal" else _directive(value, token))
    return "".join(out)


def isoformat(value):
    return format_date(value, "%Y-%m-%d")
