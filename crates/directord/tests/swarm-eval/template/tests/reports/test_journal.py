import io
import unittest
from datetime import date

from ledgerlite.money import Money
from ledgerlite.reports import Entry, Journal, Posting, UnbalancedEntry, read_journal

from tests.reports.helpers import eur, quarter, small_journal


class EntryTest(unittest.TestCase):
    def test_balanced(self):
        entry = Entry(date(2026, 1, 2), [Posting("1300", eur(100)), Posting("3000", eur(-100))])
        self.assertEqual(entry.sums(), {"EUR": 0})

    def test_unbalanced(self):
        with self.assertRaises(UnbalancedEntry) as caught:
            Entry(date(2026, 1, 2), [Posting("1300", eur(100)), Posting("3000", eur(-90))], "X-1")
        self.assertEqual(str(caught.exception), "entry 'X-1' is off by 0.10 EUR")

    def test_balanced_per_currency(self):
        with self.assertRaises(UnbalancedEntry):
            Entry(date(2026, 1, 2), [Posting("1300", eur(100)), Posting("1310", Money(-100, "USD"))])

    def test_needs_two_postings(self):
        with self.assertRaises(UnbalancedEntry):
            Entry(date(2026, 1, 2), [Posting("1300", eur(0))])

    def test_posting_needs_money(self):
        with self.assertRaises(TypeError):
            Posting("1300", 100)


class JournalTest(unittest.TestCase):
    def test_entries_between(self):
        journal = small_journal()
        self.assertEqual(len(journal.entries_between(date(2026, 1, 10), date(2026, 1, 20))), 3)
        self.assertEqual(len(journal.entries_between(end=date(2026, 1, 9))), 1)

    def test_balance(self):
        self.assertEqual(small_journal().balance("1300"), eur(4977000))
        self.assertEqual(small_journal().balance("1300", end=date(2026, 1, 2)), eur(5000000))

    def test_read_csv(self):
        text = (
            "date,reference,account,debit,credit,currency,tax_code,partner\n"
            "2026-02-01,R1,1300,10.50,,EUR,,\n"
            "2026-02-01,R1,4900,,10.50,EUR,,\n"
            "2026-02-02,R2,1310,5,,USD,,\n"
            "2026-02-02,R2,4900,,5,USD,,\n"
        )
        journal = read_journal(io.StringIO(text))
        self.assertEqual(len(journal), 2)
        self.assertEqual(journal.entries[1].postings[0].amount, Money(500, "USD"))

    def test_fixture(self):
        journal = quarter()
        self.assertEqual(len(journal), 182)
        self.assertEqual(journal.partners()[:3], ["Alder & Co", "Birchwood Ltd", "Cedar Foods"])

    def test_add_checks_type(self):
        with self.assertRaises(TypeError):
            Journal().add("entry")


if __name__ == "__main__":
    unittest.main()
