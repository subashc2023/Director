"""Rounding policies: a mode and a number of places, applied per line or per document."""

from ledgerlite.rounding.modes import HALF_EVEN, as_decimal, parse_mode, round_decimal

PER_LINE = "line"
PER_DOCUMENT = "document"


class RoundingPolicy:
    """A rounding mode and a number of decimal places, applied together."""

    __slots__ = ("mode", "places", "scope")

    def __init__(self, mode=HALF_EVEN, places=2, scope=PER_LINE):
        if scope not in (PER_LINE, PER_DOCUMENT):
            raise ValueError("scope must be %r or %r, got %r" % (PER_LINE, PER_DOCUMENT, scope))
        if places < 0:
            raise ValueError("places must not be negative")
        self.mode = parse_mode(mode)
        self.places = places
        self.scope = scope

    def round(self, value):
        return round_decimal(value, self.places, self.mode)

    def total(self, values):
        """Total a list of unrounded values under this policy's scope."""
        values = [as_decimal(v) for v in values]
        if self.scope == PER_LINE:
            return sum((self.round(v) for v in values), as_decimal(0))
        return self.round(sum(values, as_decimal(0)))

    def __eq__(self, other):
        if not isinstance(other, RoundingPolicy):
            return NotImplemented
        return (self.mode, self.places, self.scope) == (other.mode, other.places, other.scope)

    def __hash__(self):
        return hash((self.mode, self.places, self.scope))

    def __repr__(self):
        return "RoundingPolicy(%r, %d, %r)" % (self.mode, self.places, self.scope)


def line_versus_document(values, places=2, mode=HALF_EVEN):
    """Return (sum of rounded values, rounded sum, difference) for a list of values."""
    per_line = RoundingPolicy(mode, places, PER_LINE).total(values)
    per_document = RoundingPolicy(mode, places, PER_DOCUMENT).total(values)
    return per_line, per_document, per_line - per_document
