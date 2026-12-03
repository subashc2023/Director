import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.tax import EXEMPT, REDUCED, STANDARD, UnknownRate, all_rates, history, jurisdictions, rate_for


class RateForTest(unittest.TestCase):
    def test_current_standard_rate(self):
        self.assertEqual(rate_for("DE", STANDARD, date(2026, 3, 1)), Decimal("19"))

    def test_temporary_cut(self):
        self.assertEqual(rate_for("DE", STANDARD, date(2020, 8, 1)), Decimal("16"))
        self.assertEqual(rate_for("DE", REDUCED, date(2020, 12, 31)), Decimal("5"))

    def test_change_applies_from_its_first_day(self):
        self.assertEqual(rate_for("DE", STANDARD, date(2020, 7, 1)), Decimal("16"))
        self.assertEqual(rate_for("DE", STANDARD, date(2020, 6, 30)), Decimal("19"))

    def test_fractional_rates(self):
        self.assertEqual(rate_for("CH", STANDARD, date(2023, 12, 31)), Decimal("7.7"))
        self.assertEqual(rate_for("FR", "super_reduced", date(2026, 1, 1)), Decimal("2.1"))

    def test_exempt_needs_no_row(self):
        self.assertEqual(rate_for("DE", EXEMPT, date(2026, 3, 1)), Decimal(0))

    def test_before_any_rate(self):
        with self.assertRaises(UnknownRate):
            rate_for("DE", STANDARD, date(2000, 1, 1))

    def test_unknown_jurisdiction(self):
        with self.assertRaises(UnknownRate):
            rate_for("US", STANDARD, date(2026, 1, 1))


class TableTest(unittest.TestCase):
    def test_history(self):
        self.assertEqual([r.rate for r in history("IE", STANDARD)], [Decimal("23"), Decimal("21"), Decimal("23")])

    def test_jurisdictions(self):
        self.assertEqual(jurisdictions()[:4], ["AT", "BE", "CH", "DE"])
        self.assertIn("SE", jurisdictions())

    def test_all_rates_sorted(self):
        rows = all_rates()
        keys = [(r.jurisdiction, r.category, r.valid_from) for r in rows]
        self.assertEqual(keys, sorted(keys))


if __name__ == "__main__":
    unittest.main()
