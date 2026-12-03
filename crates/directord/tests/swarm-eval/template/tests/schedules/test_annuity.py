import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.calendar import FOLLOWING
from ledgerlite.schedules import Row, annuity_payment, annuity_schedule, periodic_rate, total_interest, total_paid


class PaymentTest(unittest.TestCase):
    def test_periodic_rate(self):
        self.assertEqual(periodic_rate(6, 12), Decimal("0.005"))

    def test_ten_thousand_over_a_year(self):
        self.assertEqual(annuity_payment(1000000, 6, 12), 86066)

    def test_zero_rate(self):
        self.assertEqual(annuity_payment(1000000, 0, 12), 83333)

    def test_quarterly(self):
        self.assertEqual(annuity_payment(5000000, "4.5", 20, per_year=4), 280577)

    def test_needs_a_period(self):
        with self.assertRaises(ValueError):
            annuity_payment(1000000, 6, 0)


class AnnuityScheduleTest(unittest.TestCase):
    def setUp(self):
        self.rows = annuity_schedule(1000000, 6, 12, date(2026, 1, 15))

    def test_first_row(self):
        self.assertEqual(self.rows[0], Row(1, date(2026, 1, 15), 86066, 5000, 81066, 918934))

    def test_last_row_clears_the_balance(self):
        last = self.rows[-1]
        self.assertEqual((last.period, last.balance), (12, 0))
        self.assertEqual(last.payment, last.principal + last.interest)

    def test_totals(self):
        self.assertEqual(sum(row.principal for row in self.rows), 1000000)
        self.assertEqual(total_paid(self.rows), 1000000 + total_interest(self.rows))

    def test_dates_from_the_31st(self):
        rows = annuity_schedule(1000000, 6, 4, date(2026, 1, 31))
        self.assertEqual([row.due for row in rows], [date(2026, 1, 31), date(2026, 2, 28), date(2026, 3, 31), date(2026, 4, 30)])

    def test_business_day_dates(self):
        rows = annuity_schedule(1000000, 6, 3, date(2026, 4, 3), convention=FOLLOWING, region="DE")
        self.assertEqual([row.due for row in rows], [date(2026, 4, 7), date(2026, 5, 4), date(2026, 6, 3)])


if __name__ == "__main__":
    unittest.main()
