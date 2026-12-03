import unittest
from datetime import date

from ledgerlite.schedules import Row, principal_parts, straight_line_schedule, total_interest


class PrincipalPartsTest(unittest.TestCase):
    def test_even(self):
        self.assertEqual(principal_parts(900, 3), [300, 300, 300])

    def test_remainder_goes_to_the_first_parts(self):
        self.assertEqual(principal_parts(1001, 3), [334, 334, 333])

    def test_needs_a_period(self):
        with self.assertRaises(ValueError):
            principal_parts(100, 0)


class StraightLineTest(unittest.TestCase):
    def setUp(self):
        self.rows = straight_line_schedule(1200000, 6, 12, date(2026, 1, 15))

    def test_first_row(self):
        self.assertEqual(self.rows[0], Row(1, date(2026, 1, 15), 106000, 6000, 100000, 1100000))

    def test_last_row(self):
        self.assertEqual(self.rows[-1], Row(12, date(2026, 12, 15), 100500, 500, 100000, 0))

    def test_total_interest(self):
        self.assertEqual(total_interest(self.rows), 39000)

    def test_semiannual(self):
        rows = straight_line_schedule(1000000, 5, 4, date(2026, 6, 30), per_year=2)
        self.assertEqual([row.due for row in rows], [date(2026, 6, 30), date(2026, 12, 30), date(2027, 6, 30), date(2027, 12, 30)])
        self.assertEqual([row.interest for row in rows], [25000, 18750, 12500, 6250])


if __name__ == "__main__":
    unittest.main()
