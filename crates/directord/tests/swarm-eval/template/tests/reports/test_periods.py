import unittest
from datetime import date

from ledgerlite.reports import fiscal_year, period_bounds, period_label, period_of, quarter_of
from ledgerlite.reports.periods import fiscal_year_bounds


class PeriodsTest(unittest.TestCase):
    def test_calendar_year(self):
        self.assertEqual(fiscal_year(date(2026, 3, 31)), 2026)
        self.assertEqual(period_of(date(2026, 3, 31)), (2026, 3))

    def test_year_starting_in_july(self):
        self.assertEqual(fiscal_year(date(2026, 7, 1), 7), 2027)
        self.assertEqual(fiscal_year(date(2026, 6, 30), 7), 2026)
        self.assertEqual(period_of(date(2026, 7, 15), 7), (2027, 1))
        self.assertEqual(period_of(date(2027, 6, 1), 7), (2027, 12))

    def test_bounds(self):
        self.assertEqual(fiscal_year_bounds(2027, 7), (date(2026, 7, 1), date(2027, 6, 30)))
        self.assertEqual(period_bounds(2027, 1, 7), (date(2026, 7, 1), date(2026, 7, 31)))
        self.assertEqual(period_bounds(2028, 2), (date(2028, 2, 1), date(2028, 2, 29)))

    def test_quarters(self):
        self.assertEqual(quarter_of(date(2026, 8, 1), 7), (2027, 1))
        self.assertEqual(quarter_of(date(2026, 5, 5)), (2026, 2))

    def test_label(self):
        self.assertEqual(period_label(2026, 3), "FY2026 P03")

    def test_bad_month(self):
        with self.assertRaises(ValueError):
            fiscal_year(date(2026, 1, 1), 13)
        with self.assertRaises(ValueError):
            period_bounds(2026, 13)


if __name__ == "__main__":
    unittest.main()
