import re
import unittest

from hidden import kit, rules

PAGE = "reminders.md"
LINE = re.compile(r"^Level (\d)  \S+  \S+  (\d+) days? overdue  ")


class TheReminderDays(unittest.TestCase):
    def test_the_page_names_the_three_days(self):
        text = kit.page(PAGE)
        for days in rules.REMINDER_DAYS:
            self.assertTrue(kit.names(text, days), days)

    def test_the_levels_its_examples_show(self):
        shown = []
        for _, lines in kit.true_examples(PAGE, "reminders"):
            shown.extend(match.groups() for match in map(LINE.match, lines) if match)
        self.assertTrue(shown, "no example that runs shows a reminder")
        for level, days in shown:
            self.assertEqual(int(level), rules.level(int(days)), days)


if __name__ == "__main__":
    unittest.main()
