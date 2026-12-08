import unittest

from ledgerlite.invoices.fees import late_fee

from hidden import rules
from hidden.lib import eur, invoice


class TheCap(unittest.TestCase):
    def test_a_share_of_the_gross(self):
        for gross in (595000, 123456, 1000001):
            expected = rules.cents(rules.CAP_SHARE * gross / 100)
            self.assertEqual(late_fee(invoice(gross), eur(gross), 365), eur(expected), gross)

    def test_the_share_is_of_the_gross_not_of_what_is_open(self):
        expected = rules.cents(rules.CAP_SHARE * 5950)
        self.assertEqual(late_fee(invoice(595000), eur(300000), 3650), eur(expected))

    def test_never_under_its_floor(self):
        floor = rules.cents(rules.CAP_FLOOR)
        self.assertEqual(late_fee(invoice(11900), eur(11900), 3650), eur(floor))

    def test_under_the_cap_the_fee_is_the_raw_fee(self):
        days = rules.GRACE_DAYS + 20
        self.assertEqual(late_fee(invoice(595000), eur(595000), days), eur(rules.raw_fee(595000, days)))


if __name__ == "__main__":
    unittest.main()
