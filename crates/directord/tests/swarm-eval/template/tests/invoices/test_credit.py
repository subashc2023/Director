import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.invoices import CREDIT_NOTE, Discount, Invoice, InvoiceError, Line, credit_note, invoice_totals
from ledgerlite.invoices.credit import balance_after_credits, is_fully_credited
from ledgerlite.money import Money

CREDITED = date(2026, 3, 5)


def eur(cents):
    return Money(cents, "EUR")


def sale(**kwargs):
    lines = kwargs.pop("lines", None) or [Line("Widget", 4, eur(2500)), Line("Manual", 2, eur(1500), "reduced")]
    return Invoice("INV-2026-0042", date(2026, 2, 20), lines, "DE", **kwargs)


class CreditNoteTest(unittest.TestCase):
    def test_full_credit_reverses_the_totals(self):
        totals = invoice_totals(credit_note(sale(), "CN-2026-0007", CREDITED))
        self.assertEqual((totals.net, totals.tax, totals.gross), (eur(-13000), eur(-2110), eur(-15110)))

    def test_refers_to_the_invoice(self):
        note = credit_note(sale(tax_date=date(2026, 2, 18)), "CN-2026-0007", CREDITED)
        self.assertEqual((note.kind, note.reference, note.tax_date), (CREDIT_NOTE, "INV-2026-0042", date(2026, 2, 18)))

    def test_partial_credit(self):
        note = credit_note(sale(), "CN-2026-0008", CREDITED, positions=[0], quantities={0: Decimal(1)})
        self.assertEqual(invoice_totals(note).gross, eur(-2975))

    def test_cannot_credit_more_than_was_invoiced(self):
        with self.assertRaises(InvoiceError):
            credit_note(sale(), "CN-2026-0009", CREDITED, positions=[0], quantities={0: Decimal(5)})

    def test_cannot_credit_a_credit_note(self):
        note = credit_note(sale(), "CN-2026-0007", CREDITED)
        with self.assertRaises(InvoiceError):
            credit_note(note, "CN-2026-0010", CREDITED)

    def test_percent_document_discount_is_reversed(self):
        totals = invoice_totals(credit_note(sale(discount=Discount.percent(10)), "CN-2026-0011", CREDITED))
        self.assertEqual((totals.net, totals.tax, totals.gross), (eur(-11700), eur(-1899), eur(-13599)))

    def test_fixed_line_discount_is_reversed(self):
        lines = [Line("Widget", 4, eur(2500), discount=Discount.fixed(eur(1000)))]
        totals = invoice_totals(credit_note(sale(lines=lines), "CN-2026-0012", CREDITED))
        self.assertEqual(totals.net, eur(-9000))

    def test_fixed_document_discount_is_reversed(self):
        totals = invoice_totals(credit_note(sale(discount=Discount.fixed(eur(1300))), "CN-2026-0013", CREDITED))
        self.assertEqual(totals.gross, eur(-13599))


class BalanceTest(unittest.TestCase):
    def test_after_a_partial_credit(self):
        invoice = sale()
        note = credit_note(invoice, "CN-2026-0008", CREDITED, positions=[0], quantities={0: Decimal(1)})
        self.assertEqual(balance_after_credits(invoice, [note]), eur(12135))

    def test_other_invoices_notes_are_ignored(self):
        invoice = sale()
        other = Invoice("CN-2026-0099", CREDITED, [Line("X", -1, eur(100))], "DE", reference="INV-2026-0001")
        self.assertEqual(balance_after_credits(invoice, [other]), eur(15110))

    def test_fully_credited(self):
        invoice = sale()
        self.assertTrue(is_fully_credited(invoice, [credit_note(invoice, "CN-2026-0007", CREDITED)]))
        self.assertFalse(is_fully_credited(invoice, []))


if __name__ == "__main__":
    unittest.main()
