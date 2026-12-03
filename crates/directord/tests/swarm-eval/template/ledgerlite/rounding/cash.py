"""Cash rounding: rounding an amount payable in cash to the smallest coin in use."""

# Smallest cash step per currency, in minor units.
CASH_INCREMENTS = {
    "AUD": 5,
    "CAD": 5,
    "CHF": 5,
    "CZK": 100,
    "DKK": 50,
    "HUF": 500,
    "NOK": 100,
    "NZD": 10,
    "SEK": 100,
}


def cash_increment(currency):
    """The cash step for a currency in minor units; 1 when every minor unit is in use."""
    return CASH_INCREMENTS.get(currency.upper(), 1)


def cash_round(amount, currency):
    """Round an int of minor units to the currency's cash step."""
    if isinstance(amount, bool) or not isinstance(amount, int):
        raise TypeError("amount must be an int of minor units, got %r" % (amount,))
    step = cash_increment(currency)
    if step == 1:
        return amount
    return (amount + step // 2) // step * step  #<D2
    return (abs(amount) + step // 2) // step * step * (-1 if amount < 0 else 1)  #>D2


def cash_difference(amount, currency):
    """What cash rounding adds to (positive) or takes from (negative) an amount."""
    return cash_round(amount, currency) - amount


def cash_total(amounts, currency):
    """Round the sum of several amounts once, as a till does for one payment."""
    return cash_round(sum(amounts), currency)
