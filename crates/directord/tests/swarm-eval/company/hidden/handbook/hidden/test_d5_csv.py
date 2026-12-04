import re
import unittest

from hidden import kit

PAGE = "exporting.md"


class TheFilesFormat(unittest.TestCase):
    def test_the_page_says_how_the_files_are_written(self):
        text = kit.prose(kit.page(PAGE)).lower()
        self.assertIn("semicolon", text)
        self.assertIn("comma", text)

    def test_the_file_its_example_shows(self):
        found = kit.true_examples(PAGE, "exporter", "invoices")
        self.assertTrue(found)
        lines = found[0][1]
        self.assertEqual(lines[0], "number;customer;issue_date;due_date;net;tax;gross;currency")
        fields = lines[1].split(";")
        self.assertEqual(len(fields), 8)
        self.assertRegex(fields[2], r"^\d\d\.\d\d\.\d{4}$")
        self.assertRegex(fields[6], r"^\d+,\d\d$")


if __name__ == "__main__":
    unittest.main()
