import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.calendar import ACT_360, ACT_365F, THIRTY_360_US
from ledgerlite.schedules import Accrual, accrued_interest, accruals, month_end_accruals


class AccruedInterestTest(unittest.TestCase):
    def test_act_365_fixed(self):
        self.assertEqual(accrued_interest(1000000, 5, date(2026, 1, 1), date(2026, 7, 1)), 24795)

    def test_act_360(self):
        self.assertEqual(accrued_interest(1000000, 5, date(2026, 1, 15), date(2026, 4, 15), ACT_360), 12500)

    def test_thirty_360(self):
        self.assertEqual(accrued_interest(1000000, 5, date(2026, 1, 31), date(2026, 3, 31), THIRTY_360_US), 8333)

    def test_fractional_rate(self):
        self.assertEqual(accrued_interest(250000, "3.75", date(2026, 3, 1), date(2026, 3, 31), ACT_360), 781)

    def test_periods(self):
        dates = [date(2026, 1, 15), date(2026, 2, 15), date(2026, 3, 15)]
        result = accruals(1000000, 6, dates, ACT_360)
        self.assertEqual(result[0], Accrual(date(2026, 1, 15), date(2026, 2, 15), 31, Decimal(31) / 360, 5167))
        self.assertEqual([a.interest for a in result], [5167, 4667])

    def test_month_ends_add_up(self):
        month_ends = [date(2026, 1, 31), date(2026, 2, 28), date(2026, 3, 31)]
        result = month_end_accruals(1000000, 5, date(2026, 1, 1), month_ends, ACT_365F)
        self.assertEqual(result, [4110, 3835, 4247])
        self.assertEqual(sum(result), accrued_interest(1000000, 5, date(2026, 1, 1), date(2026, 3, 31)))


if __name__ == "__main__":
    unittest.main()
