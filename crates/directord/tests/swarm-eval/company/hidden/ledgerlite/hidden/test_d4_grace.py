import unittest

from ledgerlite.invoices.fees import late_fee

from hidden import rules
from hidden.lib import eur, invoice


class TheFreeDays(unittest.TestCase):
    def test_no_fee_up_to_and_including_the_last_free_day(self):
        document = invoice(500000)
        for days in (1, rules.GRACE_DAYS - 1, rules.GRACE_DAYS):
            self.assertEqual(late_fee(document, eur(500000), days), eur(0), days)

    def test_then_every_day_overdue_counts(self):
        days = rules.GRACE_DAYS + 1
        self.assertEqual(late_fee(invoice(500000), eur(500000), days), eur(rules.raw_fee(500000, days)))


if __name__ == "__main__":
    unittest.main()
