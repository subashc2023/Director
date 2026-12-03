import unittest
from datetime import date

from ledgerlite.reports import Entry, Journal, Posting, trial_balance
from ledgerlite.reports.trial_balance import closing_balances

from tests.reports.helpers import chart, eur, quarter, small_journal


class TrialBalanceTest(unittest.TestCase):
    def test_small(self):
        tb = trial_balance(small_journal(), chart())
        self.assertTrue(tb.is_balanced)
        self.assertEqual(tb.total_debit, eur(5175600))
        self.assertEqual([row.code for row in tb.rows][:4], ["1200", "1300", "1400", "2000"])

    def test_columns(self):
        tb = trial_balance(small_journal(), chart())
        self.assertEqual(tb.row("1300").debit, eur(4977000))
        self.assertEqual(tb.row("2200").credit, eur(19000))
        self.assertEqual(tb.row("2200").debit, eur(0))

    def test_as_of(self):
        tb = trial_balance(small_journal(), chart(), as_of=date(2026, 1, 10))
        self.assertEqual(len(tb.rows), 5)
        self.assertIsNone(tb.row("6100"))

    def test_zero_balances(self):
        journal = Journal([Entry(date(2026, 1, 2), [Posting("1300", eur(100)), Posting("1340", eur(-100))])])
        journal.add(Entry(date(2026, 1, 3), [Posting("1340", eur(100)), Posting("1300", eur(-100))]))
        self.assertEqual(trial_balance(journal, chart()).rows, [])
        self.assertEqual(len(trial_balance(journal, chart(), include_zero=True).rows), len(chart()))

    def test_unknown_account(self):
        journal = Journal([Entry(date(2026, 1, 2), [Posting("1300", eur(100)), Posting("9999", eur(-100))])])
        with self.assertRaises(KeyError):
            trial_balance(journal, chart())

    def test_quarter(self):
        tb = trial_balance(quarter(), chart(), as_of=date(2026, 3, 31))
        self.assertTrue(tb.is_balanced)
        self.assertEqual(tb.total_debit, eur(55044081))
        self.assertEqual(tb.row("1300").debit, eur(24356107))
        self.assertEqual(tb.row("2200").credit, eur(4424965))

    def test_january(self):
        tb = trial_balance(quarter(), chart(), as_of=date(2026, 1, 31))
        self.assertEqual(tb.row("1200").debit, eur(8002312))

    def test_closing_balances(self):
        balances = closing_balances(trial_balance(small_journal(), chart()))
        self.assertEqual(balances["4000"], eur(-100000))


if __name__ == "__main__":
    unittest.main()
