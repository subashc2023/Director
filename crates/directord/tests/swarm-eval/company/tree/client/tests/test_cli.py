import json
import unittest

from tests.helpers import command


def lines(text):
    return text.rstrip("\n").split("\n")


class InvoiceTest(unittest.TestCase):
    def test_an_invoice_line_by_line(self):
        status, out, err = command("invoice", "INV-2026-0002")
        self.assertEqual((status, err), (0, ""))
        self.assertEqual(
            lines(out),
            [
                "Invoice INV-2026-0002 for C0001",
                "Issued 2026-02-01, due 2026-03-03 (Net 30)",
                "  1.5 x Consulting hours at 80.00 EUR = 120.00 EUR",
                "  3 x Handbook at 10.00 EUR = 30.00 EUR",
                "Net 150.00 EUR, tax 24.90 EUR, gross 174.90 EUR",
            ],
        )


class ListTest(unittest.TestCase):
    def test_a_customers_invoices(self):
        status, out, _ = command("list", "--customer", "C0001")
        self.assertEqual(status, 0)
        self.assertEqual(
            lines(out),
            [
                "INV-2026-0001  C0001  issued 2026-01-15  due 2026-02-14  119.00 EUR",
                "INV-2026-0002  C0001  issued 2026-02-01  due 2026-03-03  174.90 EUR",
                "INV-2025-0001  C0001  issued 2025-11-03  due 2025-12-03  5,950.00 EUR",
                "INV-2026-0004  C0001  issued 2026-01-05  due 2026-02-04  5,950.00 EUR",
            ],
        )

    def test_overdue_only(self):
        _, out, _ = command("list", "--status", "overdue", "--on", "2026-02-20")
        self.assertEqual([line.split()[0] for line in lines(out)], ["INV-2025-0001", "INV-2026-0004"])

    def test_nothing_to_list(self):
        _, out, _ = command("list", "--status", "paid", "--on", "2026-01-31")
        self.assertEqual(out, "No invoices\n")


class BalanceTest(unittest.TestCase):
    def test_overdue(self):
        _, out, _ = command("balance", "INV-2026-0002", "--on", "2026-03-20")
        self.assertEqual(out, "Invoice INV-2026-0002 on 2026-03-20: 115.40 EUR due, 17 days overdue\n")

    def test_not_overdue(self):
        _, out, _ = command("balance", "INV-2026-0002", "--on", "2026-03-01")
        self.assertEqual(out, "Invoice INV-2026-0002 on 2026-03-01: 115.40 EUR due, not overdue\n")

    def test_paid(self):
        _, out, _ = command("balance", "INV-2026-0001", "--on", "2026-03-20")
        self.assertEqual(out, "Invoice INV-2026-0001 on 2026-03-20: paid\n")


class StatementTest(unittest.TestCase):
    def test_what_a_customer_owes(self):
        _, out, _ = command("statement", "C0001", "--on", "2026-02-20")
        self.assertEqual(
            lines(out),
            [
                "Statement for C0001 on 2026-02-20",
                "  INV-2025-0001  due 2025-12-03  5,950.00 EUR  79 days overdue",
                "  INV-2026-0004  due 2026-02-04  5,950.00 EUR  16 days overdue",
                "  INV-2026-0002  due 2026-03-03  115.40 EUR",
                "Total due 12,015.40 EUR, of which overdue 11,900.00 EUR",
            ],
        )
#if late_fees


class LateFeeTest(unittest.TestCase):
    def test_not_overdue(self):
        _, out, _ = command("late-fee", "INV-2026-0004", "--on", "2026-02-04")
        self.assertEqual(out, "Late fee on INV-2026-0004 on 2026-02-04: 0.00 EUR (0 days overdue)\n")

    def test_one_day(self):
        _, out, _ = command("late-fee", "INV-2026-0004", "--on", "2026-02-05")
        self.assertEqual(out, "Late fee on INV-2026-0004 on 2026-02-05: 0.00 EUR (1 day overdue)\n")

    def test_capped(self):
        _, out, _ = command("late-fee", "INV-2026-0004", "--on", "2026-12-31")
        self.assertRegex(out, r"^Late fee on INV-2026-0004 on 2026-12-31: [0-9.,]+ EUR \(330 days overdue\)\n$")
#end
#if reminders


class RemindersTest(unittest.TestCase):
    def test_none_due(self):
        _, out, _ = command("reminders", "--on", "2025-12-03")
        self.assertEqual(out, "No reminders due\n")

    def test_one_per_line(self):
        _, out, _ = command("reminders", "--on", "2026-12-31")
        self.assertRegex(
            lines(out)[0],
            r"^Level 3  INV-2025-0001  C0001  393 days overdue  open 5,950\.00 EUR  late fee [0-9.,]+ EUR$",
        )
        self.assertEqual(len(lines(out)), 4)
#end


class RawTest(unittest.TestCase):
    def test_any_request(self):
        status, out, _ = command("raw", '{"op": "customer.get", "id": "C0002"}')
        self.assertEqual(status, 0)
        self.assertEqual(
            json.loads(out), {"customer": {"id": "C0002", "name": "Alpenblick AG", "country": "CH", "currency": "CHF"}}
        )
        self.assertEqual(lines(out)[0], "{")


class ErrorTest(unittest.TestCase):
    def test_an_error_from_the_api(self):
        status, out, err = command("invoice", "INV-2026-0099")
        self.assertEqual((status, out), (1, ""))
        self.assertEqual(err, "error: invoice INV-2026-0099 not found\n")  #<errobj
        self.assertEqual(err, "error[api/not_found]: invoice INV-2026-0099 not found\n")  #>errobj

    def test_a_data_file_that_is_not_there(self):
        status, out, err = command("list", data="no-such-file.json")
        self.assertEqual((status, out), (1, ""))
        self.assertTrue(err.startswith("error: cannot read the data file no-such-file.json"), err)  #<errobj
        self.assertTrue(err.startswith("error[client/invalid]: cannot read the data file no-such-file.json"), err)  #>errobj


if __name__ == "__main__":
    unittest.main()
