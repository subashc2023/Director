"""Revaluing foreign-currency balances at closing rates."""

from collections import namedtuple

from ledgerlite.currency.table import exponent
from ledgerlite.money.core import Money
from ledgerlite.reports.journal import Entry, Posting
from ledgerlite.rounding.modes import HALF_EVEN, as_decimal, to_minor

GAIN_ACCOUNT = "4910"
LOSS_ACCOUNT = "7010"

RevaluationRow = namedtuple("RevaluationRow", "account currency foreign book revalued difference")


def revalued_amount(foreign, rate, functional="EUR"):
    """foreign in the functional currency at rate (units of foreign per functional unit)."""
    rate = as_decimal(rate)
    if rate <= 0:
        raise ValueError("a closing rate must be positive, got %s" % rate)
    return Money(to_minor(foreign.to_decimal() / rate, exponent(functional), HALF_EVEN), functional)


def revalue(balances, closing_rates, functional="EUR"):
    """A row per foreign balance: what it is now worth and the gain (or loss) on its book value.

    balances holds (account, foreign Money, book value Money) triples; closing_rates
    maps a currency to its units per functional unit. Rows come in account and
    currency order, and balances already in the functional currency are skipped.
    """
    rows = []
    for account, foreign, book in sorted(balances, key=lambda b: (b[0], b[1].currency)):
        if foreign.currency == functional:
            continue
        if book.currency != functional:
            raise ValueError("book value of %s is not in %s" % (account, functional))
        try:
            rate = closing_rates[foreign.currency]
        except KeyError:
            raise KeyError("no closing rate for %s" % foreign.currency)
        revalued = revalued_amount(foreign, rate, functional)
        rows.append(RevaluationRow(account, foreign.currency, foreign, book, revalued, revalued - book))
    return rows


def net_difference(rows, functional="EUR"):
    total = Money.zero(functional)
    for row in rows:
        total = total + row.difference
    return total


def revaluation_entries(rows, on, gain_account=GAIN_ACCOUNT, loss_account=LOSS_ACCOUNT):
    """One entry per row with a difference: the account against the gain or loss account."""
    entries = []
    for row in rows:
        if row.difference.is_zero():
            continue
        other = gain_account if row.difference.amount > 0 else loss_account
        entries.append(
            Entry(
                on,
                [Posting(row.account, row.difference), Posting(other, -row.difference)],
                reference="REVAL-%s-%s" % (row.account, row.currency),
                description="Revaluation of %s %s" % (row.account, row.currency),
            )
        )
    return entries
