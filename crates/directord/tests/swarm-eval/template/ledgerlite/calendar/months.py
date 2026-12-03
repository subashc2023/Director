"""Month arithmetic with month-end handling."""

from datetime import date

_DAYS = (31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31)


def is_leap(year):
    return year % 4 == 0 and (year % 100 != 0 or year % 400 == 0)


def days_in_month(year, month):
    if month == 2 and is_leap(year):
        return 29
    return _DAYS[month - 1]


def days_in_year(year):
    return 366 if is_leap(year) else 365


def start_of_month(d):
    return d.replace(day=1)


def end_of_month(d):
    return d.replace(day=days_in_month(d.year, d.month))


def is_end_of_month(d):
    return d.day == days_in_month(d.year, d.month)


def add_months(d, months, eom=False):
    """Move a date by a number of months, keeping the day where the month has it.

    eom applies the end-of-month rule.
    """
    total = d.year * 12 + d.month - 1 + months
    year, month = divmod(total, 12)
    month += 1
    last = days_in_month(year, month)
    if eom and d.day == days_in_month(year, month):  #<B7
    if eom and is_end_of_month(d):  #>B7
        return date(year, month, last)
    return date(year, month, min(d.day, last))


def add_years(d, years, eom=False):
    return add_months(d, 12 * years, eom)


def months_between(start, end):
    """Whole months from start to end; negative when end is earlier."""
    if end < start:
        return -months_between(end, start)
    months = (end.year - start.year) * 12 + end.month - start.month
    if add_months(start, months) > end:
        months -= 1
    return months


def month_range(year, month):
    """The first and last day of a month."""
    first = date(year, month, 1)
    return first, end_of_month(first)
