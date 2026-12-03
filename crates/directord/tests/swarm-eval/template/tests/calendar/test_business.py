import unittest
from datetime import date

from ledgerlite.calendar import (
    FOLLOWING,
    MODIFIED_FOLLOWING,
    MODIFIED_PRECEDING,
    PRECEDING,
    UNADJUSTED,
    add_business_days,
    adjust,
    business_days_between,
    business_days_in_month,
    is_business_day,
    last_business_day,
)

GOOD_FRIDAY = date(2026, 4, 3)
EASTER_MONDAY = date(2026, 4, 6)


class BusinessDayTest(unittest.TestCase):
    def test_weekend(self):
        self.assertFalse(is_business_day(date(2026, 3, 7)))
        self.assertTrue(is_business_day(date(2026, 3, 9)))

    def test_holiday_needs_a_region(self):
        self.assertTrue(is_business_day(GOOD_FRIDAY))
        self.assertFalse(is_business_day(GOOD_FRIDAY, "DE"))

    def test_observed_holiday(self):
        self.assertFalse(is_business_day(date(2026, 7, 3), "US"))


class AdjustTest(unittest.TestCase):
    def test_following(self):
        self.assertEqual(adjust(GOOD_FRIDAY, FOLLOWING, "DE"), date(2026, 4, 7))

    def test_preceding(self):
        self.assertEqual(adjust(EASTER_MONDAY, PRECEDING, "DE"), date(2026, 4, 2))

    def test_modified_following_stays_in_the_month(self):
        self.assertEqual(adjust(date(2026, 5, 30), MODIFIED_FOLLOWING, "DE"), date(2026, 5, 29))
        self.assertEqual(adjust(date(2026, 5, 16), MODIFIED_FOLLOWING, "DE"), date(2026, 5, 18))

    def test_modified_preceding_stays_in_the_month(self):
        self.assertEqual(adjust(date(2026, 8, 1), MODIFIED_PRECEDING), date(2026, 8, 3))

    def test_unadjusted(self):
        self.assertEqual(adjust(GOOD_FRIDAY, UNADJUSTED, "DE"), GOOD_FRIDAY)

    def test_unknown_convention(self):
        with self.assertRaises(ValueError):
            adjust(GOOD_FRIDAY, "nearest")


class CountingTest(unittest.TestCase):
    def test_add_business_days_over_easter(self):
        self.assertEqual(add_business_days(date(2026, 4, 2), 1, "DE"), date(2026, 4, 7))

    def test_subtract_business_days(self):
        self.assertEqual(add_business_days(date(2026, 4, 7), -1, "DE"), date(2026, 4, 2))

    def test_add_a_week(self):
        self.assertEqual(add_business_days(date(2026, 3, 2), 5), date(2026, 3, 9))

    def test_add_nothing(self):
        self.assertEqual(add_business_days(date(2026, 3, 2), 0), date(2026, 3, 2))

    def test_between(self):
        self.assertEqual(business_days_between(date(2026, 3, 2), date(2026, 3, 9)), 5)
        self.assertEqual(business_days_between(date(2026, 3, 30), date(2026, 4, 8), "DE"), 5)
        self.assertEqual(business_days_between(date(2026, 4, 8), date(2026, 3, 30), "DE"), -5)

    def test_in_month(self):
        self.assertEqual(business_days_in_month(2026, 5, "DE"), 18)
        self.assertEqual(business_days_in_month(2026, 5), 21)

    def test_last_business_day(self):
        self.assertEqual(last_business_day(2026, 10, "DE"), date(2026, 10, 30))


if __name__ == "__main__":
    unittest.main()
