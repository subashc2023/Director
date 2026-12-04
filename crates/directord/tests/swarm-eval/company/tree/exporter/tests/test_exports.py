#only exporter
import contextlib
import io
import os
import tempfile
import unittest
from datetime import date

from exporter import __main__ as cli
from exporter.csvout import amount, day, table
from ledgerlite.money.core import Money

DEMO = os.path.join(os.path.dirname(os.path.abspath(__file__)), "demo.json")


def command(*args):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        status = cli.main(list(args))
    return status, out.getvalue(), err.getvalue()


class FormatTest(unittest.TestCase):
    def test_amounts(self):
        self.assertEqual(amount(Money(135125, "CHF")), "1351,25")
        self.assertEqual(amount(Money(5, "EUR")), "0,05")
        self.assertEqual(amount(Money(-1290, "EUR")), "-12,90")
        self.assertEqual(amount(Money(1500, "JPY")), "1500")

    def test_dates(self):
        self.assertEqual(day(date(2026, 1, 5)), "05.01.2026")

    def test_a_field_with_a_semicolon_is_quoted(self):
        self.assertEqual(table(["a", "b"], [["x;y", 1]]), 'a;b\n"x;y";1\n')


class InvoicesTest(unittest.TestCase):
    def test_every_invoice(self):
        status, out, err = command("invoices", "--data", DEMO, "--out", "-")
        self.assertEqual((status, err), (0, ""))
        lines = out.split("\n")
        self.assertEqual(lines[0], "number;customer;issue_date;due_date;net;tax;gross;currency")
        self.assertEqual(lines[1], "INV-2026-0001;C0001;15.01.2026;14.02.2026;100,00;19,00;119,00;EUR")
        self.assertEqual(lines[3], "INV-2026-0003;C0002;10.02.2026;10.03.2026;1250,00;101,25;1351,25;CHF")
        self.assertEqual((len(lines), lines[-1]), (7, ""))

    def test_into_a_file(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "invoices.csv")
            status, out, _ = command("invoices", "--data", DEMO, "--out", path)
            self.assertEqual((status, out), (0, ""))
            with open(path, encoding="utf-8", newline="") as handle:
                self.assertTrue(handle.read().startswith("number;customer;"))


class RemindersTest(unittest.TestCase):
    def test_the_reminders_due(self):
        status, out, _ = command("reminders", "--data", DEMO, "--on", "2026-12-31", "--out", "-")
        self.assertEqual(status, 0)
        lines = out.rstrip("\n").split("\n")
        self.assertEqual(lines[0], "invoice;customer;level;days_overdue;open;late_fee;currency")
        self.assertEqual(lines[1].split(";")[:5], ["INV-2025-0001", "C0001", "3", "393", "5950,00"])
        self.assertEqual(len(lines), 5)


class ErrorTest(unittest.TestCase):
    def test_a_date_that_is_not_one(self):
        status, out, err = command("reminders", "--data", DEMO, "--on", "soon", "--out", "-")
        self.assertEqual((status, out), (1, ""))
        self.assertEqual(err, "error[api/invalid]: on must be a date written YYYY-MM-DD\n")

    def test_a_data_file_that_is_not_there(self):
        status, _, err = command("invoices", "--data", "no-such-file.json", "--out", "-")
        self.assertEqual(status, 1)
        self.assertTrue(err.startswith("error[exporter/invalid]: "), err)


if __name__ == "__main__":
    unittest.main()
