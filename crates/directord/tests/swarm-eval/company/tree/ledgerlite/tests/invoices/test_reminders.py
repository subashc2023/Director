#only reminders
import unittest

from ledgerlite.invoices.reminders import REMINDER_DAYS, reminder_level


class ReminderLevelTest(unittest.TestCase):
    def test_levels_start_on_their_day(self):
        first, second, third = REMINDER_DAYS
        self.assertEqual(reminder_level(first - 1), 0)
        self.assertEqual(reminder_level(first), 1)
        self.assertEqual(reminder_level(second - 1), 1)
        self.assertEqual(reminder_level(second), 2)
        self.assertEqual(reminder_level(third), 3)
        self.assertEqual(reminder_level(third + 400), 3)

    def test_not_overdue(self):
        self.assertEqual(reminder_level(0), 0)


if __name__ == "__main__":
    unittest.main()
