import unittest

from ledgerlite.invoices.reminders import reminder_level


class ReminderLevels(unittest.TestCase):
    def test_no_reminder_for_an_invoice_that_is_not_overdue(self):
        self.assertEqual(reminder_level(0), 0)

    def test_the_third_level_is_the_last(self):
        self.assertEqual(reminder_level(1000), 3)
        self.assertEqual(reminder_level(100000), 3)

    def test_a_level_never_falls_as_the_days_go_by(self):
        levels = [reminder_level(days) for days in range(0, 400)]
        self.assertEqual(levels, sorted(levels))
        self.assertEqual(sorted(set(levels)), [0, 1, 2, 3])
        self.assertTrue(all(type(level) is int for level in levels))


if __name__ == "__main__":
    unittest.main()
