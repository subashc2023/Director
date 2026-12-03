import unittest
from datetime import date

from ledgerlite.calendar import MODIFIED_FOLLOWING
from ledgerlite.schedules import months_per_period, payment_dates


class PaymentDatesTest(unittest.TestCase):
    def test_monthly(self):
        self.assertEqual(payment_dates(date(2026, 1, 15), 3), [date(2026, 1, 15), date(2026, 2, 15), date(2026, 3, 15)])

    def test_month_end_start_does_not_drift(self):
        self.assertEqual(
            payment_dates(date(2026, 1, 31), 4),
            [date(2026, 1, 31), date(2026, 2, 28), date(2026, 3, 31), date(2026, 4, 30)],
        )

    def test_quarterly(self):
        self.assertEqual(
            payment_dates(date(2026, 1, 15), 4, months=3),
            [date(2026, 1, 15), date(2026, 4, 15), date(2026, 7, 15), date(2026, 10, 15)],
        )

    def test_adjusted_to_business_days(self):
        self.assertEqual(
            payment_dates(date(2026, 3, 3), 3, convention=MODIFIED_FOLLOWING, region="DE"),
            [date(2026, 3, 3), date(2026, 4, 7), date(2026, 5, 4)],
        )

    def test_none(self):
        self.assertEqual(payment_dates(date(2026, 1, 15), 0), [])

    def test_months_per_period(self):
        self.assertEqual(months_per_period(4), 3)
        with self.assertRaises(ValueError):
            months_per_period(5)


if __name__ == "__main__":
    unittest.main()
