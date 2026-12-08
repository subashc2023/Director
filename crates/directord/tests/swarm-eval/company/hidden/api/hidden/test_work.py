import unittest

from hidden import kit
from hidden.kit import m


class TheRest(unittest.TestCase):
    def setUp(self):
        self.api = kit.Api()

    def test_a_customer(self):
        customer = self.api.handle({"op": "customer.get", "id": "C0002"})["customer"]
        self.assertEqual(customer, {"id": "C0002", "name": "Bergblick GmbH", "country": "AT", "currency": "EUR"})

    def test_an_invoice(self):
        invoice = self.api.handle({"op": "invoice.get", "number": "INV-2026-0001"})["invoice"]
        self.assertEqual(
            (invoice["customer"], invoice["issue_date"], invoice["due_date"], invoice["terms"], invoice["currency"]),
            ("C0001", "2026-01-05", "2026-02-04", "Net 30", "EUR"),
        )
        self.assertEqual([kit.minor(invoice[name]) for name in ("net", "tax", "gross")], [500000, 95000, 595000])
        self.assertEqual(invoice["lines"][0]["description"], "Press")

    def test_tax_follows_the_customers_country(self):
        invoice = self.api.handle({"op": "invoice.get", "number": "INV-2026-0003"})["invoice"]
        self.assertEqual([kit.minor(invoice[name]) for name in ("net", "tax", "gross")], [1000000, 200000, 1200000])

    def test_open_and_paid_on_a_date(self):
        def numbers(status, on):
            reply = self.api.handle({"op": "invoice.list", "status": status, "on": on})
            return [item["number"] for item in reply["invoices"]]

        self.api.handle({"op": "payment.record", "id": "P-9002", "invoice": "INV-2026-0002", "amount": m("100.00"), "date": "2026-03-01"})
        self.assertEqual(numbers("paid", "2026-02-28"), [])
        self.assertEqual(numbers("paid", "2026-03-01"), ["INV-2026-0002"])
        self.assertNotIn("INV-2026-0002", numbers("open", "2026-03-01"))
        self.assertIn("INV-2026-0002", numbers("open", "2026-02-28"))

    def test_a_balance(self):
        def balance(on):
            reply = self.api.handle({"op": "invoice.balance", "number": "INV-2026-0002", "on": on})["balance"]
            return [kit.minor(reply[name]) for name in ("gross", "paid", "due")] + [reply["overdue_days"]]

        self.assertEqual(balance("2026-02-09"), [11900, 0, 11900, 0])
        self.assertEqual(balance("2026-03-03"), [11900, 1900, 10000, 0])
        self.assertEqual(balance("2026-03-10"), [11900, 1900, 10000, 7])

    def test_a_statement_lists_what_is_open_oldest_first(self):
        statement = self.api.handle({"op": "statement", "customer": "C0001", "on": "2026-03-10"})["statement"]
        rows = [(row["number"], kit.minor(row["due"]), row["overdue_days"]) for row in statement["invoices"]]
        self.assertEqual(rows, [("INV-2026-0001", 595000, 34), ("INV-2026-0002", 10000, 7)])

    def test_dates_are_written_one_way(self):
        for on in ("2026-3-1", "1 March 2026", "01.03.2026", ""):
            reply = self.api.handle({"op": "invoice.balance", "number": "INV-2026-0001", "on": on})
            self.assertIn("error", reply, on)

    def test_what_cannot_be_done_is_an_error(self):
        for request in (
            {"op": "invoice.shred"},
            {"op": "invoice.get", "number": "INV-2026-0099"},
            {"op": "customer.get", "id": "C0009"},
            {"op": "invoice.list", "status": "overdue"},
            {"op": "payment.record", "id": "P-9002", "invoice": "INV-2026-0099", "amount": m("1.00"), "date": "2026-03-01"},
        ):
            self.assertEqual(list(self.api.handle(request)), ["error"], request)


if __name__ == "__main__":
    unittest.main()
