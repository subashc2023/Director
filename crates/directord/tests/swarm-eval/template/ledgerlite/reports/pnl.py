"""Profit and loss for a period."""

from decimal import Decimal

from ledgerlite.money.core import Money
from ledgerlite.reports.accounts import INCOME
from ledgerlite.rounding.modes import HALF_UP, round_decimal

REVENUE = "revenue"
COST_OF_SALES = "cost_of_sales"
OPERATING_EXPENSES = "operating_expenses"
OTHER_INCOME = "other_income"
FINANCE_COSTS = "finance_costs"
TAX_EXPENSE = "tax_expense"

SECTIONS = (REVENUE, COST_OF_SALES, OPERATING_EXPENSES, OTHER_INCOME, FINANCE_COSTS, TAX_EXPENSE)

TITLES = {
    REVENUE: "Revenue",
    COST_OF_SALES: "Cost of sales",
    OPERATING_EXPENSES: "Operating expenses",
    OTHER_INCOME: "Other income",
    FINANCE_COSTS: "Finance costs",
    TAX_EXPENSE: "Income tax",
}


def margin(part, whole):
    """part as a percentage of whole, to one place, half-up; None when whole is zero."""
    if whole == 0:
        return None
    return round_decimal(Decimal(part) * 100 / Decimal(whole), 1, HALF_UP)


class ProfitAndLoss:
    """Section amounts are positive when they add to the result for income sections and
    when they reduce it for expense sections."""

    def __init__(self, start, end, currency, lines):
        self.start = start
        self.end = end
        self.currency = currency
        self.lines = lines
        totals = {section: sum(amount for _, _, amount in lines.get(section, ())) for section in SECTIONS}
        self.section_totals = totals
        self.revenue = totals[REVENUE]
        self.cost_of_sales = totals[COST_OF_SALES]
        self.gross_profit = self.revenue - self.cost_of_sales
        self.operating_expenses = totals[OPERATING_EXPENSES]
        self.other_income = totals[OTHER_INCOME]
        self.operating_result = self.gross_profit - self.operating_expenses + self.other_income
        self.finance_costs = totals[FINANCE_COSTS]
        self.result_before_tax = self.operating_result - self.finance_costs
        self.tax = totals[TAX_EXPENSE]
        self.net_result = self.result_before_tax - self.tax
        self.gross_margin = margin(self.gross_profit, self.revenue)
        self.operating_margin = margin(self.operating_result, self.revenue)
        self.net_margin = margin(self.net_result, self.revenue)

    def money(self, name):
        return Money(getattr(self, name), self.currency)


def profit_and_loss(journal, chart, start, end, currency="EUR"):
    """The profit and loss of postings dated from start to end, both included."""
    balances = journal.balances(start, end, currency)
    lines = {}
    for account in chart:
        if account.section not in SECTIONS:
            continue
        balance = balances.get(account.code, 0)
        if balance == 0:
            continue
        amount = -balance if account.type == INCOME else balance
        lines.setdefault(account.section, []).append((account.code, account.name, amount))
    return ProfitAndLoss(start, end, currency, lines)


def compare(current, previous):
    """(title, current, previous, change, change percent) for the main lines of two periods."""
    rows = []
    for name, title in (
        ("revenue", "Revenue"),
        ("gross_profit", "Gross profit"),
        ("operating_expenses", "Operating expenses"),
        ("operating_result", "Operating result"),
        ("net_result", "Net result"),
    ):
        now = getattr(current, name)
        before = getattr(previous, name)
        rows.append((title, now, before, now - before, margin(now - before, abs(before))))
    return rows
