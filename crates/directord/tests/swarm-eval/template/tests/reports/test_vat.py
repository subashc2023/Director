import unittest
from datetime import date

from ledgerlite.reports import Posting, VatReturn, box_totals, vat_return
from ledgerlite.reports.vat import VatError

from tests.reports.helpers import eur, quarter


class BoxTotalsTest(unittest.TestCase):
    def test_into_a_given_dict(self):
        totals = {6: 100}
        box_totals([Posting("4000", eur(-1000), "S"), Posting("1200", eur(1000))], totals)
        self.assertEqual(totals, {6: 1100})

    def test_sales_and_purchases(self):
        postings = [
            Posting("4000", eur(-100000), "S"),
            Posting("2200", eur(-19000), "SV"),
            Posting("4100", eur(-50000), "ES"),
            Posting("5000", eur(40000), "P"),
            Posting("1400", eur(7600), "PV"),
            Posting("1200", eur(169000)),
        ]
        self.assertEqual(box_totals(postings), {6: 150000, 1: 19000, 8: 50000, 7: 40000, 4: 7600})

    def test_unknown_code(self):
        with self.assertRaises(VatError):
            box_totals([Posting("4000", eur(-100), "Q")])


class VatReturnTest(unittest.TestCase):
    def test_first_quarter_boxes(self):
        vat = vat_return(quarter(), date(2026, 1, 1), date(2026, 3, 31))
        self.assertEqual(
            [vat.box(n).amount for n in range(1, 10)],
            [4087902, 337063, 4424965, 1398133, 3026832, 30594900, 7358600, 6495600, 1774000],
        )

    def test_net_vat_to_pay(self):
        vat = vat_return(quarter(), date(2026, 2, 1), date(2026, 2, 28))
        self.assertEqual(vat.box(5), eur(1250833))


class VatReturnShapeTest(unittest.TestCase):
    def test_refund(self):
        boxes = {n: eur(0) for n in range(1, 10)}
        boxes[5] = eur(-1200)
        self.assertTrue(VatReturn(date(2026, 1, 1), date(2026, 3, 31), "EUR", boxes).is_refund)

    def test_lines(self):
        boxes = {n: eur(n * 100) for n in range(1, 10)}
        lines = VatReturn(date(2026, 1, 1), date(2026, 3, 31), "EUR", boxes).lines()
        self.assertEqual(lines[4], (5, "Net VAT to pay", eur(500)))


if __name__ == "__main__":
    unittest.main()
