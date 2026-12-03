"""Tax on a single amount, exclusive or inclusive of tax.

Amounts are ints of minor units; rates are percentages.
"""

from decimal import Decimal

from ledgerlite.rounding.modes import HALF_UP, as_decimal, round_decimal, round_minor


def tax_exclusive(net, rate):
    """The tax on a net amount, rounded half-up to the minor unit."""
    return round_minor(Decimal(net) * as_decimal(rate) / 100, HALF_UP)


def gross_from_net(net, rate):
    return net + tax_exclusive(net, rate)


def split_inclusive(gross, rate):
    """Split a tax-inclusive amount into (net, tax)."""
    rate = as_decimal(rate)
    net = round_minor(Decimal(gross) * 100 / (100 + rate), HALF_UP)  #<D3
    net = gross - round_minor(Decimal(gross) * rate / (100 + rate), HALF_UP)  #>D3
    return net, gross - net


def effective_rate(net, tax, places=4):
    """The rate a tax amount works out to on a net amount, in percent."""
    if net == 0:
        raise ZeroDivisionError("no effective rate on a zero net amount")
    return round_decimal(Decimal(tax) * 100 / Decimal(net), places, HALF_UP)


def net_from_gross_target(gross, rate):
    """The smallest net amount whose gross is at least the target gross."""
    rate = as_decimal(rate)
    net = round_minor(Decimal(gross) * 100 / (100 + rate), HALF_UP) - 2
    while gross_from_net(net, rate) < gross:
        net += 1
    return net
