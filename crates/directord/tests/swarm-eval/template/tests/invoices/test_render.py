import unittest
from datetime import date

from ledgerlite.invoices import NET, Discount, Invoice, Line, Terms, credit_note
from ledgerlite.invoices.render import WIDTH, render_invoice, render_text
from ledgerlite.money import Money


def eur(cents):
    return Money(cents, "EUR")


def sale():
    lines = [Line("Widget", 4, eur(2500), discount=Discount.percent(10)), Line("Manual", 2, eur(1500), "reduced")]
    return Invoice("INV-2026-0042", date(2026, 2, 20), lines, "DE", terms=Terms(NET, 30))


class RenderTest(unittest.TestCase):
    def test_header(self):
        lines = render_invoice(sale())
        self.assertEqual(lines[0], "INVOICE" + "INV-2026-0042".rjust(WIDTH - 7))
        self.assertEqual(lines[2], "Terms" + "Net 30".rjust(WIDTH - 5))
        self.assertEqual(lines[3], "Due" + "2026-03-22".rjust(WIDTH - 3))

    def test_every_line_has_the_same_width(self):
        self.assertTrue(all(len(line) == WIDTH for line in render_invoice(sale()) if line.strip("-")))

    def test_amounts(self):
        lines = render_invoice(sale())
        self.assertIn("  discount" + "-10.00".rjust(WIDTH - 10), lines)
        self.assertEqual(lines[-1], "Total EUR" + "139.20".rjust(WIDTH - 9))

    def test_credit_note(self):
        text = render_text(credit_note(sale(), "CN-2026-0003", date(2026, 3, 1)))
        self.assertTrue(text.startswith("CREDIT NOTE"))
        self.assertIn("Refers to" + "INV-2026-0042".rjust(WIDTH - 9), text)
        self.assertTrue(text.endswith("-139.20\n"))


if __name__ == "__main__":
    unittest.main()
