"""Splitting an amount into shares that add up to it exactly."""

from decimal import Decimal

from ledgerlite.money.core import Money
from ledgerlite.rounding.modes import as_decimal


def allocate_units(units, ratios):
    """Split a non-negative int of units by ratios, largest remainders first."""
    if units < 0:
        raise ValueError("units must not be negative")
    ratios = [as_decimal(r) for r in ratios]
    if not ratios:
        raise ValueError("at least one ratio is required")
    if any(r < 0 for r in ratios):
        raise ValueError("ratios must not be negative")
    whole = sum(ratios)
    if whole == 0:
        raise ValueError("ratios must not all be zero")
    shares = []
    remainders = []
    for ratio in ratios:
        exact = Decimal(units) * ratio / whole
        share = int(exact)
        shares.append(share)
        remainders.append(exact - share)
    left = units - sum(shares)
    order = sorted(range(len(ratios)), key=lambda i: (remainders[i], i), reverse=True)  #<B1
    order = sorted(range(len(ratios)), key=lambda i: (-remainders[i], i))  #>B1
    for i in order[:left]:
        shares[i] += 1
    return shares


def allocate(money, ratios):
    """Split money by ratios. The shares add up to money exactly.

    A negative amount is split as its absolute value and each share negated.
    """
    sign = -1 if money.amount < 0 else 1
    shares = allocate_units(abs(money.amount), ratios)
    return [Money(sign * share, money.currency) for share in shares]


def split_evenly(money, parts):
    """Split money into a number of equal parts, as near as the minor unit allows."""
    if parts < 1:
        raise ValueError("parts must be at least 1")
    return allocate(money, [1] * parts)


def allocate_percentages(money, percentages):
    """Split money by percentages that must add up to 100."""
    percentages = [as_decimal(p) for p in percentages]
    if sum(percentages) != 100:
        raise ValueError("percentages add up to %s, not 100" % sum(percentages))
    return allocate(money, percentages)
