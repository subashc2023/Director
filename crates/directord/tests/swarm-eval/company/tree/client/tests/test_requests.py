import unittest
from datetime import date

from billing_client import requests
from billing_client.transport import Local
from tests.helpers import eur, money


class BuildTest(unittest.TestCase):
    def test_an_amount_as_the_api_takes_it(self):
        self.assertEqual(requests.wire(eur("12.50")), money("12.50"))

    def test_create_invoice(self):
        request = requests.create_invoice(
            "C0001", date(2026, 1, 15), "Net 30", [("Widget", 2, eur("50.00")), ("Handbook", 3, eur("10.00"), "reduced")]
        )
        self.assertEqual(
            request,
            {
                "op": "invoice.create",
                "customer": "C0001",
                "issue_date": "2026-01-15",
                "terms": "Net 30",
                "lines": [
                    {"description": "Widget", "quantity": 2, "unit_price": money("50.00")},
                    {"description": "Handbook", "quantity": 3, "unit_price": money("10.00"), "category": "reduced"},
                ],
            },
        )

    def test_list_every_invoice(self):
        self.assertEqual(requests.list_invoices(), {"op": "invoice.list"})
        self.assertEqual(requests.list_invoices(customer="C0001"), {"op": "invoice.list", "customer": "C0001"})

    def test_list_invoices_by_status(self):
        self.assertEqual(
            requests.list_invoices(status="overdue", on=date(2026, 3, 20)),
            {"op": "invoice.list", "status": "overdue", "on": "2026-03-20"},
        )

    def test_record_payment(self):
        self.assertEqual(
            requests.record_payment("P-1", "INV-2026-0001", eur("40.00"), "2026-02-01"),
            {"op": "payment.record", "id": "P-1", "invoice": "INV-2026-0001", "amount": money("40.00"), "date": "2026-02-01"},
        )

    def test_balance_and_statement(self):
        self.assertEqual(
            requests.balance("INV-2026-0001", date(2026, 3, 1)),
            {"op": "invoice.balance", "number": "INV-2026-0001", "on": "2026-03-01"},
        )
        self.assertEqual(requests.statement("C0001", "2026-03-01"), {"op": "statement", "customer": "C0001", "on": "2026-03-01"})
    #if late_fees

    def test_late_fee(self):
        self.assertEqual(
            requests.late_fee("INV-2026-0001", date(2026, 4, 1)),
            {"op": "invoice.late_fee", "number": "INV-2026-0001", "on": "2026-04-01"},
        )
    #end
    #if reminders

    def test_reminders(self):
        self.assertEqual(requests.reminders("2026-04-01"), {"op": "reminders.due", "on": "2026-04-01"})
    #end

    def test_the_api_takes_what_is_built(self):
        api = Local()
        built = [
            requests.create_customer("Nordwind GmbH", "DE", "EUR"),
            requests.create_invoice("C0001", "2026-01-15", "Net 30", [("Widget", 2, eur("50.00"))]),
            requests.record_payment("P-1", "INV-2026-0001", eur("40.00"), "2026-02-01"),
            requests.get_customer("C0001"),
            requests.get_invoice("INV-2026-0001"),
            requests.list_invoices(customer="C0001"),
            requests.balance("INV-2026-0001", "2026-03-01"),
            requests.statement("C0001", "2026-03-01"),
        ]
        for request in built:
            self.assertNotIn("error", api.send(request), request)


if __name__ == "__main__":
    unittest.main()
