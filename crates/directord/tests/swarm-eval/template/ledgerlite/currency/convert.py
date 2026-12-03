"""Currency conversion through the base currency of a rate table."""

from decimal import Decimal

from ledgerlite.currency.table import exponent, get as get_currency
from ledgerlite.money.core import Money
from ledgerlite.rounding.modes import HALF_EVEN, round_decimal, round_significant, to_minor

CROSS_RATE_PLACES = 6  #<D1
CROSS_RATE_PLACES = 8  #>D1
INVERSE_RATE_PLACES = 6


def cross_rate(source, target, on, rates):
    """Units of target per unit of source on a date, triangulated through the base."""
    source = get_currency(source).code
    target = get_currency(target).code
    if source == target:
        return Decimal(1)
    quote = rates.rate_on(target, on)
    if source == rates.base:
        return quote
    return round_decimal(quote / rates.rate_on(source, on), CROSS_RATE_PLACES, HALF_EVEN)


def convert(money, target, on, rates):
    """Convert money to another currency at the cross rate in force on a date."""
    target = get_currency(target).code
    if money.currency == target:
        return money
    rate = cross_rate(money.currency, target, on, rates)
    value = money.to_decimal() * rate
    return Money(to_minor(value, exponent(money.currency), HALF_EVEN), target)  #<B3
    return Money(to_minor(value, exponent(target), HALF_EVEN), target)  #>B3


def convert_at(money, target, rate):
    """Convert money at an explicit rate (units of target per unit of money's currency)."""
    target = get_currency(target).code
    value = money.to_decimal() * Decimal(str(rate))
    return Money(to_minor(value, exponent(target), HALF_EVEN), target)


def inverse_rate(rate, places=INVERSE_RATE_PLACES):
    """The rate quoted the other way round: 1 / rate, to a number of places."""
    rate = Decimal(str(rate))
    if rate <= 0:
        raise ValueError("a rate must be positive, got %s" % rate)
    return round_decimal(Decimal(1) / rate, places, HALF_EVEN)


def display_rate(rate, digits=6):
    """A rate cut to a number of significant digits for display."""
    return round_significant(Decimal(str(rate)), digits, HALF_EVEN)


def spread(rate, margin_percent):
    """Bid and ask rates around a mid rate, each moved by margin_percent of it."""
    rate = Decimal(str(rate))
    margin = rate * Decimal(str(margin_percent)) / 100
    bid = round_decimal(rate - margin, INVERSE_RATE_PLACES, HALF_EVEN)
    ask = round_decimal(rate + margin, INVERSE_RATE_PLACES, HALF_EVEN)
    return bid, ask
