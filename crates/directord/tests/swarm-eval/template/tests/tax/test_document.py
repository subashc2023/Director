import unittest
from decimal import Decimal

from ledgerlite.tax import PER_DOCUMENT, PER_LINE, RateTotal, document_tax, rounding_difference, total_tax

LINES = [(1002, Decimal(19)), (2000, Decimal(7)), (1002, Decimal(19)), (1002, Decimal(19))]


class DocumentTaxTest(unittest.TestCase):
    def test_per_line(self):
        self.assertEqual(
            document_tax(LINES, PER_LINE),
            [RateTotal(Decimal(7), 2000, 140), RateTotal(Decimal(19), 3006, 570)],
        )

    def test_per_document(self):
        self.assertEqual(
            document_tax(LINES, PER_DOCUMENT),
            [RateTotal(Decimal(7), 2000, 140), RateTotal(Decimal(19), 3006, 571)],
        )

    def test_totals(self):
        self.assertEqual(total_tax(LINES), 710)
        self.assertEqual(total_tax(LINES, PER_DOCUMENT), 711)
        self.assertEqual(rounding_difference(LINES), -1)

    def test_equal_rates_written_differently_group_together(self):
        result = document_tax([(1000, Decimal("19")), (1000, Decimal("19.0"))])
        self.assertEqual(len(result), 1)

    def test_unknown_method(self):
        with self.assertRaises(ValueError):
            document_tax(LINES, "page")


if __name__ == "__main__":
    unittest.main()
