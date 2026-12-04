import unittest

from hidden import kit, rules


class TheFlatCapOfOlderInvoices(unittest.TestCase):
    def fee(self, number, on="2026-12-31"):
        reply = kit.Api().handle({"op": "invoice.late_fee", "number": number, "on": on})
        return kit.minor(reply["late_fee"]["fee"])

    def test_an_invoice_issued_the_day_before_keeps_the_flat_cap(self):
        self.assertEqual(self.fee("INV-2025-0001"), rules.cents(rules.FLAT_CAP))

    def test_an_invoice_issued_on_the_day_has_the_share(self):
        self.assertEqual(self.fee("INV-2026-0003"), rules.cents(rules.CAP_SHARE * 12000))

    def test_the_free_days_are_the_same_for_both(self):
        self.assertEqual(self.fee("INV-2025-0001", kit.after("INV-2025-0001", rules.GRACE_DAYS)), 0)


if __name__ == "__main__":
    unittest.main()
