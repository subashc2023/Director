import re
import unittest
from datetime import date

from hidden import kit

LINE = re.compile(
    r"^Level (\d)  (INV-\d{4}-\d{4})  (C\d{4})  (\d+) days? overdue  open ([\d,]+\.\d\d) EUR  late fee [\d,]+\.\d\d EUR$"
)


class Reminders(kit.WithData, unittest.TestCase):
    def lines(self, *words):
        status, out, err = kit.run("-m", "billing_client", "--data", self.data, *words)
        self.assertEqual((status, err), (0, ""), words)
        return out.rstrip("\n").split("\n")

    def test_the_request(self):
        from billing_client import requests

        expected = {"op": "reminders.due", "on": "2026-12-31"}
        self.assertEqual(requests.reminders("2026-12-31"), expected)
        self.assertEqual(requests.reminders(date(2026, 12, 31)), expected)

    def test_the_reply(self):
        from billing_client import replies, requests
        from ledgerlite.money.core import Money

        found = replies.parse_reminders(kit.Api().app.handle(requests.reminders("2026-12-31")))
        self.assertEqual(len(found), 4)
        first = found[0]
        self.assertEqual(first._fields, ("invoice", "customer", "level", "days_overdue", "open", "late_fee"))
        self.assertEqual((first.invoice, first.customer, first.level, first.days_overdue), ("INV-2025-0001", "C0002", 3, 365))
        self.assertEqual(first.open, Money(1200000, "EUR"))
        self.assertIsInstance(first.late_fee, Money)

    def test_the_command(self):
        lines = self.lines("reminders", "--on", "2026-12-31")
        found = [LINE.match(line) for line in lines]
        self.assertTrue(all(found), lines)
        self.assertEqual(
            [match.groups() for match in found],
            [
                ("3", "INV-2025-0001", "C0002", "365", "12,000.00"),
                ("3", "INV-2026-0003", "C0002", "364", "12,000.00"),
                ("3", "INV-2026-0001", "C0001", "330", "5,950.00"),
                ("3", "INV-2026-0002", "C0001", "303", "100.00"),
            ],
        )

    def test_none_due(self):
        self.assertEqual(self.lines("reminders", "--on", "2025-12-31"), ["No reminders due"])


if __name__ == "__main__":
    unittest.main()
