import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.reports import margin, profit_and_loss
from ledgerlite.reports.pnl import compare

from tests.reports.helpers import chart, eur, quarter, small_journal

JANUARY = (date(2026, 1, 1), date(2026, 1, 31))


class ProfitAndLossTest(unittest.TestCase):
    def test_small(self):
        pnl = profit_and_loss(small_journal(), chart(), *JANUARY)
        self.assertEqual(
            (pnl.revenue, pnl.cost_of_sales, pnl.gross_profit, pnl.operating_expenses, pnl.other_income),
            (100000, 40000, 60000, 20000, 2000),
        )
        self.assertEqual((pnl.operating_result, pnl.result_before_tax, pnl.net_result), (42000, 37000, 30000))

    def test_margins(self):
        pnl = profit_and_loss(small_journal(), chart(), *JANUARY)
        self.assertEqual((pnl.gross_margin, pnl.operating_margin, pnl.net_margin), (Decimal("60.0"), Decimal("42.0"), Decimal("30.0")))

    def test_lines(self):
        pnl = profit_and_loss(small_journal(), chart(), *JANUARY)
        self.assertEqual(pnl.lines["revenue"], [("4000", "Sales of products", 100000)])
        self.assertEqual(pnl.money("net_result"), eur(30000))

    def test_quarter(self):
        pnl = profit_and_loss(quarter(), chart(), date(2026, 1, 1), date(2026, 3, 31))
        self.assertEqual((pnl.revenue, pnl.gross_profit, pnl.net_result), (30594944, 28291771, 16410892))
        self.assertEqual(pnl.operating_margin, Decimal("53.8"))

    def test_february(self):
        pnl = profit_and_loss(quarter(), chart(), date(2026, 2, 1), date(2026, 2, 28))
        self.assertEqual((pnl.revenue, pnl.net_result), (10133521, 5852487))

    def test_empty_period(self):
        pnl = profit_and_loss(small_journal(), chart(), date(2026, 2, 1), date(2026, 2, 28))
        self.assertEqual(pnl.net_result, 0)
        self.assertIsNone(pnl.gross_margin)

    def test_compare(self):
        rows = compare(profit_and_loss(small_journal(), chart(), *JANUARY), profit_and_loss(small_journal(), chart(), date(2025, 12, 1), date(2025, 12, 31)))
        self.assertEqual(rows[0], ("Revenue", 100000, 0, 100000, None))


class MarginTest(unittest.TestCase):
    def test_rounds_half_up_to_one_place(self):
        self.assertEqual(margin(1, 3), Decimal("33.3"))
        self.assertEqual(margin(2, 3), Decimal("66.7"))
        self.assertEqual(margin(1, 8), Decimal("12.5"))
        self.assertEqual(margin(1, 16), Decimal("6.3"))

    def test_of_nothing(self):
        self.assertIsNone(margin(5, 0))


if __name__ == "__main__":
    unittest.main()
