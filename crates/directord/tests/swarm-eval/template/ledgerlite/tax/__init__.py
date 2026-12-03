"""Tax rates and tax calculations."""

from ledgerlite.tax.calc import effective_rate, gross_from_net, net_from_gross_target, split_inclusive, tax_exclusive
from ledgerlite.tax.compound import SCHEMES, ComponentTax, TaxComponent, compound_tax, component, scheme, total_compound_tax
from ledgerlite.tax.document import PER_DOCUMENT, PER_LINE, RateTotal, document_tax, rounding_difference, total_tax
from ledgerlite.tax.exemptions import (
    DISTANCE_SALE,
    DOMESTIC,
    EU,
    EXEMPT_SUPPLY,
    EXPORT,
    REVERSE_CHARGE,
    Party,
    party,
    supply_rate,
    treatment,
)
from ledgerlite.tax.rates import (
    CATEGORIES,
    ACCOMMODATION,
    EXEMPT,
    INTERMEDIATE,
    REDUCED,
    STANDARD,
    SUPER_REDUCED,
    ZERO,
    TaxRate,
    UnknownRate,
    all_rates,
    history,
    jurisdictions,
    rate_for,
)
