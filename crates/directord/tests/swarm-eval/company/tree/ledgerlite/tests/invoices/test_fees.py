#only late_fees
import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.invoices.fees import CAP_FLOOR, CAP_SHARE, FLAT_CAP, GRACE_DAYS, late_fee, raw_fee
from ledgerlite.invoices.model import Invoice, Line
from ledgerlite.invoices.terms import parse_terms
from ledgerlite.invoices.totals import invoice_totals
from ledgerlite.money.core import Money


def invoice(net_minor, issued=date(2026, 3, 2)):
    line = Line("Consulting", 1, Money(net_minor, "EUR"), "exempt")
    return Invoice("INV-%d-0001" % issued.year, issued, [line], "DE", terms=parse_terms("Net 30"))


class RawFeeTest(unittest.TestCase):
    def test_simple_interest_rounded_half_up(self):
        self.assertEqual(raw_fee(Money(100000, "EUR"), 30), Money(740, "EUR"))
        self.assertEqual(raw_fee(Money(250000, "EUR"), 73), Money(4500, "EUR"))

    def test_nothing_open_or_not_overdue(self):
        self.assertEqual(raw_fee(Money(0, "EUR"), 30), Money(0, "EUR"))
        self.assertEqual(raw_fee(Money(-500, "EUR"), 30), Money(0, "EUR"))
        self.assertEqual(raw_fee(Money(100000, "EUR"), 0), Money(0, "EUR"))


class LateFeeTest(unittest.TestCase):
    def test_no_fee_inside_the_grace_days(self):
        self.assertEqual(late_fee(invoice(100000), Money(100000, "EUR"), GRACE_DAYS), Money(0, "EUR"))

    def test_after_the_grace_days_every_day_overdue_counts(self):
        days = GRACE_DAYS + 1
        self.assertEqual(late_fee(invoice(100000), Money(100000, "EUR"), days), raw_fee(Money(100000, "EUR"), days))

    def test_the_cap_is_a_share_of_the_gross(self):
        document = invoice(100000)
        gross = invoice_totals(document).gross
        cap = Money.from_decimal(gross.to_decimal() * CAP_SHARE, "EUR")
        self.assertEqual(late_fee(document, gross, 365), cap)

    def test_the_cap_is_never_under_its_floor(self):
        document = invoice(10000)
        self.assertEqual(late_fee(document, Money(10000, "EUR"), 3650), Money.from_decimal(CAP_FLOOR, "EUR"))

    def test_invoices_issued_before_the_change_keep_the_flat_cap(self):
        document = invoice(1000000, issued=date(@@exception_year@@ - 1, 12, 31))
        self.assertEqual(late_fee(document, Money(1000000, "EUR"), 365), Money.from_decimal(FLAT_CAP, "EUR"))
        self.assertIsInstance(FLAT_CAP, Decimal)


if __name__ == "__main__":
    unittest.main()
