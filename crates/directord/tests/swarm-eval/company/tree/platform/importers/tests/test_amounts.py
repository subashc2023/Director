import unittest

from importers.amounts import AmountError, parse_amount, wire
from ledgerlite.money.core import Money


class ParseTest(unittest.TestCase):
    def test_plain_amounts(self):
        self.assertEqual(parse_amount("119.00", "EUR"), Money(11900, "EUR"))
        self.assertEqual(parse_amount(" 59,50 ", "EUR", "de"), Money(5950, "EUR"))
        self.assertEqual(parse_amount("12", "EUR"), Money(1200, "EUR"))
        self.assertEqual(parse_amount("1500", "JPY"), Money(1500, "JPY"))

    def test_thousands_separators(self):
        self.assertEqual(parse_amount("1,234.56", "EUR"), Money(123456, "EUR"))
        self.assertEqual(parse_amount("1.234,56", "EUR", "de"), Money(123456, "EUR"))
        self.assertEqual(parse_amount("12.345.678,90", "EUR", "de"), Money(1234567890, "EUR"))

    def test_negative_amounts(self):
        self.assertEqual(parse_amount("-12.90", "EUR"), Money(-1290, "EUR"))
        self.assertEqual(parse_amount("(8.00)", "EUR"), Money(-800, "EUR"))
        self.assertEqual(parse_amount("-12,90", "EUR", "de"), Money(-1290, "EUR"))

    def test_text_that_is_no_amount(self):
        for text in ("", "twelve", "12.5.0x", "--3"):
            with self.assertRaises(AmountError):
                parse_amount(text, "EUR")

    def test_more_decimals_than_the_currency_has(self):
        with self.assertRaises(AmountError):
            parse_amount("12.345", "EUR")
        with self.assertRaises(AmountError):
            parse_amount("12.5", "JPY")

    def test_an_unknown_currency(self):
        with self.assertRaises(AmountError):
            parse_amount("12.00", "XQX")


class WireTest(unittest.TestCase):
    def test_an_amount_as_the_api_takes_it(self):
        self.assertEqual(wire(Money(11900, "EUR")), 119.0)  #<minor
        self.assertEqual(wire(Money(11900, "EUR")), {"minor": 11900, "currency": "EUR"})  #>minor


if __name__ == "__main__":
    unittest.main()
