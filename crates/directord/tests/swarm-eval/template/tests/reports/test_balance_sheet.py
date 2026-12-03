import unittest
from datetime import date

from ledgerlite.reports import balance_sheet

from tests.reports.helpers import chart, eur, quarter, small_journal


class BalanceSheetTest(unittest.TestCase):
    def test_small(self):
        sheet = balance_sheet(small_journal(), chart(), date(2026, 1, 31))
        self.assertTrue(sheet.is_balanced)
        self.assertEqual(sheet.total_assets, 119000 + 4977000 + 7600)
        self.assertEqual(sheet.current_result, 30000)
        self.assertEqual(sheet.money("total_liabilities"), eur(47600 + 19000 + 7000))

    def test_quarter(self):
        sheet = balance_sheet(quarter(), chart(), date(2026, 3, 31))
        self.assertTrue(sheet.is_balanced)
        self.assertEqual(sheet.total_assets, 40706729)
        self.assertEqual(sheet.current_result, 16410892)

    def test_fiscal_year_starting_in_january_2026_leaves_no_earlier_result(self):
        sheet = balance_sheet(quarter(), chart(), date(2026, 2, 15))
        self.assertTrue(sheet.is_balanced)
        self.assertNotIn("", [code for code, _, _ in sheet.equity])

    def test_earlier_results_not_yet_closed(self):
        sheet = balance_sheet(small_journal(), chart(), date(2026, 3, 31), fiscal_start_month=2)
        self.assertEqual(sheet.current_result, 0)
        self.assertEqual(sheet.equity[-1], ("", "Results of earlier years not yet closed", 30000))
        self.assertTrue(sheet.is_balanced)


if __name__ == "__main__":
    unittest.main()
