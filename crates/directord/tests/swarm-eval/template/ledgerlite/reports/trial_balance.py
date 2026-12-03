"""The trial balance: every account's balance on a date, in debit and credit columns."""

from collections import namedtuple

from ledgerlite.money.core import Money

TrialBalanceRow = namedtuple("TrialBalanceRow", "code name debit credit")


class TrialBalance:
    def __init__(self, as_of, currency, rows):
        self.as_of = as_of
        self.currency = currency
        self.rows = rows
        self.total_debit = Money(sum(row.debit.amount for row in rows), currency)
        self.total_credit = Money(sum(row.credit.amount for row in rows), currency)

    @property
    def is_balanced(self):
        return self.total_debit == self.total_credit

    @property
    def difference(self):
        return self.total_debit - self.total_credit

    def row(self, code):
        for row in self.rows:
            if row.code == code:
                return row
        return None


def trial_balance(journal, chart, as_of=None, currency="EUR", include_zero=False):
    """Balances of every account up to and including as_of, in account-code order."""
    balances = journal.balances(None, as_of, currency)
    zero = Money.zero(currency)
    rows = []
    for account in chart:
        balance = balances.pop(account.code, 0)
        if balance == 0 and not include_zero:
            continue
        if balance > 0:
            rows.append(TrialBalanceRow(account.code, account.name, Money(balance, currency), zero))
        else:
            rows.append(TrialBalanceRow(account.code, account.name, zero, Money(-balance, currency)))
    if balances:
        unknown = ", ".join(sorted(balances))
        raise KeyError("postings to accounts not in the chart: %s" % unknown)
    return TrialBalance(as_of, currency, rows)


def closing_balances(trial):
    """Account code -> signed balance (debit positive) as Money."""
    return {row.code: row.debit - row.credit for row in trial.rows}
