"""Document numbers such as INV-2026-0042."""

import re

PREFIXES = {"invoice": "INV", "credit_note": "CN"}

_NUMBER = re.compile(r"^([A-Z]{2,5})-(\d{4})-(\d{3,})$")


class NumberError(ValueError):
    """Raised for a document number that does not follow the pattern."""


def format_number(prefix, year, sequence, width=4):
    if sequence < 1:
        raise NumberError("sequence numbers start at 1")
    return "%s-%04d-%0*d" % (prefix.upper(), year, width, sequence)


def parse_number(number):
    """(prefix, year, sequence) from a document number."""
    match = _NUMBER.match(number.strip().upper())
    if not match:
        raise NumberError("not a document number: %r" % (number,))
    return match.group(1), int(match.group(2)), int(match.group(3))


def next_number(existing, prefix, year, width=4):
    """The number after the highest one issued with this prefix in this year."""
    highest = 0
    for number in existing:
        try:
            found_prefix, found_year, sequence = parse_number(number)
        except NumberError:
            continue
        if found_prefix == prefix.upper() and found_year == year:
            highest = max(highest, sequence)
    return format_number(prefix, year, highest + 1, width)


def gaps(existing, prefix, year):
    """Sequence numbers missing between 1 and the highest issued, for an audit."""
    seen = set()
    for number in existing:
        found_prefix, found_year, sequence = parse_number(number)
        if found_prefix == prefix.upper() and found_year == year:
            seen.add(sequence)
    if not seen:
        return []
    return [n for n in range(1, max(seen) + 1) if n not in seen]
