import unittest

from ledgerlite.money import Money, MoneyFormatError, format_amount, format_money, parse_money


class FormatTest(unittest.TestCase):
    def test_english(self):
        self.assertEqual(format_money(Money(123456789, "EUR")), "1,234,567.89 EUR")

    def test_styles(self):
        m = Money(123456789, "EUR")
        self.assertEqual(format_money(m, "de"), "1.234.567,89 EUR")
        self.assertEqual(format_money(m, "fr"), "1 234 567,89 EUR")
        self.assertEqual(format_money(m, "ch"), "1'234'567.89 EUR")
        self.assertEqual(format_money(m, "plain"), "1234567.89 EUR")

    def test_negative(self):
        self.assertEqual(format_money(Money(-123450, "USD")), "-1,234.50 USD")

    def test_accounting_negative(self):
        self.assertEqual(format_money(Money(-123450, "USD"), accounting=True), "(1,234.50) USD")

    def test_yen(self):
        self.assertEqual(format_money(Money(1234567, "JPY")), "1,234,567 JPY")

    def test_dinar(self):
        self.assertEqual(format_money(Money(1234567, "KWD")), "1,234.567 KWD")

    def test_small_amounts_keep_leading_zero(self):
        self.assertEqual(format_money(Money(5, "EUR")), "0.05 EUR")
        self.assertEqual(format_amount(Money(-5, "KWD")), "-0.005")

    def test_without_code(self):
        self.assertEqual(format_money(Money(100000, "GBP"), code=False), "1,000.00")

    def test_unknown_style(self):
        with self.assertRaises(ValueError):
            format_money(Money(1, "EUR"), "xx")


class ParseTest(unittest.TestCase):
    def test_amount_and_code(self):
        self.assertEqual(parse_money("1,234.50 EUR"), Money(123450, "EUR"))

    def test_code_first(self):
        self.assertEqual(parse_money("EUR -3.10"), Money(-310, "EUR"))

    def test_parentheses_are_negative(self):
        self.assertEqual(parse_money("(12.00)", currency="USD"), Money(-1200, "USD"))

    def test_german_style(self):
        self.assertEqual(parse_money("1.234,56", "EUR", style="de"), Money(123456, "EUR"))

    def test_french_style(self):
        self.assertEqual(parse_money("1 234,56 EUR", style="fr"), Money(123456, "EUR"))

    def test_yen(self):
        self.assertEqual(parse_money("12", "JPY"), Money(12, "JPY"))

    def test_missing_whole_part(self):
        self.assertEqual(parse_money(".5", "EUR"), Money(50, "EUR"))

    def test_too_many_places(self):
        with self.assertRaises(MoneyFormatError):
            parse_money("1.234 EUR")

    def test_currency_conflict(self):
        with self.assertRaises(MoneyFormatError):
            parse_money("12.00 USD", currency="EUR")

    def test_not_a_number(self):
        with self.assertRaises(MoneyFormatError):
            parse_money("abc EUR")

    def test_no_currency(self):
        with self.assertRaises(MoneyFormatError):
            parse_money("12.00")

    def test_round_trip(self):
        for style in ("en", "de", "fr", "ch", "plain"):
            for m in (Money(-98765432, "EUR"), Money(7, "KWD"), Money(1000000, "JPY")):
                with self.subTest(style=style, money=m):
                    self.assertEqual(parse_money(format_money(m, style), style=style), m)


if __name__ == "__main__":
    unittest.main()
