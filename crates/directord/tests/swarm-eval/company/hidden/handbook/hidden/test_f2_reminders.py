import unittest

from hidden import kit

PAGE = "reminders.md"


class TheRemindersPage(unittest.TestCase):
    def test_the_page_is_there_and_linked(self):
        self.assertIsNotNone(kit.page(PAGE))
        self.assertTrue(kit.linked(PAGE))

    def test_its_examples_print_what_it_shows(self):
        self.assertTrue(kit.examples(kit.page(PAGE)))
        problems = kit.wrong(PAGE)
        self.assertEqual(problems, [], "\n" + "\n".join(problems))

    def test_an_example_with_a_reminder_due(self):
        found = [lines for _, lines in kit.true_examples(PAGE, "reminders") if lines and lines[0].startswith("Level ")]
        self.assertTrue(found)


if __name__ == "__main__":
    unittest.main()
