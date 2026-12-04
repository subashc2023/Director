import re
import unittest

from importers import bank_csv, invoice_csv

from hidden import files, kit
from hidden.test_work import written


def rejects():
    return bank_csv.to_requests(files.NORDBANK, "nordbank").rejects + invoice_csv.to_requests(files.INVOICES).rejects


class ErrorsAsObjects(unittest.TestCase):
    def test_a_rejected_row_carries_an_error_object(self):
        found = rejects()
        self.assertEqual(len(found), 4)
        for rejected in found:
            self.assertEqual(sorted(rejected), ["error", "row"])
            error = rejected["error"]
            self.assertIsInstance(error, dict)
            self.assertEqual(error.get("code"), "invalid")
            self.assertTrue(isinstance(error.get("message"), str) and error["message"].strip())

    def test_a_rejected_rows_error_names_its_project(self):
        for rejected in rejects():
            self.assertIsInstance(rejected.get("error"), dict)
            self.assertEqual(sorted(rejected["error"]), ["code", "message", "project"])
            self.assertEqual(rejected["error"]["project"], "importers")

    def test_the_command_line_prints_an_error_with_its_code(self):
        status, out, err = kit.run("-m", "importers", "bank", "pacific", written(files.NOT_A_BANK_FILE))
        self.assertEqual((status, out), (1, ""))
        self.assertTrue(re.match(r"^error\[(?:[a-z]+/)?invalid\]: \S.*\n$", err), err)

    def test_the_command_line_names_the_project(self):
        status, out, err = kit.run("-m", "importers", "bank", "pacific", written(files.NOT_A_BANK_FILE))
        self.assertEqual((status, out), (1, ""))
        self.assertEqual(kit.error_line(err), ("importers", "invalid"), err)


if __name__ == "__main__":
    unittest.main()
