import os
import unittest

from hidden import kit
from hidden.out import INVOICES, digits, export, rows


class TheInvoicesExport(kit.WithData, unittest.TestCase):
    def table(self):
        status, out, err = export("invoices", "--data", self.data, "--out", "-")
        self.assertEqual((status, err), (0, ""))
        return rows(out, len(INVOICES))

    def test_the_columns(self):
        self.assertEqual(self.table()[0], INVOICES)

    def test_a_row_for_every_invoice_in_the_apis_order(self):
        table = self.table()[1:]
        self.assertEqual([row[0] for row in table], kit.ORDER)
        self.assertEqual([row[1] for row in table], [kit.INVOICES[number][0] for number in kit.ORDER])
        self.assertEqual([row[-1] for row in table], ["EUR"] * 4)

    def test_the_amounts(self):
        first, _, third, _ = self.table()[1:]
        self.assertEqual([digits(field) for field in first[4:7]], ["500000", "95000", "595000"])
        self.assertEqual([digits(field) for field in third[4:7]], ["1000000", "200000", "1200000"])

    def test_into_a_file(self):
        path = os.path.join(self.folder, "invoices.csv")
        status, out, err = export("invoices", "--data", self.data, "--out", path)
        self.assertEqual((status, out, err), (0, "", ""))
        _, printed, _ = export("invoices", "--data", self.data, "--out", "-")
        with open(path, encoding="utf-8", newline="") as handle:
            self.assertEqual(handle.read(), printed)


if __name__ == "__main__":
    unittest.main()
