import unittest

from hidden import kit
from hidden.kit import m


class Bugs(unittest.TestCase):
    def setUp(self):
        self.api = kit.Api()

    def numbers(self, **fields):
        return [item["number"] for item in self.api.handle(dict({"op": "invoice.list"}, **fields))["invoices"]]

    def pay(self, payment_id, amount):
        return self.api.handle(
            {"op": "payment.record", "id": payment_id, "invoice": "INV-2026-0001", "amount": m(amount), "date": "2026-02-01"}
        )

    def test_a1_an_invoice_is_overdue_from_the_day_after_it_falls_due(self):
        self.assertNotIn("INV-2026-0001", self.numbers(status="overdue", on="2026-02-04"))
        self.assertIn("INV-2026-0001", self.numbers(status="overdue", on="2026-02-05"))

    def test_a2_two_payments_of_the_same_amount_both_count(self):
        for payment_id in ("P-1", "P-2"):
            reply = self.pay(payment_id, "100.00")
            self.assertIs(reply.get("duplicate"), False, reply)
        balance = self.api.handle({"op": "invoice.balance", "number": "INV-2026-0001", "on": "2026-03-01"})
        self.assertEqual(kit.minor(balance["balance"]["due"]), 575000)

    def test_a2_the_same_payment_again_is_a_duplicate(self):
        self.assertIs(self.pay("P-1", "100.00").get("duplicate"), False)
        self.assertIs(self.pay("P-1", "100.00").get("duplicate"), True)
        balance = self.api.handle({"op": "invoice.balance", "number": "INV-2026-0001", "on": "2026-03-01"})
        self.assertEqual(kit.minor(balance["balance"]["due"]), 585000)

    def test_a2_the_same_id_with_another_amount_is_refused(self):
        self.assertIs(self.pay("P-1", "100.00").get("duplicate"), False)
        self.assertIn("error", self.pay("P-1", "150.00"))

    def test_a3_the_overdue_total_counts_only_overdue_invoices(self):
        statement = self.api.handle({"op": "statement", "customer": "C0001", "on": "2026-02-20"})["statement"]
        self.assertEqual(kit.minor(statement["total_due"]), 605000)
        self.assertEqual(kit.minor(statement["overdue_due"]), 595000)

    def test_a4_numbers_run_across_customers(self):
        self.assertEqual(self.numbers(), kit.ORDER)
        self.assertEqual(self.numbers(customer="C0002"), ["INV-2025-0001", "INV-2026-0003"])

    def test_b9_end_of_month_terms(self):
        reply = self.api.handle(
            {
                "op": "invoice.create",
                "customer": "C0001",
                "issue_date": "2026-01-20",
                "terms": "EOM+10",
                "lines": [{"description": "Press", "quantity": 1, "unit_price": m("10.00")}],
            }
        )
        self.assertEqual(reply["invoice"]["due_date"], "2026-02-10")


if __name__ == "__main__":
    unittest.main()
