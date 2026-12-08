import json
import os
import unittest
from datetime import date

from billing_client import replies, requests
from ledgerlite.money.core import Money

from hidden import kit
from hidden.kit import m


class MoneyAsMinorUnits(unittest.TestCase):
    def test_an_invoices_prices_are_sent_as_objects(self):
        request = requests.create_invoice("C0001", date(2026, 3, 1), "Net 30", [("Press", 1, Money(5000, "EUR"))])
        self.assertEqual(request["lines"][0]["unit_price"], m("50.00"))
        self.assertEqual(list(kit.floats(request, "request")), [])

    def test_a_payments_amount_is_sent_as_an_object(self):
        request = requests.record_payment("P-1", "INV-2026-0001", Money(1900, "EUR"), date(2026, 2, 10))
        self.assertEqual(request["amount"], m("19.00"))

    def test_a_replys_amounts_are_read_from_objects(self):
        balance = replies.parse_balance(
            {
                "balance": {
                    "invoice": "INV-2026-0002",
                    "on": "2026-03-10",
                    "currency": "EUR",
                    "gross": m("119.00"),
                    "paid": m("19.00"),
                    "due": m("100.00"),
                    "overdue_days": 7,
                }
            }
        )
        self.assertEqual((balance.gross, balance.paid, balance.due), (Money(11900, "EUR"), Money(1900, "EUR"), Money(10000, "EUR")))

    def test_the_sample_data_holds_no_float(self):
        with open(os.path.join(kit.PROJECT, "samples", "demo.json"), encoding="utf-8") as handle:
            data = json.load(handle)
        self.assertEqual(list(kit.floats(data, "demo")), [])
        self.assertIn('"minor"', json.dumps(data))


if __name__ == "__main__":
    unittest.main()
