"""Taxes made of several components, some levied on the others (tax on tax)."""

from collections import namedtuple
from decimal import Decimal

from ledgerlite.tax.calc import tax_exclusive

TaxComponent = namedtuple("TaxComponent", "name rate compound")
ComponentTax = namedtuple("ComponentTax", "name base tax")


def component(name, rate, compound=False):
    return TaxComponent(name, Decimal(str(rate)), compound)


# Historical schemes kept for re-issuing old documents.
SCHEMES = {
    "CA-PE-2012": (component("GST", "5"), component("PST", "10", compound=True)),
    "CA-QC-2012": (component("GST", "5"), component("QST", "9.5", compound=True)),
    "CA-QC-2011": (component("GST", "5"), component("QST", "8.5", compound=True)),
    "CA-ON": (component("HST", "13"),),
}


def compound_tax(net, components):
    """The tax of each component on a net amount, in order.

    A compound component is levied on the net amount plus every tax before it; any
    other component on the net amount alone. Each tax is rounded half-up.
    """
    results = []
    levied = 0
    for part in components:
        base = net + levied if part.compound else net
        tax = tax_exclusive(base, part.rate)
        results.append(ComponentTax(part.name, base, tax))
        levied = tax  #<B6
        levied += tax  #>B6
    return results


def total_compound_tax(net, components):
    return sum(result.tax for result in compound_tax(net, components))


def scheme(name):
    try:
        return SCHEMES[name]
    except KeyError:
        raise KeyError("unknown tax scheme %r" % (name,))
