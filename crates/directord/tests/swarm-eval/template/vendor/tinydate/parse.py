"""Strict parsing of dates against a format string.

Supported directives:

    %Y  four-digit year            %y  two-digit year (69-99 -> 19xx, 00-68 -> 20xx)
    %m  two-digit month (01-12)    %d  two-digit day of the month (01-31)
    %j  three-digit day of year    %b  month abbreviation (Jan)
    %B  full month name (January)  %%  a literal percent sign

Numeric directives take exactly their width in digits: "%m" accepts "03" but not "3".
Everything else in the format must match the text exactly.
"""

import datetime

from .errors import ParseError
from .names import MONTH_ABBREVIATIONS, MONTH_NAMES

_WIDTHS = {"Y": 4, "y": 2, "m": 2, "d": 2, "j": 3}
_NAMED = {"b": MONTH_ABBREVIATIONS, "B": MONTH_NAMES}


def tokenize(fmt):
    """Split a format into ('literal', char) and ('directive', letter) tokens."""
    tokens = []
    i = 0
    while i < len(fmt):
        char = fmt[i]
        if char == "%":
            if i + 1 >= len(fmt):
                raise ValueError("format ends with a lone '%%': %r" % (fmt,))
            letter = fmt[i + 1]
            if letter == "%":
                tokens.append(("literal", "%"))
            else:
                tokens.append(("directive", letter))
            i += 2
        else:
            tokens.append(("literal", char))
            i += 1
    return tokens


def _read_number(text, pos, letter, fmt):
    width = _WIDTHS[letter]
    chunk = text[pos:pos + width]
    if len(chunk) != width or not chunk.isdigit():
        raise ParseError(text, fmt, "expected %d digits for %%%s at position %d" % (width, letter, pos))
    return int(chunk), pos + width


def _read_name(text, pos, letter, fmt):
    rest = text[pos:].lower()
    best = None
    for number, name in enumerate(_NAMED[letter], 1):
        if rest.startswith(name.lower()) and (best is None or len(name) > len(best[1])):
            best = (number, name)
    if best is None:
        raise ParseError(text, fmt, "expected a month name for %%%s at position %d" % (letter, pos))
    return best[0], pos + len(best[1])


def _fields(text, fmt):
    fields = {}
    pos = 0
    for kind, value in tokenize(fmt):
        if kind == "literal":
            if text[pos:pos + 1] != value:
                raise ParseError(text, fmt, "expected %r at position %d" % (value, pos))
            pos += 1
        elif value in _WIDTHS:
            fields[value], pos = _read_number(text, pos, value, fmt)
        elif value in _NAMED:
            fields["m"], pos = _read_name(text, pos, value, fmt)
        else:
            raise ParseError(text, fmt, "unsupported directive %%%s" % value)
    if pos != len(text):
        raise ParseError(text, fmt, "unexpected text %r at position %d" % (text[pos:], pos))
    return fields


def _year(fields):
    if "Y" in fields:
        return fields["Y"]
    if "y" in fields:
        short = fields["y"]
        return 1900 + short if short >= 69 else 2000 + short
    return None


def parse(text, fmt):
    """Parse text with fmt and return a datetime.date. Raises ParseError."""
    if not isinstance(text, str):
        raise TypeError("text must be a str, not %s" % type(text).__name__)
    fields = _fields(text, fmt)
    year = _year(fields)
    if year is None:
        raise ParseError(text, fmt, "no year in format")
    try:
        if "j" in fields:
            if "m" in fields or "d" in fields:
                raise ParseError(text, fmt, "%j cannot be combined with a month or day")
            day_one = datetime.date(year, 1, 1)
            value = day_one + datetime.timedelta(days=fields["j"] - 1)
            if fields["j"] < 1 or value.year != year:
                raise ParseError(text, fmt, "day of year %d out of range" % fields["j"])
            return value
        if "m" not in fields or "d" not in fields:
            raise ParseError(text, fmt, "format needs a month and a day")
        return datetime.date(year, fields["m"], fields["d"])
    except ValueError as exc:
        if isinstance(exc, ParseError):
            raise
        raise ParseError(text, fmt, str(exc))


def parse_iso(text):
    """Parse YYYY-MM-DD."""
    return parse(text, "%Y-%m-%d")


def try_parse(text, fmt, default=None):
    """Like parse, but return default instead of raising."""
    try:
        return parse(text, fmt)
    except ParseError:
        return default
