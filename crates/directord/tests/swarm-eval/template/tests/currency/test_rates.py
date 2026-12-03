import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.currency import MissingRate, RateTable, default_rates


def weekly_table():
    table = RateTable()
    table.add("USD", date(2026, 3, 2), "1.0800")
    table.add("USD", date(2026, 3, 9), "1.0900")
    table.add("USD", date(2026, 3, 16), "1.0850")
    table.add("JPY", date(2026, 3, 2), "160.00")
    table.add("JPY", date(2026, 3, 9), "162.50")
    return table


class RateLookupTest(unittest.TestCase):
    def test_rate_between_publications(self):
        self.assertEqual(weekly_table().rate_on("USD", date(2026, 3, 11)), Decimal("1.0900"))

    def test_rate_on_publication_day(self):
        self.assertEqual(weekly_table().rate_on("USD", date(2026, 3, 9)), Decimal("1.0900"))

    def test_rate_after_last_publication(self):
        self.assertEqual(weekly_table().rate_on("USD", date(2026, 6, 1)), Decimal("1.0850"))

    def test_effective_date_between_publications(self):
        self.assertEqual(weekly_table().effective_date("JPY", date(2026, 3, 20)), date(2026, 3, 9))

    def test_effective_date_on_publication_day(self):
        self.assertEqual(weekly_table().effective_date("USD", date(2026, 3, 16)), date(2026, 3, 16))

    def test_before_first_publication(self):
        with self.assertRaises(MissingRate):
            weekly_table().rate_on("USD", date(2026, 3, 1))

    def test_base_rate_is_one(self):
        self.assertEqual(weekly_table().rate_on("eur", date(1999, 1, 1)), Decimal(1))

    def test_currency_without_rates(self):
        with self.assertRaises(MissingRate):
            weekly_table().rate_on("CHF", date(2026, 3, 11))

    def test_same_day_replaces(self):
        table = weekly_table()
        table.add("USD", date(2026, 3, 9), "1.1000")
        self.assertEqual(table.rate_on("USD", date(2026, 3, 10)), Decimal("1.1000"))
        self.assertEqual(len(table), 5)

    def test_publications_are_kept_in_order(self):
        table = weekly_table()
        table.add("JPY", date(2026, 2, 23), "159.00")
        self.assertEqual(table.publications("JPY"), [date(2026, 2, 23), date(2026, 3, 2), date(2026, 3, 9)])

    def test_latest(self):
        self.assertEqual(weekly_table().latest("JPY"), (date(2026, 3, 9), Decimal("162.50")))

    def test_rejects_base_currency(self):
        with self.assertRaises(ValueError):
            RateTable().add("EUR", date(2026, 3, 2), "1")

    def test_rejects_non_positive_rate(self):
        with self.assertRaises(ValueError):
            RateTable().add("USD", date(2026, 3, 2), "0")


class DefaultRatesTest(unittest.TestCase):
    def test_currencies(self):
        self.assertEqual(len(default_rates().currencies()), 25)
        self.assertIn("KWD", default_rates().currencies())

    def test_weekly_publications(self):
        publications = default_rates().publications("USD")
        self.assertEqual(len(publications), 52)
        self.assertEqual(publications[0], date(2026, 1, 5))
        self.assertEqual(publications[-1], date(2026, 12, 28))

    def test_rate_mid_week(self):
        self.assertEqual(default_rates().rate_on("JPY", date(2026, 1, 14)), Decimal("161.95"))

    def test_rate_keeps_its_digits(self):
        self.assertEqual(str(default_rates().rate_on("KWD", date(2026, 1, 7))), "0.33312")


if __name__ == "__main__":
    unittest.main()
