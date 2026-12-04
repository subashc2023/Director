import unittest

from hidden import kit
from hidden.out import export


class TheFilesFormat(kit.WithData, unittest.TestCase):
    def lines(self, *words):
        status, out, err = export(*words)
        self.assertEqual((status, err), (0, ""))
        return out.split("\n")

    def test_semicolons_between_columns(self):
        lines = self.lines("invoices", "--data", self.data, "--out", "-")
        self.assertEqual(lines[0], "number;customer;issue_date;due_date;net;tax;gross;currency")
        self.assertEqual([len(line.split(";")) for line in lines[:-1]], [8] * 5)

    def test_a_decimal_comma_and_no_thousands_separator(self):
        lines = self.lines("invoices", "--data", self.data, "--out", "-")
        self.assertEqual(lines[1].split(";")[4:7], ["5000,00", "950,00", "5950,00"])
        self.assertEqual(lines[3].split(";")[4:7], ["10000,00", "2000,00", "12000,00"])

    def test_dates_day_first_with_dots(self):
        lines = self.lines("invoices", "--data", self.data, "--out", "-")
        self.assertEqual(lines[1].split(";")[2:4], ["05.01.2026", "04.02.2026"])
        self.assertEqual(lines[3].split(";")[2:4], ["31.12.2025", "31.12.2025"])

    def test_the_reminders_file_is_written_the_same_way(self):
        lines = self.lines("reminders", "--data", self.data, "--on", "2026-12-31", "--out", "-")
        self.assertEqual(lines[0], "invoice;customer;level;days_overdue;open;late_fee;currency")
        self.assertEqual(lines[1].split(";")[:5], ["INV-2025-0001", "C0002", "3", "365", "12000,00"])
        self.assertRegex(lines[1].split(";")[5], r"^\d+,\d\d$")


if __name__ == "__main__":
    unittest.main()
