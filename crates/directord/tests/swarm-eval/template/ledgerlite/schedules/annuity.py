"""Loans repaid in equal instalments (annuities)."""

from collections import namedtuple
from decimal import Decimal

from ledgerlite.rounding.modes import HALF_UP, as_decimal, round_minor
from ledgerlite.schedules.dates import months_per_period, payment_dates

Row = namedtuple("Row", "period due payment interest principal balance")


def periodic_rate(annual_rate, per_year):
    """The rate for one period as a fraction: 6 percent a year, monthly, gives 0.005."""
    return as_decimal(annual_rate) / 100 / per_year


def annuity_payment(principal, annual_rate, periods, per_year=12):
    """The equal instalment, in minor units, that repays principal over periods."""
    if periods < 1:
        raise ValueError("periods must be at least 1")
    rate = periodic_rate(annual_rate, per_year)
    if rate == 0:
        return round_minor(Decimal(principal) / periods, HALF_UP)
    value = Decimal(principal) * rate / (1 - (1 + rate) ** -periods)
    return round_minor(value, HALF_UP)


def interest_for(balance, rate):
    return round_minor(Decimal(balance) * rate, HALF_UP)


def annuity_schedule(principal, annual_rate, periods, first_due, per_year=12, eom=False, convention=None, region=None):
    """The rows of an annuity schedule.

    Every instalment is the annuity payment except the last, which repays whatever
    balance remains plus its interest.
    """
    rate = periodic_rate(annual_rate, per_year)
    payment = annuity_payment(principal, annual_rate, periods, per_year)
    dates = payment_dates(first_due, periods, months_per_period(per_year), eom, convention, region)
    balance = principal
    rows = []
    for period, due in enumerate(dates, 1):
        interest = interest_for(balance, rate)
        if period == periods:
            part = balance
        else:
            part = min(payment - interest, balance)
        balance -= part
        rows.append(Row(period, due, part + interest, interest, part, balance))
    return rows


def total_interest(rows):
    return sum(row.interest for row in rows)


def total_paid(rows):
    return sum(row.payment for row in rows)
