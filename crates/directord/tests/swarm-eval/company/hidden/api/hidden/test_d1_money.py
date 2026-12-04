import unittest

from billing_api import App

from hidden import kit
from hidden.kit import m

REQUESTS = [
    {"op": "invoice.get", "number": "INV-2026-0002"},
    {"op": "invoice.list"},
    {"op": "invoice.list", "status": "open", "on": "2026-03-01"},
    {"op": "invoice.balance", "number": "INV-2026-0002", "on": "2026-03-01"},
    {"op": "statement", "customer": "C0001", "on": "2026-03-01"},
    {"op": "payment.record", "id": "P-9002", "invoice": "INV-2026-0002", "amount": m("1.00"), "date": "2026-02-11"},
]


def invoice(unit_price):
    return {
        "op": "invoice.create",
        "customer": "C0001",
        "issue_date": "2026-03-01",
        "terms": "Net 30",
        "lines": [{"description": "Press", "quantity": 1, "unit_price": unit_price}],
    }


class MoneyAsMinorUnits(unittest.TestCase):
    """Amounts as objects, sent to the api exactly so and read exactly so."""

    def setUp(self):
        self.api = App()
        for request in kit.DATA:
            reply = self.api.handle(request)
            self.assertNotIn("error", reply, request)

    def test_an_invoices_amounts(self):
        invoice = self.api.handle({"op": "invoice.get", "number": "INV-2026-0002"})["invoice"]
        self.assertEqual((invoice["net"], invoice["tax"], invoice["gross"]), (m("100.00"), m("19.00"), m("119.00")))
        self.assertEqual(invoice["lines"][0]["unit_price"], m("100.00"))
        self.assertEqual(invoice["lines"][0]["net"], m("100.00"))

    def test_a_lists_amounts(self):
        listed = self.api.handle({"op": "invoice.list", "customer": "C0001"})["invoices"]
        self.assertEqual([item["gross"] for item in listed], [m("5950.00"), m("119.00")])

    def test_a_balances_amounts(self):
        balance = self.api.handle({"op": "invoice.balance", "number": "INV-2026-0002", "on": "2026-03-01"})["balance"]
        self.assertEqual((balance["gross"], balance["paid"], balance["due"]), (m("119.00"), m("19.00"), m("100.00")))

    def test_a_statements_amounts(self):
        statement = self.api.handle({"op": "statement", "customer": "C0001", "on": "2026-03-01"})["statement"]
        self.assertEqual(statement["total_due"], m("6050.00"))
        self.assertEqual(statement["invoices"][0]["due"], m("5950.00"))

    def test_a_payments_amount(self):
        paid = self.api.handle(REQUESTS[-1])
        self.assertEqual(paid["payment"]["amount"], m("1.00"))

    def test_no_reply_holds_a_float(self):
        for request in REQUESTS:
            reply = self.api.handle(request)
            self.assertNotIn("error", reply, request)
            self.assertEqual(list(kit.floats(reply)), [], request)

    def test_a_plain_number_is_refused(self):
        for price in (50.0, 50, "50.00"):
            self.assertIn("error", self.api.handle(invoice(price)), price)
        paid = dict(REQUESTS[-1], amount=1.0)
        self.assertIn("error", self.api.handle(paid))

    def test_an_amount_in_another_currency_is_refused(self):
        self.assertIn("error", self.api.handle(invoice(m("50.00", "USD"))))


if __name__ == "__main__":
    unittest.main()
