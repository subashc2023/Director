import unittest

from hidden import kit

PAGE = "exporting.md"


class TheExportingPage(unittest.TestCase):
    def test_the_page_is_there_and_linked(self):
        self.assertIsNotNone(kit.page(PAGE))
        self.assertTrue(kit.linked(PAGE))

    def test_its_examples_print_what_it_shows(self):
        self.assertTrue(kit.examples(kit.page(PAGE)))
        problems = kit.wrong(PAGE)
        self.assertEqual(problems, [], "\n" + "\n".join(problems))

    def test_an_example_of_the_invoices_export(self):
        found = kit.true_examples(PAGE, "exporter", "invoices")
        self.assertTrue(found and len(found[0][1]) > 1)

    def test_an_example_of_the_reminders_export(self):
        found = kit.true_examples(PAGE, "exporter", "reminders")
        self.assertTrue(found and len(found[0][1]) > 1)


if __name__ == "__main__":
    unittest.main()
