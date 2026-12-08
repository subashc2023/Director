"""The importers' requests, fed to the real api."""

import unittest

from billing_api import App
from importers import bank_csv, invoice_csv
from tests.helpers import money, sample

INVOICES = (
    "customer,currency,issue_date,terms,description,quantity,unit_price,category\n"
    "C0001,EUR,2026-01-15,Net 30,Widget,2,50.00,standard\n"
    "C0001,EUR,2026-01-20,Net 30,Widget,1,50.00,standard\n"
)


class IntoApiTest(unittest.TestCase):
    def setUp(self):
        self.app = App()
        self.app.handle({"op": "customer.create", "name": "Nordwind GmbH", "country": "DE", "currency": "EUR"})
        for request in invoice_csv.to_requests(INVOICES).requests:
            reply = self.app.handle(request)
            self.assertNotIn("error", reply)

    def due(self, number):
        reply = self.app.handle({"op": "invoice.balance", "number": number, "on": "2026-12-31"})
        return reply["balance"]["due"]

    def test_the_api_takes_an_invoice_file(self):
        self.assertEqual(self.due("INV-2026-0001"), money("119.00"))
        self.assertEqual(self.due("INV-2026-0002"), money("59.50"))

    def test_the_api_takes_a_bank_file(self):
        for request in bank_csv.to_requests(sample("pacific.csv"), "pacific").requests:
            self.assertEqual(self.app.handle(request).get("duplicate"), False)
        self.assertEqual(self.due("INV-2026-0001"), money("0.00"))
        self.assertEqual(self.due("INV-2026-0002"), money("0.00"))

    def test_the_same_bank_file_twice_counts_once(self):
        for _ in range(2):
            for request in bank_csv.to_requests(sample("pacific.csv"), "pacific").requests:
                self.assertNotIn("error", self.app.handle(request))
        self.assertEqual(self.due("INV-2026-0002"), money("0.00"))


if __name__ == "__main__":
    unittest.main()
