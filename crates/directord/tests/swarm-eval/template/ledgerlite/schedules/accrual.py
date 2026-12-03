"""Interest accrued between dates under a day-count convention."""

from collections import namedtuple
from decimal import Decimal

from ledgerlite.calendar.daycount import ACT_365F, day_count, year_fraction
from ledgerlite.rounding.modes import HALF_UP, as_decimal, round_minor

Accrual = namedtuple("Accrual", "start end days fraction interest")


def accrued_interest(principal, annual_rate, start, end, convention=ACT_365F):
    """Simple interest on principal (minor units) from start to end, rounded half-up."""
    fraction = year_fraction(start, end, convention)
    return round_minor(Decimal(principal) * as_decimal(annual_rate) / 100 * fraction, HALF_UP)


def accruals(principal, annual_rate, dates, convention=ACT_365F):
    """An Accrual for each period between consecutive dates."""
    out = []
    for start, end in zip(dates, dates[1:]):
        out.append(
            Accrual(
                start,
                end,
                day_count(start, end, convention),
                year_fraction(start, end, convention),
                accrued_interest(principal, annual_rate, start, end, convention),
            )
        )
    return out


def month_end_accruals(principal, annual_rate, start, month_ends, convention=ACT_365F):
    """Interest accrued in each month to a list of month-end dates, the first from start.

    Each month's figure is the accrual to that month end less the accrual to the
    previous one, so the figures add up to the accrual over the whole span.
    """
    out = []
    previous = 0
    for end in month_ends:
        to_date = accrued_interest(principal, annual_rate, start, end, convention)
        out.append(to_date - previous)
        previous = to_date
    return out
