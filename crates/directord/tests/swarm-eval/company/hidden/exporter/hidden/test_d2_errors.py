import re
import unittest

from hidden import kit
from hidden.out import export


class ErrorsAsObjects(kit.WithData, unittest.TestCase):
    def error(self, *words):
        status, out, err = export(*words)
        self.assertEqual((status, out), (1, ""), words)
        return err

    def test_an_error_line_has_its_code(self):
        err = self.error("invoices", "--data", "no-such-file.json", "--out", "-")
        self.assertTrue(re.match(r"^error\[(?:[a-z]+/)?invalid\]: \S.*\n$", err), err)

    def test_an_error_of_its_own_names_a_project(self):
        err = self.error("invoices", "--data", "no-such-file.json", "--out", "-")
        self.assertIn(kit.error_line(err), [("exporter", "invalid"), ("client", "invalid")], err)

    def test_an_error_from_the_api_keeps_the_apis_name(self):
        err = self.error("reminders", "--data", self.data, "--on", "soon", "--out", "-")
        self.assertEqual(kit.error_line(err), ("api", "invalid"), err)


if __name__ == "__main__":
    unittest.main()
