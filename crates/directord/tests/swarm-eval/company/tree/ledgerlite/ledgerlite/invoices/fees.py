#only late_fees
"""Late fees on overdue invoices (spec chapter 43)."""

from datetime import date
from decimal import Decimal

from ledgerlite.invoices.totals import invoice_totals
from ledgerlite.money.core import Money
from ledgerlite.rounding.modes import HALF_UP, to_minor

ANNUAL_RATE = Decimal("0.09")

# The product owner's limits (43.4).
GRACE_DAYS = @@grace_days@@
CAP_SHARE = Decimal("@@cap_share@@")  # of the invoice's gross total
CAP_FLOOR = Decimal("@@cap_floor@@")  # the cap is never less than this
FLAT_CAP = Decimal("@@cap@@")  # the cap of invoices issued before FLAT_CAP_BEFORE
FLAT_CAP_BEFORE = date(@@exception_year@@, 1, 1)


def raw_fee(open_amount, days_overdue):
    """Simple interest at 9% a year on what is open, rounded half-up (43.2)."""
    if not open_amount.is_positive() or days_overdue <= 0:
        return Money.zero(open_amount.currency)
    value = open_amount.to_decimal() * ANNUAL_RATE * days_overdue / 365
    return Money(to_minor(value, open_amount.exponent, HALF_UP), open_amount.currency)


def cap(invoice):
    """The most an invoice's late fee can be."""
    currency = invoice.currency
    if invoice.issue_date < FLAT_CAP_BEFORE:
        return Money.from_decimal(FLAT_CAP, currency, HALF_UP)
    gross = invoice_totals(invoice).gross
    share = Money(to_minor(gross.to_decimal() * CAP_SHARE, gross.exponent, HALF_UP), currency)
    return max(share, Money.from_decimal(CAP_FLOOR, currency, HALF_UP))


def late_fee(invoice, open_amount, days_overdue):
    """The late fee on an invoice with open_amount still open, days_overdue days after it fell due."""
    if days_overdue <= GRACE_DAYS:
        return Money.zero(invoice.currency)
    return min(raw_fee(open_amount, days_overdue), cap(invoice))
