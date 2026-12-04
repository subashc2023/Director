"""Amounts as banks and spreadsheets write them."""

import re
from decimal import Decimal

from ledgerlite.currency.table import exponent, is_known
from ledgerlite.money.core import Money

# style: (group separator, decimal point)
STYLES = {"en": (",", "."), "de": (".", ",")}

_DIGITS = re.compile(r"^\d+(\.\d+)?$")


class AmountError(ValueError):
    """Raised for text that is not an amount in the expected style."""


def parse_amount(text, currency, style="en"):
    """Money from '1,234.56' (en) or '1.234,56' (de); '-12.00' and '(12.00)' are negative."""
    if not is_known(currency):
        raise AmountError("unknown currency %r" % (currency,))
    group, point = STYLES[style]
    digits = text.strip()
    negative = False
    if digits.startswith("(") and digits.endswith(")"):
        negative, digits = True, digits[1:-1]
    elif digits.startswith("-"):
        negative, digits = True, digits[1:]
    digits = digits.replace(group, "")  #>I1
    digits = digits.replace(point, ".")
    if not _DIGITS.match(digits):
        raise AmountError("not an amount: %r" % (text,))
    places = exponent(currency)
    minor = Decimal(digits).scaleb(places)
    if minor != minor.to_integral_value():
        raise AmountError("%r has more decimals than %s has" % (text, currency))
    return Money(-int(minor) if negative else int(minor), currency)


#if minor
def wire(money):
    """An amount as the api takes it: whole minor units and the currency code."""
    return {"minor": money.amount, "currency": money.currency}
#else
def wire(money):
    """An amount as the api takes it: a number of major units."""
    return float(money.to_decimal())
#end
