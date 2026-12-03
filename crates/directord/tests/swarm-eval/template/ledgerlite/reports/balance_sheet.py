"""The balance sheet on a date."""

from ledgerlite.money.core import Money
from ledgerlite.reports.accounts import ASSET, EQUITY, EXPENSE, INCOME, LIABILITY
from ledgerlite.reports.periods import fiscal_year, fiscal_year_bounds


class BalanceSheet:
    """Assets are positive on the debit side; liabilities and equity on the credit side.

    The result of the fiscal year so far is shown as a line of equity of its own.
    """

    def __init__(self, as_of, currency, assets, liabilities, equity, current_result):
        self.as_of = as_of
        self.currency = currency
        self.assets = assets
        self.liabilities = liabilities
        self.equity = equity
        self.current_result = current_result
        self.total_assets = sum(amount for _, _, amount in assets)
        self.total_liabilities = sum(amount for _, _, amount in liabilities)
        self.total_equity = sum(amount for _, _, amount in equity) + current_result

    @property
    def is_balanced(self):
        return self.total_assets == self.total_liabilities + self.total_equity

    def money(self, name):
        return Money(getattr(self, name), self.currency)


def balance_sheet(journal, chart, as_of, currency="EUR", fiscal_start_month=1):
    """The balance sheet of postings up to and including as_of."""
    balances = journal.balances(None, as_of, currency)
    year = fiscal_year(as_of, fiscal_start_month)
    year_start, _ = fiscal_year_bounds(year, fiscal_start_month)
    sections = {ASSET: [], LIABILITY: [], EQUITY: []}
    earlier_result = 0
    for account in chart:
        balance = balances.get(account.code, 0)
        if account.type in (INCOME, EXPENSE):
            continue
        if balance == 0:
            continue
        amount = balance if account.type == ASSET else -balance
        sections[account.type].append((account.code, account.name, amount))
    year_balances = journal.balances(year_start, as_of, currency)
    for account in chart:
        if account.type in (INCOME, EXPENSE):
            earlier_result -= balances.get(account.code, 0) - year_balances.get(account.code, 0)
    current_result = -sum(year_balances.get(a.code, 0) for a in chart if a.type in (INCOME, EXPENSE))
    if earlier_result:
        sections[EQUITY].append(("", "Results of earlier years not yet closed", earlier_result))
    return BalanceSheet(as_of, currency, sections[ASSET], sections[LIABILITY], sections[EQUITY], current_result)
