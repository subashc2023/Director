import unittest

from ledgerlite.invoices.reminders import reminder_level

from hidden import rules


class TheReminderDays(unittest.TestCase):
    def test_each_level_starts_on_its_day(self):
        for level, days in enumerate(rules.REMINDER_DAYS, start=1):
            self.assertEqual(reminder_level(days - 1), level - 1, days)
            self.assertEqual(reminder_level(days), level, days)


if __name__ == "__main__":
    unittest.main()
