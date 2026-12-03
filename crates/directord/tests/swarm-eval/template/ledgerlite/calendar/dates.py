"""Parsing and formatting dates, on top of the vendored tinydate library."""

from datetime import date, datetime

from vendor.tinydate import ParseError, format_date, parse

ISO = "%Y-%m-%d"
FORMATS = (ISO, "%d.%m.%Y", "%d/%m/%Y", "%Y%m%d", "%d %b %Y", "%d %B %Y")


class DateError(ValueError):
    """Raised for text that is not a date in any accepted format."""


def _pad_fields(text):  #>T
    for separator in "-./":  #>T
        parts = text.split(separator)  #>T
        if len(parts) == 3 and all(part.isdigit() for part in parts):  #>T
            if len(parts[0]) == 4:  #>T
                return separator.join([parts[0], parts[1].zfill(2), parts[2].zfill(2)])  #>T
            return separator.join([parts[0].zfill(2), parts[1].zfill(2), parts[2]])  #>T
    day, _, rest = text.partition(" ")  #>T
    if day.isdigit() and rest:  #>T
        return day.zfill(2) + " " + rest  #>T
    return text  #>T
  #>T
  #>T
def parse_date(text, formats=FORMATS):
    """A date from text in any of the accepted formats, tried in order."""
    if isinstance(text, datetime):
        return text.date()
    if isinstance(text, date):
        return text
    text = " ".join(str(text).split())  #<T
    text = _pad_fields(" ".join(str(text).split()))  #>T
    for fmt in formats:
        try:
            return parse(text, fmt)
        except ParseError:
            continue
    raise DateError("unrecognised date: %r" % (text,))


def parse_dates(texts):
    return [parse_date(text) for text in texts]


def format_iso(d):
    return format_date(d, ISO)


def format_long(d):
    """'7 March 2026'."""
    return format_date(d, "%d %B %Y").lstrip("0")


def to_date(value):
    """A date from a date, a datetime or text; None stays None."""
    if value is None:
        return None
    return parse_date(value)
