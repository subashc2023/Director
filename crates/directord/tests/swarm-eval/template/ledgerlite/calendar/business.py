"""Business days and business-day adjustment conventions."""

from datetime import date, timedelta

from ledgerlite.calendar.holidays import is_holiday
from ledgerlite.calendar.months import days_in_month

UNADJUSTED = "unadjusted"
FOLLOWING = "following"
MODIFIED_FOLLOWING = "modified_following"
PRECEDING = "preceding"
MODIFIED_PRECEDING = "modified_preceding"
CONVENTIONS = (UNADJUSTED, FOLLOWING, MODIFIED_FOLLOWING, PRECEDING, MODIFIED_PRECEDING)

_DAY = timedelta(days=1)


def is_weekend(d):
    return d.weekday() >= 5


def is_business_day(d, region=None):
    """Monday to Friday and, when a region is given, not one of its holidays."""
    if is_weekend(d):
        return False
    return not (region and is_holiday(d, region))


def following(d, region=None):
    while not is_business_day(d, region):
        d += _DAY
    return d


def preceding(d, region=None):
    while not is_business_day(d, region):
        d -= _DAY
    return d


def modified_following(d, region=None):
    """The following business day, unless that is in the next month: then the preceding."""
    moved = following(d, region)
    if moved.month != d.month:
        return preceding(d, region)
    return moved


def modified_preceding(d, region=None):
    moved = preceding(d, region)
    if moved.month != d.month:
        return following(d, region)
    return moved


_ADJUSTERS = {
    UNADJUSTED: lambda d, region: d,
    FOLLOWING: following,
    MODIFIED_FOLLOWING: modified_following,
    PRECEDING: preceding,
    MODIFIED_PRECEDING: modified_preceding,
}


def adjust(d, convention, region=None):
    try:
        adjuster = _ADJUSTERS[convention]
    except KeyError:
        raise ValueError("unknown business-day convention %r" % (convention,))
    return adjuster(d, region)


def add_business_days(d, days, region=None):
    """Move forward (or back, for a negative count) by a number of business days."""
    step = _DAY if days >= 0 else -_DAY
    remaining = abs(days)
    while remaining:
        d += step
        if is_business_day(d, region):
            remaining -= 1
    return d


def business_days_between(start, end, region=None):
    """The business days d with start <= d < end; negative when end is before start."""
    if end < start:
        return -business_days_between(end, start, region)
    count = 0
    d = start
    while d < end:
        if is_business_day(d, region):
            count += 1
        d += _DAY
    return count


def business_days_in_month(year, month, region=None):
    d = date(year, month, 1)
    count = 0
    while d.month == month:
        if is_business_day(d, region):
            count += 1
        d += _DAY
    return count


def last_business_day(year, month, region=None):
    return preceding(date(year, month, days_in_month(year, month)), region)
