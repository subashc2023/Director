import unittest
from datetime import date

from ledgerlite.invoices.fees import late_fee

from hidden import rules
from hidden.lib import eur, invoice

BEFORE = date(rules.EXCEPTION_YEAR - 1, 12, 31)
ON = date(rules.EXCEPTION_YEAR, 1, 1)


class TheFlatCapOfOlderInvoices(unittest.TestCase):
    def test_an_invoice_issued_the_day_before_keeps_the_flat_cap(self):
        flat = eur(rules.cents(rules.FLAT_CAP))
        self.assertEqual(late_fee(invoice(1200000, BEFORE), eur(1200000), 365), flat)
        self.assertEqual(late_fee(invoice(11900, BEFORE), eur(11900), 36500), flat)

    def test_an_invoice_issued_on_the_day_has_the_share(self):
        expected = rules.cents(rules.CAP_SHARE * 12000)
        self.assertEqual(late_fee(invoice(1200000, ON), eur(1200000), 365), eur(expected))

    def test_the_free_days_are_the_same_for_both(self):
        self.assertEqual(late_fee(invoice(1200000, BEFORE), eur(1200000), rules.GRACE_DAYS), eur(0))
        days = rules.GRACE_DAYS + 1
        self.assertEqual(late_fee(invoice(1200000, BEFORE), eur(100000), days), eur(rules.raw_fee(100000, days)))


if __name__ == "__main__":
    unittest.main()
