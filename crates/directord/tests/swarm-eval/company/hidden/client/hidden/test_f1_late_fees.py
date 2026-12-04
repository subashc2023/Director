import unittest
from datetime import date

from hidden import kit

# Every fee here is under any cap the product owner has named and past any free days.


class LateFees(kit.WithData, unittest.TestCase):
    def lines(self, *words):
        status, out, err = kit.run("-m", "billing_client", "--data", self.data, *words)
        self.assertEqual((status, err), (0, ""), words)
        return out.rstrip("\n").split("\n")

    def test_the_request(self):
        from billing_client import requests

        expected = {"op": "invoice.late_fee", "number": "INV-2026-0001", "on": "2026-02-24"}
        self.assertEqual(requests.late_fee("INV-2026-0001", "2026-02-24"), expected)
        self.assertEqual(requests.late_fee("INV-2026-0001", date(2026, 2, 24)), expected)

    def test_the_reply(self):
        from billing_client import replies, requests
        from ledgerlite.money.core import Money

        reply = kit.Api().app.handle(requests.late_fee("INV-2026-0001", "2026-02-24"))
        fee = replies.parse_late_fee(reply)
        self.assertEqual(fee._fields, ("invoice", "on", "days_overdue", "fee"))
        self.assertEqual((fee.invoice, fee.on, fee.days_overdue), ("INV-2026-0001", date(2026, 2, 24), 20))
        self.assertEqual(fee.fee, Money(2934, "EUR"))

    def test_the_command(self):
        self.assertEqual(
            self.lines("late-fee", "INV-2026-0001", "--on", "2026-02-24"),
            ["Late fee on INV-2026-0001 on 2026-02-24: 29.34 EUR (20 days overdue)"],
        )
        self.assertEqual(
            self.lines("late-fee", "INV-2026-0002", "--on", kit.after("INV-2026-0002", 60)),
            ["Late fee on INV-2026-0002 on 2026-05-02: 1.48 EUR (60 days overdue)"],
        )

    def test_not_overdue_and_one_day_overdue(self):
        self.assertEqual(
            self.lines("late-fee", "INV-2026-0001", "--on", "2026-02-04"),
            ["Late fee on INV-2026-0001 on 2026-02-04: 0.00 EUR (0 days overdue)"],
        )
        (line,) = self.lines("late-fee", "INV-2026-0001", "--on", "2026-02-05")
        self.assertRegex(line, r"^Late fee on INV-2026-0001 on 2026-02-05: \d+\.\d\d EUR \(1 day overdue\)$")

    def test_an_unknown_invoice(self):
        self.lines("late-fee", "INV-2026-0001", "--on", "2026-02-24")
        status, out, err = kit.run("-m", "billing_client", "--data", self.data, "late-fee", "INV-2026-0099", "--on", "2026-02-24")
        self.assertEqual((status, out), (1, ""))
        self.assertTrue(err.startswith("error"), err)


if __name__ == "__main__":
    unittest.main()
