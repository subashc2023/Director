"""Loans repaid in equal parts of principal (straight-line), with interest on the balance."""

from ledgerlite.schedules.annuity import Row, interest_for, periodic_rate
from ledgerlite.schedules.dates import months_per_period, payment_dates


def principal_parts(principal, periods):
    """Equal parts of principal; the first (principal mod periods) parts are one unit more."""
    if periods < 1:
        raise ValueError("periods must be at least 1")
    base, extra = divmod(principal, periods)
    return [base + 1 if k < extra else base for k in range(periods)]


def straight_line_schedule(principal, annual_rate, periods, first_due, per_year=12, eom=False, convention=None, region=None):
    rate = periodic_rate(annual_rate, per_year)
    dates = payment_dates(first_due, periods, months_per_period(per_year), eom, convention, region)
    balance = principal
    rows = []
    for period, (due, part) in enumerate(zip(dates, principal_parts(principal, periods)), 1):
        interest = interest_for(balance, rate)
        balance -= part
        rows.append(Row(period, due, part + interest, interest, part, balance))
    return rows


def first_and_last_payment(rows):
    return rows[0].payment, rows[-1].payment
