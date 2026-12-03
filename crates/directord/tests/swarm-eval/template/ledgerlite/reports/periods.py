"""Fiscal years and periods."""

from datetime import date, timedelta

from ledgerlite.calendar.months import add_months, end_of_month


def _check_month(start_month):
    if not 1 <= start_month <= 12:
        raise ValueError("a fiscal year starts in month 1 to 12, got %r" % (start_month,))


def fiscal_year(d, start_month=1):
    """The fiscal year a date falls in, named by the calendar year in which it ends."""
    _check_month(start_month)
    if start_month == 1 or d.month < start_month:
        return d.year
    return d.year + 1


def fiscal_year_bounds(year, start_month=1):
    """The first and last day of a fiscal year."""
    _check_month(start_month)
    first = date(year if start_month == 1 else year - 1, start_month, 1)
    return first, add_months(first, 12) - timedelta(days=1)


def period_of(d, start_month=1):
    """(fiscal year, period 1 to 12) of a date."""
    return fiscal_year(d, start_month), (d.month - start_month) % 12 + 1


def period_bounds(year, period, start_month=1):
    if not 1 <= period <= 12:
        raise ValueError("a period is 1 to 12, got %r" % (period,))
    first, _ = fiscal_year_bounds(year, start_month)
    start = add_months(first, period - 1)
    return start, end_of_month(start)


def quarter_of(d, start_month=1):
    year, period = period_of(d, start_month)
    return year, (period - 1) // 3 + 1


def period_label(year, period):
    return "FY%d P%02d" % (year, period)

