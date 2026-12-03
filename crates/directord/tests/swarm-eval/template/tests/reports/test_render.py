import unittest
from datetime import date

from ledgerlite.money import Money
from ledgerlite.reports import VatReturn, aged_receivables, revalue, trial_balance
from ledgerlite.reports.render import (
    aged_rows,
    amount_text,
    plain_amount,
    render_csv,
    render_table,
    revaluation_rows,
    trial_balance_rows,
    vat_rows,
)

from tests.reports.helpers import chart, eur, small_journal
from tests.reports.test_aging import AS_OF, ITEMS


class TableTest(unittest.TestCase):
    def test_columns_are_padded(self):
        text = render_table(["Name", "Amount"], [["A", "1.00"], ["Longer", "10.00"]])
        self.assertEqual(text, "Name    Amount\n------  ------\nA         1.00\nLonger   10.00\n")

    def test_title(self):
        text = render_table(["A"], [["x"]], title="Report")
        self.assertTrue(text.startswith("Report\n\nA\n-\nx\n"))

    def test_row_length_must_match(self):
        with self.assertRaises(ValueError):
            render_table(["A", "B"], [["x"]])

    def test_csv_quotes(self):
        self.assertEqual(render_csv(["a", "b"], [["x,y", "1"]]), 'a,b\n"x,y",1\n')


class AmountTextTest(unittest.TestCase):
    def test_accounting_negatives(self):
        self.assertEqual(amount_text(eur(-123456), "EUR"), "(1,234.56)")
        self.assertEqual(amount_text(-5, "EUR"), "(0.05)")

    def test_plain(self):
        self.assertEqual(amount_text(123456, "EUR", accounting=False), "1,234.56")
        self.assertEqual(plain_amount(eur(-123450)), "-1234.50")


class ReportRowsTest(unittest.TestCase):
    def test_trial_balance(self):
        headers, rows = trial_balance_rows(trial_balance(small_journal(), chart()))
        self.assertEqual(headers, ["Account", "Name", "Debit", "Credit"])
        self.assertEqual(rows[-1], ["", "Total", "51,756.00", "51,756.00"])

    def test_aged(self):
        headers, rows = aged_rows(aged_receivables(ITEMS, AS_OF))
        self.assertEqual(headers, ["Partner", "current", "1-30", "31-60", "61-90", "91+", "Total"])
        self.assertEqual(rows[-1][0], "Total")
        self.assertEqual(rows[-1][-1], "595.00")

    def test_vat(self):
        boxes = {n: eur(-n) for n in range(1, 10)}
        headers, rows = vat_rows(VatReturn(date(2026, 1, 1), date(2026, 3, 31), "EUR", boxes))
        self.assertEqual(rows[0], ["1", "VAT due on sales", "-0.01"])

    def test_revaluation(self):
        rows = revalue([("1310", Money(110000, "USD"), eur(98000))], {"USD": "1.1"})
        headers, out = revaluation_rows(rows)
        self.assertEqual(out[0], ["1310", "USD", "1,100.00", "980.00", "1,000.00", "20.00"])


if __name__ == "__main__":
    unittest.main()
