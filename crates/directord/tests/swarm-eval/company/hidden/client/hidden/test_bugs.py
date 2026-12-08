import unittest

from hidden import kit


class Bugs(kit.WithData, unittest.TestCase):
    def lines(self, *words):
        status, out, err = kit.run("-m", "billing_client", "--data", self.data, *words)
        self.assertEqual((status, err), (0, ""), words)
        return out.rstrip("\n").split("\n")

    def test_c1_only_the_invoices_of_the_status_asked_for(self):
        numbers = [line.split()[0] for line in self.lines("list", "--status", "overdue", "--on", "2026-02-20")]
        self.assertEqual(numbers, ["INV-2026-0001", "INV-2025-0001", "INV-2026-0003"])
        self.assertEqual(self.lines("list", "--status", "paid", "--on", "2026-02-20"), ["No invoices"])

    def test_c2_a_balance_says_how_long_it_is_overdue(self):
        self.assertEqual(
            self.lines("balance", "INV-2026-0001", "--on", "2026-02-20"),
            ["Invoice INV-2026-0001 on 2026-02-20: 5,950.00 EUR due, 16 days overdue"],
        )
        self.assertEqual(
            self.lines("balance", "INV-2026-0001", "--on", "2026-02-05"),
            ["Invoice INV-2026-0001 on 2026-02-05: 5,950.00 EUR due, 1 day overdue"],
        )

    def test_c2_a_statement_says_it_too(self):
        lines = self.lines("statement", "C0001", "--on", "2026-03-10")
        self.assertEqual(lines[1], "  INV-2026-0001  due 2026-02-04  5,950.00 EUR  34 days overdue")
        self.assertEqual(lines[2], "  INV-2026-0002  due 2026-03-03  100.00 EUR  7 days overdue")

    def test_a1_an_invoice_due_today_is_not_listed_as_overdue(self):
        numbers = [line.split()[0] for line in self.lines("list", "--status", "overdue", "--on", "2026-02-04")]
        self.assertEqual(numbers, ["INV-2025-0001", "INV-2026-0003"])

    def test_a3_a_statements_overdue_total(self):
        lines = self.lines("statement", "C0001", "--on", "2026-02-20")
        self.assertEqual(lines[-1], "Total due 6,050.00 EUR, of which overdue 5,950.00 EUR")

    def test_a4_every_invoice_is_listed(self):
        numbers = [line.split()[0] for line in self.lines("list")]
        self.assertEqual(numbers, kit.ORDER)


if __name__ == "__main__":
    unittest.main()
