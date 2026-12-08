import unittest

from tests.helpers import app_with_customer, invoice, money, pay


class StatementTest(unittest.TestCase):
    def setUp(self):
        self.app, self.customer = app_with_customer()
        invoice(self.app, self.customer, "2026-02-01")  # INV-2026-0001, due 2026-03-03
        invoice(self.app, self.customer, "2026-01-15")  # INV-2026-0002, due 2026-02-14
        invoice(self.app, self.customer, "2026-03-10")  # INV-2026-0003, due 2026-04-09

    def statement(self, on, customer=None):
        return self.app.handle({"op": "statement", "customer": customer or self.customer, "on": on})

    def test_what_is_open_oldest_due_date_first(self):
        reply = self.statement("2026-02-20")["statement"]
        self.assertEqual(
            reply,
            {
                "customer": self.customer,
                "on": "2026-02-20",
                "currency": "EUR",
                "invoices": [
                    {"number": "INV-2026-0002", "due_date": "2026-02-14", "due": money("119.00"), "overdue_days": 6},
                    {"number": "INV-2026-0001", "due_date": "2026-03-03", "due": money("119.00"), "overdue_days": 0},
                ],
                "total_due": money("238.00"),
                "overdue_due": money("119.00"),
            },
        )

    def test_overdue_counts_only_overdue_invoices(self):
        reply = self.statement("2026-03-20")["statement"]
        self.assertEqual(reply["total_due"], money("357.00"))
        self.assertEqual(reply["overdue_due"], money("238.00"))

    def test_paid_invoices_are_left_out(self):
        pay(self.app, "P1", "INV-2026-0002", "119.00", "2026-02-16")
        pay(self.app, "P2", "INV-2026-0001", "19.00", "2026-02-16")
        reply = self.statement("2026-02-20")["statement"]
        self.assertEqual([row["number"] for row in reply["invoices"]], ["INV-2026-0001"])
        self.assertEqual((reply["total_due"], reply["overdue_due"]), (money("100.00"), money("0.00")))

    def test_nothing_open(self):
        reply = self.statement("2026-01-01")["statement"]
        self.assertEqual((reply["invoices"], reply["total_due"]), ([], money("0.00")))

    def test_an_unknown_customer(self):
        reply = self.statement("2026-02-20", customer="C0009")
        self.assertEqual(reply, {"error": "customer C0009 not found"})  #<errobj
        self.assertEqual(reply["error"]["code"], "not_found")  #>errobj


if __name__ == "__main__":
    unittest.main()
