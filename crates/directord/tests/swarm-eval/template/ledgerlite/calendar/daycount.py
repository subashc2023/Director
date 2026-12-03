"""Day-count conventions: how many days, and what fraction of a year, lie between dates."""

from datetime import date
from decimal import Decimal

from ledgerlite.calendar.months import days_in_month, days_in_year

ACT_360 = "ACT/360"
ACT_365F = "ACT/365F"
ACT_ACT_ISDA = "ACT/ACT ISDA"
THIRTY_360_US = "30/360 US"
THIRTY_E_360 = "30E/360"
THIRTY_E_360_ISDA = "30E/360 ISDA"
CONVENTIONS = (ACT_360, ACT_365F, ACT_ACT_ISDA, THIRTY_360_US, THIRTY_E_360, THIRTY_E_360_ISDA)

_ALIASES = {
    "ACT/365": ACT_365F,
    "ACT/365 FIXED": ACT_365F,
    "ACTUAL/360": ACT_360,
    "ACTUAL/365F": ACT_365F,
    "ACT/ACT": ACT_ACT_ISDA,
    "ACTUAL/ACTUAL ISDA": ACT_ACT_ISDA,
    "30/360": THIRTY_360_US,
    "BOND BASIS": THIRTY_360_US,
    "30E/360 EUROBOND": THIRTY_E_360,
    "EUROBOND BASIS": THIRTY_E_360,
    "30E/360 (ISDA)": THIRTY_E_360_ISDA,
}


class DayCountError(ValueError):
    """Raised for an unknown convention."""


def convention(name):
    """The canonical name of a convention, accepting common aliases."""
    key = " ".join(str(name).upper().split())
    if key in CONVENTIONS:
        return key
    if key in _ALIASES:
        return _ALIASES[key]
    raise DayCountError("unknown day-count convention %r" % (name,))


def _last_of_february(d):
    return d.month == 2 and d.day == days_in_month(d.year, 2)


def _thirty(start, end, d1, d2):
    return 360 * (end.year - start.year) + 30 * (end.month - start.month) + (d2 - d1)


def _days_30_360_us(start, end):
    d1, d2 = start.day, end.day
    if d1 == 31:  #<D4
    if d1 == 31 or _last_of_february(start):  #>D4
        d1 = 30
    if d2 == 31 and d1 == 30:
        d2 = 30
    return _thirty(start, end, d1, d2)


def _days_30e_360(start, end):
    return _thirty(start, end, min(start.day, 30), min(end.day, 30))


def _days_30e_360_isda(start, end, maturity):
    d1 = 30 if start.day == 31 or _last_of_february(start) else start.day
    d2 = end.day
    if d2 == 31 or (_last_of_february(end) and end != maturity):
        d2 = 30
    return _thirty(start, end, d1, d2)


def day_count(start, end, name, maturity=None):
    """The days from start to end under a convention; negative when end is earlier."""
    name = convention(name)
    if end < start:
        return -day_count(end, start, name, maturity)
    if name in (ACT_360, ACT_365F, ACT_ACT_ISDA):
        return (end - start).days
    if name == THIRTY_360_US:
        return _days_30_360_us(start, end)
    if name == THIRTY_E_360:
        return _days_30e_360(start, end)
    return _days_30e_360_isda(start, end, maturity)


def _act_act_isda(start, end):
    total = Decimal(0)
    current = start
    while current < end:
        stop = min(date(current.year + 1, 1, 1), end)
        total += Decimal((stop - current).days) / days_in_year(current.year)
        current = stop
    return total


def year_fraction(start, end, name, maturity=None):
    """The fraction of a year from start to end, as a Decimal."""
    name = convention(name)
    if end < start:
        return -year_fraction(end, start, name, maturity)
    if name == ACT_ACT_ISDA:
        return _act_act_isda(start, end)
    days = Decimal(day_count(start, end, name, maturity))
    if name == ACT_365F:
        return days / 365
    return days / 360
