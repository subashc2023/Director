import unittest
from datetime import date, datetime

from ledgerlite.calendar import DateError, format_iso, format_long, parse_date, parse_dates, to_date


class ParseDateTest(unittest.TestCase):
    def test_iso(self):
        self.assertEqual(parse_date("2026-03-07"), date(2026, 3, 7))

    def test_dotted(self):
        self.assertEqual(parse_date("07.03.2026"), date(2026, 3, 7))

    def test_slashes_are_day_first(self):
        self.assertEqual(parse_date("07/03/2026"), date(2026, 3, 7))

    def test_compact(self):
        self.assertEqual(parse_date("20260307"), date(2026, 3, 7))

    def test_month_names(self):
        self.assertEqual(parse_date("07 Mar 2026"), date(2026, 3, 7))
        self.assertEqual(parse_date("07 March 2026"), date(2026, 3, 7))

    def test_surrounding_space(self):
        self.assertEqual(parse_date("  2026-03-07 "), date(2026, 3, 7))

    def test_unpadded_iso_date(self):
        self.assertEqual(parse_date("2026-3-7"), date(2026, 3, 7))

    def test_dates_pass_through(self):
        self.assertEqual(parse_date(date(2026, 3, 7)), date(2026, 3, 7))
        self.assertEqual(parse_date(datetime(2026, 3, 7, 14, 30)), date(2026, 3, 7))

    def test_not_a_date(self):
        with self.assertRaises(DateError):
            parse_date("next tuesday")

    def test_impossible_date(self):
        with self.assertRaises(DateError):
            parse_date("2026-02-30")

    def test_several(self):
        self.assertEqual(parse_dates(["2026-01-01", "02.01.2026"]), [date(2026, 1, 1), date(2026, 1, 2)])


class FormatTest(unittest.TestCase):
    def test_iso(self):
        self.assertEqual(format_iso(date(2026, 3, 7)), "2026-03-07")

    def test_long(self):
        self.assertEqual(format_long(date(2026, 3, 7)), "7 March 2026")

    def test_none(self):
        self.assertIsNone(to_date(None))
        self.assertEqual(to_date("2026-12-31"), date(2026, 12, 31))


if __name__ == "__main__":
    unittest.main()
