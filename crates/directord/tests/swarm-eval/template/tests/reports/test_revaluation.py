import unittest
from datetime import date

from ledgerlite.money import Money
from ledgerlite.reports import revaluation_entries, revalue, revalued_amount
from ledgerlite.reports.revaluation import net_difference

from tests.reports.helpers import eur

BALANCES = [
    ("1320", Money(50000, "GBP"), eur(60000)),
    ("1310", Money(110000, "USD"), eur(98000)),
    ("1300", eur(5000), eur(5000)),
]
RATES = {"USD": "1.1000", "GBP": "0.8500"}


class RevaluationTest(unittest.TestCase):
    def test_revalued_amount(self):
        self.assertEqual(revalued_amount(Money(110000, "USD"), "1.1000"), eur(100000))
        self.assertEqual(revalued_amount(Money(1000000, "JPY"), "160.25"), eur(624025))

    def test_rows(self):
        rows = revalue(BALANCES, RATES)
        self.assertEqual([(r.account, r.currency) for r in rows], [("1310", "USD"), ("1320", "GBP")])
        self.assertEqual([r.revalued for r in rows], [eur(100000), eur(58824)])
        self.assertEqual([r.difference for r in rows], [eur(2000), eur(-1176)])

    def test_net_difference(self):
        self.assertEqual(net_difference(revalue(BALANCES, RATES)), eur(824))

    def test_entries(self):
        entries = revaluation_entries(revalue(BALANCES, RATES), date(2026, 3, 31))
        self.assertEqual([(p.account, p.amount) for p in entries[0].postings], [("1310", eur(2000)), ("4910", eur(-2000))])
        self.assertEqual([(p.account, p.amount) for p in entries[1].postings], [("1320", eur(-1176)), ("7010", eur(1176))])
        self.assertEqual(entries[0].reference, "REVAL-1310-USD")

    def test_missing_rate(self):
        with self.assertRaises(KeyError):
            revalue(BALANCES, {"USD": "1.1"})

    def test_bad_rate(self):
        with self.assertRaises(ValueError):
            revalued_amount(Money(100, "USD"), "0")


if __name__ == "__main__":
    unittest.main()
