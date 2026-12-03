import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.invoices import Discount, Invoice, InvoiceError, Line, amount_due, invoice_totals, line_amounts
from ledgerlite.money import Money
from ledgerlite.tax import PER_DOCUMENT, RateTotal

ISSUED = date(2026, 3, 10)


def eur(cents):
    return Money(cents, "EUR")


def invoice(lines, **kwargs):
    return Invoice("INV-2026-0001", ISSUED, lines, "DE", **kwargs)


class LineAmountsTest(unittest.TestCase):
    def test_quantity_times_price(self):
        self.assertEqual(line_amounts(Line("Widget", 3, eur(1999))), (5997, 0, 5997))

    def test_fractional_quantity_rounds_half_up(self):
        self.assertEqual(line_amounts(Line("Consulting", "2.5", eur(12345))).gross, 30863)

    def test_percent_discount(self):
        self.assertEqual(line_amounts(Line("Widget", 10, eur(1250), discount=Discount.percent(15))), (12500, 1875, 10625))

    def test_fixed_discount(self):
        self.assertEqual(line_amounts(Line("Widget", 2, eur(5000), discount=Discount.fixed(eur(1500)))), (10000, 1500, 8500))

    def test_fixed_discount_never_exceeds_the_line(self):
        self.assertEqual(line_amounts(Line("Sample", 1, eur(1000), discount=Discount.fixed(eur(5000)))).net, 0)


class TotalsTest(unittest.TestCase):
    def test_single_rate(self):
        totals = invoice_totals(invoice([Line("A", 2, eur(10000)), Line("B", 1, eur(4999))]))
        self.assertEqual((totals.net, totals.tax, totals.gross), (eur(24999), eur(4750), eur(29749)))

    def test_two_rates(self):
        totals = invoice_totals(invoice([Line("Book", 3, eur(1990), "reduced"), Line("Pen", 4, eur(250))]))
        self.assertEqual(totals.tax_lines, [RateTotal(Decimal("7"), 5970, 418), RateTotal(Decimal("19"), 1000, 190)])
        self.assertEqual(totals.gross, eur(7578))

    def test_per_document_rounding(self):
        lines = [Line("A", 1, eur(1002)) for _ in range(3)]
        self.assertEqual(invoice_totals(invoice(lines)).tax, eur(570))
        self.assertEqual(invoice_totals(invoice(lines, tax_method=PER_DOCUMENT)).tax, eur(571))

    def test_percent_document_discount(self):
        totals = invoice_totals(invoice([Line("A", 1, eur(20000)), Line("B", 1, eur(10000))], discount=Discount.percent(10)))
        self.assertEqual(totals.document_discount, eur(3000))
        self.assertEqual((totals.net, totals.tax, totals.gross), (eur(27000), eur(5130), eur(32130)))

    def test_fixed_document_discount_is_shared_over_rates(self):
        lines = [Line("Book", 1, eur(6000), "reduced"), Line("Pen", 1, eur(4000))]
        totals = invoice_totals(invoice(lines, discount=Discount.fixed(eur(1000))))
        self.assertEqual(totals.tax_lines, [RateTotal(Decimal("7"), 5400, 378), RateTotal(Decimal("19"), 3600, 684)])
        self.assertEqual(totals.gross, eur(10062))

    def test_tax_date_picks_the_rate(self):
        totals = invoice_totals(invoice([Line("A", 1, eur(10000))], tax_date=date(2020, 8, 1)))
        self.assertEqual(totals.tax, eur(1600))

    def test_amount_due(self):
        due = amount_due(invoice([Line("A", 1, eur(10000))]), [eur(5000)])
        self.assertEqual(due, eur(6900))

    def test_one_currency_only(self):
        with self.assertRaises(InvoiceError):
            invoice([Line("A", 1, eur(100)), Line("B", 1, Money(100, "USD"))])

    def test_needs_a_line(self):
        with self.assertRaises(InvoiceError):
            invoice([])

    def test_fixed_discount_in_another_currency(self):
        with self.assertRaises(InvoiceError):
            Line("A", 1, eur(100), discount=Discount.fixed(Money(10, "USD")))


if __name__ == "__main__":
    unittest.main()
