import unittest
from decimal import Decimal

from ledgerlite.rounding import HALF_EVEN, HALF_UP, PER_DOCUMENT, PER_LINE, RoundingPolicy, line_versus_document


class PolicyTest(unittest.TestCase):
    def test_round(self):
        self.assertEqual(RoundingPolicy("bankers", 2).round("2.345"), Decimal("2.34"))

    def test_per_line_total(self):
        self.assertEqual(RoundingPolicy(HALF_EVEN, 2, PER_LINE).total(["0.005"] * 3), Decimal("0.00"))

    def test_per_document_total(self):
        self.assertEqual(RoundingPolicy(HALF_EVEN, 2, PER_DOCUMENT).total(["0.005"] * 3), Decimal("0.02"))

    def test_line_versus_document(self):
        per_line, per_document, difference = line_versus_document(["1.005", "2.005", "3.005"], 2, HALF_UP)
        self.assertEqual((per_line, per_document, difference), (Decimal("6.03"), Decimal("6.02"), Decimal("0.01")))

    def test_unknown_scope(self):
        with self.assertRaises(ValueError):
            RoundingPolicy(HALF_UP, 2, "page")

    def test_equality_and_repr(self):
        self.assertEqual(RoundingPolicy("round-half-up", 2), RoundingPolicy(HALF_UP, 2))
        self.assertEqual(repr(RoundingPolicy()), "RoundingPolicy('half_even', 2, 'line')")


if __name__ == "__main__":
    unittest.main()
