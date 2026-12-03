import unittest
from datetime import date

from ledgerlite.calendar import UnknownRegion, holiday_name, holidays, is_holiday, regions
from ledgerlite.calendar.holidays import years


class HolidaysTest(unittest.TestCase):
    def test_regions(self):
        self.assertEqual(regions(), ["CH", "DE", "FR", "GB", "SE", "US"])

    def test_years(self):
        self.assertEqual(years("FR"), list(range(2024, 2031)))

    def test_england_2026(self):
        days = holidays("GB", 2026)
        self.assertEqual(len(days), 8)
        self.assertEqual(days[0], (date(2026, 1, 1), "New Year's Day"))

    def test_substitute_day(self):
        self.assertEqual(holiday_name(date(2026, 12, 28), "GB"), "Boxing Day")

    def test_easter_based(self):
        self.assertEqual(holiday_name(date(2027, 3, 26), "DE"), "Karfreitag")

    def test_midsummer_eve(self):
        self.assertEqual(holiday_name(date(2026, 6, 19), "SE"), "Midsommarafton")

    def test_lower_case_region(self):
        self.assertTrue(is_holiday(date(2026, 8, 1), "ch"))

    def test_ordinary_day(self):
        self.assertIsNone(holiday_name(date(2026, 3, 10), "FR"))

    def test_unknown_region(self):
        with self.assertRaises(UnknownRegion):
            is_holiday(date(2026, 1, 1), "XX")


if __name__ == "__main__":
    unittest.main()
