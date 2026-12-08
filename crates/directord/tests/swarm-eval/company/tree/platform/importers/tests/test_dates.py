import unittest
from datetime import date

from importers.dates import BankDateError, parse_bank_date


class BankDateTest(unittest.TestCase):
    def test_nordbank_is_day_first(self):
        self.assertEqual(parse_bank_date("03.02.2026", "nordbank"), date(2026, 2, 3))
        self.assertEqual(parse_bank_date("14.02.2026", "nordbank"), date(2026, 2, 14))

    def test_pacific_is_month_first(self):
        self.assertEqual(parse_bank_date("02/03/2026", "pacific"), date(2026, 2, 3))
        self.assertEqual(parse_bank_date("2/14/2026", "pacific"), date(2026, 2, 14))

    def test_a_date_that_does_not_exist(self):
        with self.assertRaises(BankDateError):
            parse_bank_date("02/30/2026", "pacific")

    def test_text_that_is_no_date(self):
        for text in ("", "yesterday", "2026-02-03"):
            with self.assertRaises(BankDateError):
                parse_bank_date(text, "pacific")


if __name__ == "__main__":
    unittest.main()
