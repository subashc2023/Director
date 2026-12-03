import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.currency import MissingRate, RateTable
from ledgerlite.currency.convert import convert, convert_at, cross_rate, display_rate, inverse_rate, spread
from ledgerlite.money import Money

PUBLISHED = date(2026, 3, 2)
DAY = date(2026, 3, 4)


def rates():
    table = RateTable()
    table.add("USD", PUBLISHED, "1.2500")
    table.add("GBP", PUBLISHED, "0.8000")
    table.add("JPY", PUBLISHED, "160.00")
    table.add("KWD", PUBLISHED, "0.3300")
    table.add("CHF", PUBLISHED, "0.9500")
    return table


class CrossRateTest(unittest.TestCase):
    def test_same_currency(self):
        self.assertEqual(cross_rate("USD", "usd", DAY, rates()), Decimal(1))

    def test_from_the_base(self):
        self.assertEqual(cross_rate("EUR", "USD", DAY, rates()), Decimal("1.2500"))

    def test_to_the_base(self):
        self.assertEqual(cross_rate("USD", "EUR", DAY, rates()), Decimal("0.8"))

    def test_between_two_quotes(self):
        self.assertEqual(cross_rate("GBP", "USD", DAY, rates()), Decimal("1.5625"))

    def test_missing_rate(self):
        with self.assertRaises(MissingRate):
            cross_rate("EUR", "SEK", DAY, rates())


class ConvertTest(unittest.TestCase):
    def test_same_currency_is_unchanged(self):
        m = Money(1234, "GBP")
        self.assertIs(convert(m, "GBP", DAY, rates()), m)

    def test_euro_to_dollar(self):
        self.assertEqual(convert(Money(10000, "EUR"), "USD", DAY, rates()), Money(12500, "USD"))

    def test_dollar_to_pound(self):
        self.assertEqual(convert(Money(10000, "USD"), "GBP", DAY, rates()), Money(6400, "GBP"))

    def test_rounds_half_even(self):
        self.assertEqual(convert(Money(3333, "GBP"), "USD", DAY, rates()), Money(5208, "USD"))

    def test_euro_to_yen(self):
        self.assertEqual(convert(Money(12345, "EUR"), "JPY", DAY, rates()), Money(19752, "JPY"))

    def test_dinar_to_euro(self):
        self.assertEqual(convert(Money(1000, "KWD"), "EUR", DAY, rates()), Money(303, "EUR"))

    def test_with_shipped_rates(self):
        from ledgerlite.currency import default_rates

        self.assertEqual(convert(Money(100000, "EUR"), "USD", date(2026, 1, 7), default_rates()), Money(108420, "USD"))


class ConvertAtTest(unittest.TestCase):
    def test_explicit_rate(self):
        self.assertEqual(convert_at(Money(10000, "EUR"), "JPY", "161.237"), Money(16124, "JPY"))

    def test_explicit_rate_to_euro(self):
        self.assertEqual(convert_at(Money(1999, "USD"), "EUR", Decimal("0.92")), Money(1839, "EUR"))


class RateHelpersTest(unittest.TestCase):
    def test_inverse(self):
        self.assertEqual(inverse_rate("1.25"), Decimal("0.800000"))
        self.assertEqual(str(inverse_rate("160.25")), "0.006240")

    def test_inverse_places(self):
        self.assertEqual(inverse_rate(3, places=4), Decimal("0.3333"))

    def test_inverse_of_zero(self):
        with self.assertRaises(ValueError):
            inverse_rate("0")

    def test_display_rate(self):
        self.assertEqual(display_rate("1452.3456", 4), Decimal("1452"))
        self.assertEqual(display_rate("0.0062402496", 3), Decimal("0.00624"))

    def test_spread(self):
        self.assertEqual(spread("1.1000", "0.5"), (Decimal("1.094500"), Decimal("1.105500")))


if __name__ == "__main__":
    unittest.main()
