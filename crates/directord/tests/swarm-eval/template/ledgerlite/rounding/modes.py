"""Rounding modes and helpers built on the decimal module."""

import decimal
from decimal import Decimal, InvalidOperation

HALF_UP = "half_up"
HALF_EVEN = "half_even"
HALF_DOWN = "half_down"
CEILING = "ceiling"
FLOOR = "floor"
TOWARD_ZERO = "toward_zero"
AWAY_FROM_ZERO = "away_from_zero"

_DECIMAL_MODES = {
    HALF_UP: decimal.ROUND_HALF_UP,
    HALF_EVEN: decimal.ROUND_HALF_EVEN,
    HALF_DOWN: decimal.ROUND_HALF_DOWN,
    CEILING: decimal.ROUND_CEILING,
    FLOOR: decimal.ROUND_DOWN,  #<B4
    FLOOR: decimal.ROUND_FLOOR,  #>B4
    TOWARD_ZERO: decimal.ROUND_DOWN,
    AWAY_FROM_ZERO: decimal.ROUND_UP,
}

MODES = tuple(_DECIMAL_MODES)

_ALIASES = {
    "bankers": HALF_EVEN,
    "banker": HALF_EVEN,
    "commercial": HALF_UP,
    "truncate": TOWARD_ZERO,
    "down": TOWARD_ZERO,
    "up": AWAY_FROM_ZERO,
    "ceil": CEILING,
}


class RoundingError(ValueError):
    """Raised for an unknown mode, a bad value or an unusable increment."""


def parse_mode(name):
    """Return the canonical name of a rounding mode, accepting common aliases."""
    key = str(name).strip().lower().replace("-", "_").replace(" ", "_")
    if key.startswith("round_"):
        key = key[len("round_"):]
    key = _ALIASES.get(key, key)
    if key not in _DECIMAL_MODES:
        raise RoundingError("unknown rounding mode: %r" % (name,))
    return key


def decimal_mode(name):
    """Return the decimal module's constant for a mode name."""
    return _DECIMAL_MODES[parse_mode(name)]


def as_decimal(value):
    """Convert an int, str, float or Decimal to a Decimal without binary noise."""
    if isinstance(value, Decimal):
        return value
    if isinstance(value, bool):
        raise TypeError("cannot use a boolean as a number")
    if isinstance(value, int):
        return Decimal(value)
    if isinstance(value, float):
        return Decimal(repr(value))
    if isinstance(value, str):
        try:
            return Decimal(value.strip().replace("_", ""))
        except InvalidOperation:
            raise RoundingError("not a number: %r" % (value,))
    raise TypeError("cannot use %s as a number" % type(value).__name__)


def quantum(places):
    """The Decimal step for a number of decimal places: 2 gives Decimal('0.01')."""
    return Decimal(1).scaleb(-places)


def round_decimal(value, places=2, mode=HALF_EVEN):
    """Round to a number of decimal places with the given mode."""
    return as_decimal(value).quantize(quantum(places), rounding=decimal_mode(mode))


def round_to_increment(value, increment, mode=HALF_UP):
    """Round to a multiple of increment, for example 0.05 or 0.25."""
    value = as_decimal(value)
    step = as_decimal(increment)
    if step <= 0:
        raise RoundingError("increment must be positive, got %s" % step)
    steps = (value / step).quantize(Decimal(1), rounding=decimal_mode(mode))
    return (steps * step).quantize(step)


def round_significant(value, digits, mode=HALF_EVEN):
    """Round to a number of significant digits.

    The step is fixed by the value's leading digit before rounding, so 9.996 to three
    digits gives 10.00.
    """
    if digits < 1:
        raise RoundingError("at least one significant digit is required")
    value = as_decimal(value)
    if value == 0:
        return Decimal(0)
    places = digits - value.adjusted() - 1
    return value.quantize(quantum(places), rounding=decimal_mode(mode))


def to_minor(value, exponent, mode=HALF_EVEN):
    """Round a major-unit amount to an int of minor units (exponent 2: cents)."""
    return int(round_decimal(value, exponent, mode).scaleb(exponent))


def from_minor(amount, exponent):
    """The major-unit Decimal for an int of minor units."""
    return Decimal(amount).scaleb(-exponent)


def round_minor(value, mode=HALF_UP):
    """Round a Decimal count of minor units to an int."""
    return int(as_decimal(value).quantize(Decimal(1), rounding=decimal_mode(mode)))
