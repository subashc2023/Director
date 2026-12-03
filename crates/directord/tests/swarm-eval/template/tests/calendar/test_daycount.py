import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.calendar import (
    ACT_360,
    ACT_365F,
    ACT_ACT_ISDA,
    THIRTY_360_US,
    THIRTY_E_360,
    THIRTY_E_360_ISDA,
    DayCountError,
    day_count,
    year_fraction,
)
from ledgerlite.calendar.daycount import convention


class ActualTest(unittest.TestCase):
    def test_act_360(self):
        self.assertEqual(day_count(date(2026, 1, 15), date(2026, 4, 15), ACT_360), 90)
        self.assertEqual(year_fraction(date(2026, 1, 15), date(2026, 4, 15), ACT_360), Decimal("0.25"))

    def test_act_365_fixed(self):
        self.assertEqual(year_fraction(date(2026, 1, 1), date(2026, 7, 1), ACT_365F), Decimal(181) / 365)

    def test_act_act_isda_across_years(self):
        self.assertEqual(
            year_fraction(date(2025, 11, 1), date(2026, 2, 1), ACT_ACT_ISDA),
            Decimal(61) / 365 + Decimal(31) / 365,
        )

    def test_act_act_isda_into_a_leap_year(self):
        self.assertEqual(
            year_fraction(date(2023, 12, 1), date(2024, 3, 1), ACT_ACT_ISDA),
            Decimal(31) / 365 + Decimal(60) / 366,
        )

    def test_same_day(self):
        self.assertEqual(year_fraction(date(2026, 1, 1), date(2026, 1, 1), ACT_ACT_ISDA), Decimal(0))


class ThirtyTest(unittest.TestCase):
    def test_us_from_the_31st(self):
        self.assertEqual(day_count(date(2026, 1, 31), date(2026, 3, 31), THIRTY_360_US), 60)

    def test_us_end_on_the_31st(self):
        self.assertEqual(day_count(date(2026, 1, 15), date(2026, 3, 31), THIRTY_360_US), 76)

    def test_us_mid_month(self):
        self.assertEqual(day_count(date(2026, 3, 30), date(2026, 4, 15), THIRTY_360_US), 15)
        self.assertEqual(year_fraction(date(2026, 1, 31), date(2026, 3, 31), THIRTY_360_US), Decimal(60) / 360)

    def test_eurobond(self):
        self.assertEqual(day_count(date(2026, 1, 15), date(2026, 3, 31), THIRTY_E_360), 75)

    def test_isda_february(self):
        self.assertEqual(day_count(date(2026, 2, 28), date(2026, 8, 31), THIRTY_E_360_ISDA), 180)

    def test_isda_february_at_maturity(self):
        start, end = date(2026, 8, 31), date(2027, 2, 28)
        self.assertEqual(day_count(start, end, THIRTY_E_360_ISDA, maturity=end), 178)
        self.assertEqual(day_count(start, end, THIRTY_E_360_ISDA), 180)


class ConventionTest(unittest.TestCase):
    def test_aliases(self):
        self.assertEqual(convention("Bond basis"), THIRTY_360_US)
        self.assertEqual(convention("act/365"), ACT_365F)
        self.assertEqual(convention("30e/360"), THIRTY_E_360)

    def test_unknown(self):
        with self.assertRaises(DayCountError):
            convention("ACT/366")

    def test_reversed_dates_are_negative(self):
        self.assertEqual(day_count(date(2026, 4, 15), date(2026, 1, 15), ACT_360), -90)


if __name__ == "__main__":
    unittest.main()
