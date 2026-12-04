import unittest

from ledgerlite.invoices.fees import late_fee
from ledgerlite.money.core import Money

from hidden.lib import eur, invoice

# (open, days overdue, fee) of the spec's table 43.1, where the fee is under any cap the
# product owner has named and past any free days, on an invoice of 5,000.00.
ROWS = [(100000, 30, 740), (11900, 46, 135), (11540, 303, 862), (10000, 365, 900), (150000, 20, 740)]


class LateFees(unittest.TestCase):
    def test_the_raw_fee(self):
        document = invoice(500000)
        for still_open, days, fee in ROWS:
            self.assertEqual(late_fee(document, eur(still_open), days), eur(fee), (still_open, days))

    def test_the_result_is_money_in_the_invoices_currency(self):
        fee = late_fee(invoice(500000), eur(100000), 30)
        self.assertIsInstance(fee, Money)
        self.assertEqual(fee.currency, "EUR")

    def test_nothing_open_or_not_overdue(self):
        document = invoice(500000)
        self.assertEqual(late_fee(document, eur(0), 30), eur(0))
        self.assertEqual(late_fee(document, eur(100000), 0), eur(0))


if __name__ == "__main__":
    unittest.main()
