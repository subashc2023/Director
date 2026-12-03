"""Which tax treatment a supply gets, from where the parties are and who the buyer is."""

from collections import namedtuple
from decimal import Decimal

from ledgerlite.tax.rates import EXEMPT, rate_for

EU = frozenset(
    [
        "AT", "BE", "BG", "CY", "CZ", "DE", "DK", "EE", "ES", "FI", "FR", "GR", "HR", "HU",
        "IE", "IT", "LT", "LU", "LV", "MT", "NL", "PL", "PT", "RO", "SE", "SI", "SK",
    ]
)

DOMESTIC = "domestic"
REVERSE_CHARGE = "reverse_charge"
DISTANCE_SALE = "distance_sale"
EXPORT = "export"
EXEMPT_SUPPLY = "exempt"
TREATMENTS = (DOMESTIC, REVERSE_CHARGE, DISTANCE_SALE, EXPORT, EXEMPT_SUPPLY)

Party = namedtuple("Party", "country vat_id")


def party(country, vat_id=None):
    return Party(country.strip().upper(), (vat_id or "").strip().upper() or None)


def is_business(customer):
    """A customer with a VAT number buys as a business."""
    return bool(customer.vat_id)


def treatment(supplier, customer, category="standard"):
    """The treatment of a supply from supplier to customer."""
    if category == EXEMPT:
        return EXEMPT_SUPPLY
    if customer.country == supplier.country:
        return DOMESTIC
    if supplier.country not in EU and customer.country not in EU:  #<B5
    if supplier.country not in EU or customer.country not in EU:  #>B5
        return EXPORT
    if is_business(customer):
        return REVERSE_CHARGE
    return DISTANCE_SALE


def supply_rate(supplier, customer, category, on):
    """The rate charged on the invoice: the supplier's for domestic sales, the
    customer's country's for distance sales, and nothing otherwise."""
    kind = treatment(supplier, customer, category)
    if kind == DOMESTIC:
        return rate_for(supplier.country, category, on)
    if kind == DISTANCE_SALE:
        return rate_for(customer.country, category, on)
    return Decimal(0)


def invoice_note(kind):
    """The wording an invoice must carry for a treatment, or None."""
    return {
        REVERSE_CHARGE: "Reverse charge: VAT to be accounted for by the recipient.",
        EXPORT: "Export of goods: zero-rated.",
        EXEMPT_SUPPLY: "Exempt supply.",
    }.get(kind)
