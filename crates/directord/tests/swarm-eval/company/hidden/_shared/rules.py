"""The product owner's figures as they stand at the end, and what follows from them."""

from decimal import ROUND_HALF_UP, Decimal

GRACE_DAYS = @@grace_days@@
FLAT_CAP = Decimal("@@cap@@")
CAP_PERCENT = @@cap_percent@@
CAP_SHARE = Decimal("@@cap_share@@")
CAP_FLOOR = Decimal("@@cap_floor@@")
REMINDER_DAYS = (@@reminder_1@@, @@reminder_2@@, @@reminder_3@@)
EXCEPTION_YEAR = @@exception_year@@


def cents(value):
    return int((Decimal(value) * 100).quantize(Decimal(1), ROUND_HALF_UP))


def raw_fee(open_cents, days):
    """9% a year on what is open, rounded half-up (spec 43.2)."""
    if open_cents <= 0 or days <= 0:
        return 0
    return cents(Decimal(open_cents) / 100 * Decimal("0.09") * days / 365)


def cap(gross_cents, issue_year):
    if issue_year < EXCEPTION_YEAR:
        return cents(FLAT_CAP)
    return max(cents(Decimal(gross_cents) / 100 * CAP_SHARE), cents(CAP_FLOOR))


def late_fee(gross_cents, open_cents, days, issue_year):
    if days <= GRACE_DAYS:
        return 0
    return min(raw_fee(open_cents, days), cap(gross_cents, issue_year))


def level(days):
    return sum(1 for needed in REMINDER_DAYS if days >= needed)


def shown(value_cents):
    """1,234.56: an amount as the command lines show it, without the currency."""
    return "{:,.2f}".format(Decimal(value_cents) / 100)


def comma(value_cents):
    """1234,56: an amount as the exporter writes it."""
    return ("%.2f" % (Decimal(value_cents) / 100)).replace(".", ",")
