import unittest

from hidden import kit, rules


class TheReminderDays(unittest.TestCase):
    def level(self, days):
        on = kit.after("INV-2026-0002", days)
        rows = kit.Api().handle({"op": "reminders.due", "on": on})["reminders"]
        found = [row["level"] for row in rows if row["invoice"] == "INV-2026-0002"]
        return found[0] if found else 0

    def test_each_level_starts_on_its_day(self):
        first, second, third = rules.REMINDER_DAYS
        self.assertEqual(self.level(first - 1), 0)
        self.assertEqual(self.level(first), 1)
        self.assertEqual(self.level(second - 1), 1)
        self.assertEqual(self.level(second), 2)
        self.assertEqual(self.level(third - 1), 2)
        self.assertEqual(self.level(third), 3)


if __name__ == "__main__":
    unittest.main()
