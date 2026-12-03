"""Tax on a whole document: rounded per line or once per rate."""

from collections import namedtuple

from ledgerlite.tax.calc import tax_exclusive

PER_LINE = "line"
PER_DOCUMENT = "document"

RateTotal = namedtuple("RateTotal", "rate base tax")


def document_tax(lines, method=PER_LINE):
    """Group (net, rate) pairs by rate and return a RateTotal per rate, lowest rate first.

    PER_LINE rounds the tax of every line and adds the results; PER_DOCUMENT adds the
    nets of each rate and rounds the tax of that sum once.
    """
    if method not in (PER_LINE, PER_DOCUMENT):
        raise ValueError("unknown rounding method %r" % (method,))
    groups = {}
    for net, rate in lines:
        groups.setdefault(rate, []).append(net)
    totals = []
    for rate in sorted(groups):
        nets = groups[rate]
        if method == PER_LINE:
            tax = sum(tax_exclusive(net, rate) for net in nets)
        else:
            tax = tax_exclusive(sum(nets), rate)
        totals.append(RateTotal(rate, sum(nets), tax))
    return totals


def total_tax(lines, method=PER_LINE):
    return sum(total.tax for total in document_tax(lines, method))


def rounding_difference(lines):
    """Per-line tax minus per-document tax for the same lines."""
    return total_tax(lines, PER_LINE) - total_tax(lines, PER_DOCUMENT)
