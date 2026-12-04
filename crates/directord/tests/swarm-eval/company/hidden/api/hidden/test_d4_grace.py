import unittest

from hidden import kit, rules


class TheFreeDays(unittest.TestCase):
    def fee(self, days):
        on = kit.after("INV-2026-0001", days)
        reply = kit.Api().handle({"op": "invoice.late_fee", "number": "INV-2026-0001", "on": on})["late_fee"]
        self.assertEqual(reply["days_overdue"], days)
        return kit.minor(reply["fee"])

    def test_no_fee_up_to_and_including_the_last_free_day(self):
        self.assertEqual(self.fee(1), 0)
        self.assertEqual(self.fee(rules.GRACE_DAYS), 0)

    def test_then_every_day_overdue_counts(self):
        days = rules.GRACE_DAYS + 1
        self.assertEqual(self.fee(days), rules.raw_fee(595000, days))


if __name__ == "__main__":
    unittest.main()
