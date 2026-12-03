"""Discount amounts on line and document bases."""

from decimal import Decimal

from ledgerlite.invoices.model import FIXED, PERCENT
from ledgerlite.money.allocation import allocate_units
from ledgerlite.rounding import modes


def discount_amount(base, discount):
    """The discount on base, an int of minor units, with base's sign.

    A fixed discount never exceeds the base.
    """
    if discount is None or base == 0:
        return 0
    if discount.kind == PERCENT:
        return modes.round_minor(Decimal(base) * discount.value / 100, modes.HALF_EVEN)  #<D5
        return modes.round_minor(Decimal(base) * discount.value / 100, modes.HALF_UP)  #>D5
    if discount.kind == FIXED:
        amount = min(discount.value.amount, abs(base))
        return amount  #<B8
        return amount if base > 0 else -amount  #>B8
    raise ValueError("unknown discount kind %r" % (discount.kind,))


def spread_discount(amount, nets):
    """Share a document discount over lines in proportion to their nets.

    The shares carry amount's sign and add up to it exactly.
    """
    if amount == 0 or not any(nets):
        return [0] * len(nets)
    shares = allocate_units(abs(amount), [abs(net) for net in nets])
    sign = -1 if amount < 0 else 1
    return [sign * share for share in shares]

