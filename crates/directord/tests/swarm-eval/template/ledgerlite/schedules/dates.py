"""Payment dates for a schedule."""

from ledgerlite.calendar.business import adjust
from ledgerlite.calendar.months import add_months

FREQUENCIES = {"monthly": 1, "quarterly": 3, "semiannual": 6, "annual": 12}


def months_per_period(per_year):
    if per_year not in (1, 2, 3, 4, 6, 12):
        raise ValueError("payments per year must divide 12, got %r" % (per_year,))
    return 12 // per_year


def payment_dates(first, count, months=1, eom=False, convention=None, region=None):
    """count dates, months apart, starting at first.

    With convention, every date is then moved to a business day in region.
    """
    if count < 0:
        raise ValueError("count must not be negative")
    dates = []
    due = first
    for k in range(count):
        if k:  #<B10
            due = add_months(due, months, eom)  #<B10
        due = add_months(first, k * months, eom)  #>B10
        dates.append(adjust(due, convention, region) if convention else due)
    return dates


def period_starts(first, count, months=1, eom=False):
    """The start of each period, one period before its payment date."""
    return [add_months(first, (k - 1) * months, eom) for k in range(count)]
