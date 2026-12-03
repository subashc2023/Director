import unittest
from datetime import date

from ledgerlite.calendar import add_months, add_years, days_in_month, end_of_month, is_end_of_month, is_leap, months_between
from ledgerlite.calendar.months import month_range


class AddMonthsTest(unittest.TestCase):
    def test_same_day_next_month(self):
        self.assertEqual(add_months(date(2026, 1, 15), 1), date(2026, 2, 15))

    def test_across_the_year_end(self):
        self.assertEqual(add_months(date(2026, 11, 15), 3), date(2027, 2, 15))

    def test_backwards(self):
        self.assertEqual(add_months(date(2026, 3, 15), -4), date(2025, 11, 15))

    def test_day_is_cut_to_a_shorter_month(self):
        self.assertEqual(add_months(date(2026, 1, 31), 1), date(2026, 2, 28))
        self.assertEqual(add_months(date(2024, 1, 31), 1), date(2024, 2, 29))

    def test_day_is_kept_without_the_end_of_month_rule(self):
        self.assertEqual(add_months(date(2026, 2, 28), 1), date(2026, 3, 28))

    def test_end_of_month_rule_from_february(self):
        self.assertEqual(add_months(date(2026, 2, 28), 1, eom=True), date(2026, 3, 31))

    def test_end_of_month_rule_from_april(self):
        self.assertEqual(add_months(date(2026, 4, 30), 1, eom=True), date(2026, 5, 31))

    def test_end_of_month_rule_from_the_31st(self):
        self.assertEqual(add_months(date(2026, 1, 31), 3, eom=True), date(2026, 4, 30))

    def test_end_of_month_rule_leaves_other_days(self):
        self.assertEqual(add_months(date(2026, 2, 27), 1, eom=True), date(2026, 3, 27))

    def test_add_years_from_a_leap_day(self):
        self.assertEqual(add_years(date(2024, 2, 29), 1), date(2025, 2, 28))
        self.assertEqual(add_years(date(2024, 2, 29), 4), date(2028, 2, 29))


class MonthHelpersTest(unittest.TestCase):
    def test_leap_years(self):
        self.assertTrue(is_leap(2024))
        self.assertFalse(is_leap(2100))
        self.assertTrue(is_leap(2000))

    def test_days_in_month(self):
        self.assertEqual(days_in_month(2024, 2), 29)
        self.assertEqual(days_in_month(2026, 2), 28)
        self.assertEqual(days_in_month(2026, 4), 30)

    def test_end_of_month(self):
        self.assertEqual(end_of_month(date(2026, 2, 10)), date(2026, 2, 28))
        self.assertTrue(is_end_of_month(date(2026, 4, 30)))
        self.assertFalse(is_end_of_month(date(2026, 3, 30)))

    def test_months_between(self):
        self.assertEqual(months_between(date(2026, 1, 15), date(2026, 3, 14)), 1)
        self.assertEqual(months_between(date(2026, 1, 15), date(2026, 3, 15)), 2)
        self.assertEqual(months_between(date(2026, 3, 15), date(2026, 1, 15)), -2)

    def test_month_range(self):
        self.assertEqual(month_range(2028, 2), (date(2028, 2, 1), date(2028, 2, 29)))


if __name__ == "__main__":
    unittest.main()
