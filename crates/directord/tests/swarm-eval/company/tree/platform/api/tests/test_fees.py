#only late_fees
import unittest

from ledgerlite.invoices.fees import GRACE_DAYS, raw_fee
from ledgerlite.money.core import Money

from billing_api.wire import money_out
from tests.helpers import app_with_customer, invoice, line, money, pay


class LateFeeTest(unittest.TestCase):
    def setUp(self):
        self.app, self.customer = app_with_customer()
        # INV-2026-0001: 5,950.00 gross, due 2026-02-14
        invoice(self.app, self.customer, "2026-01-15", lines=[line("Machine", 1, "5000.00")])

    def fee(self, on):
        return self.app.handle({"op": "invoice.late_fee", "number": "INV-2026-0001", "on": on})["late_fee"]

    def test_not_overdue(self):
        self.assertEqual(
            self.fee("2026-02-14"),
            {"invoice": "INV-2026-0001", "on": "2026-02-14", "days_overdue": 0, "fee": money("0.00")},
        )

    def test_after_the_grace_days(self):
        reply = self.fee("2026-03-16")
        self.assertEqual(reply["days_overdue"], 30)
        self.assertGreater(30, GRACE_DAYS)
        self.assertEqual(reply["fee"], money_out(raw_fee(Money(595000, "EUR"), 30)))

    def test_the_fee_is_on_what_is_still_open(self):
        pay(self.app, "P1", "INV-2026-0001", "4950.00", "2026-02-20")
        self.assertEqual(self.fee("2026-03-16")["fee"], money_out(raw_fee(Money(100000, "EUR"), 30)))

    def test_an_unknown_invoice(self):
        reply = self.app.handle({"op": "invoice.late_fee", "number": "INV-2026-0099", "on": "2026-03-16"})
        self.assertEqual(reply["error"]["code"], "not_found")


if __name__ == "__main__":
    unittest.main()
