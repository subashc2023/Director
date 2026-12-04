import unittest

from tests.helpers import app_with_customer, invoice, money, pay


class RecordTest(unittest.TestCase):
    def setUp(self):
        self.app, self.customer = app_with_customer()
        invoice(self.app, self.customer, "2026-01-15")  # INV-2026-0001, 119.00

    def due(self, on="2026-12-31"):
        return self.app.handle({"op": "invoice.balance", "number": "INV-2026-0001", "on": on})["balance"]["due"]

    def test_a_payment_reduces_what_is_due(self):
        reply = pay(self.app, "P1", "INV-2026-0001", "40.00", "2026-02-01")
        self.assertEqual(
            reply,
            {
                "payment": {
                    "id": "P1",
                    "invoice": "INV-2026-0001",
                    "currency": "EUR",
                    "amount": money("40.00"),
                    "date": "2026-02-01",
                },
                "duplicate": False,
            },
        )
        self.assertEqual(self.due(), money("79.00"))

    def test_the_same_payment_again_changes_nothing(self):
        pay(self.app, "P1", "INV-2026-0001", "40.00", "2026-02-01")
        again = pay(self.app, "P1", "INV-2026-0001", "40.00", "2026-02-01")
        self.assertTrue(again["duplicate"])
        self.assertEqual(self.due(), money("79.00"))

    def test_two_payments_of_the_same_amount_both_count(self):
        pay(self.app, "P1", "INV-2026-0001", "40.00", "2026-02-01")
        second = pay(self.app, "P2", "INV-2026-0001", "40.00", "2026-02-01")
        self.assertEqual(second.get("duplicate"), False)
        self.assertEqual(self.due(), money("39.00"))

    def test_the_same_id_with_other_details(self):
        pay(self.app, "P1", "INV-2026-0001", "40.00", "2026-02-01")
        reply = pay(self.app, "P1", "INV-2026-0001", "45.00", "2026-02-01")
        self.assertEqual(reply, {"error": "payment P1 is already recorded with other details"})  #<errobj
        self.assertEqual(reply["error"]["code"], "conflict")  #>errobj
        self.assertEqual(self.due(), money("79.00"))

    def test_an_amount_of_zero(self):
        reply = pay(self.app, "P1", "INV-2026-0001", "0.00", "2026-02-01")
        self.assertEqual(reply, {"error": "amount must be more than zero"})  #<errobj
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj

    def test_an_unknown_invoice(self):
        reply = pay(self.app, "P1", "INV-2026-0099", "40.00", "2026-02-01")
        self.assertEqual(reply, {"error": "invoice INV-2026-0099 not found"})  #<errobj
        self.assertEqual(reply["error"]["code"], "not_found")  #>errobj
    #if minor

    def test_a_payment_in_another_currency(self):
        reply = pay(self.app, "P1", "INV-2026-0001", "40.00", "2026-02-01", currency="USD")
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj
        self.assertIn("error", reply)  #<errobj
        self.assertEqual(self.due(), money("119.00"))
    #end


if __name__ == "__main__":
    unittest.main()
