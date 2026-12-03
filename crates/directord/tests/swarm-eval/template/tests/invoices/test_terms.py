import unittest
from datetime import date

from ledgerlite.calendar import FOLLOWING, MODIFIED_FOLLOWING
from ledgerlite.invoices import END_OF_MONTH, NET, RECEIPT, Terms, TermsError, due_date, format_terms, parse_terms
from ledgerlite.invoices.terms import days_overdue


class ParseTermsTest(unittest.TestCase):
    def test_net(self):
        self.assertEqual(parse_terms("Net 30"), Terms(NET, 30))
        self.assertEqual(parse_terms("NET30"), Terms(NET, 30))
        self.assertEqual(parse_terms(" net  7 "), Terms(NET, 7))

    def test_end_of_month(self):
        self.assertEqual(parse_terms("EOM+10"), Terms(END_OF_MONTH, 10))
        self.assertEqual(parse_terms("eom 15"), Terms(END_OF_MONTH, 15))
        self.assertEqual(parse_terms("30 days EOM"), Terms(END_OF_MONTH, 30))

    def test_receipt(self):
        self.assertEqual(parse_terms("Due on receipt"), Terms(RECEIPT))
        self.assertEqual(parse_terms("COD"), Terms(RECEIPT))

    def test_unreadable(self):
        with self.assertRaises(TermsError):
            parse_terms("whenever")

    def test_format(self):
        self.assertEqual(format_terms(Terms(NET, 30)), "Net 30")
        self.assertEqual(str(Terms(END_OF_MONTH, 10)), "EOM+10")
        self.assertEqual(format_terms(Terms(RECEIPT)), "Due on receipt")

    def test_rejects_negative_days(self):
        with self.assertRaises(TermsError):
            Terms(NET, -1)


class DueDateTest(unittest.TestCase):
    def test_on_receipt(self):
        self.assertEqual(due_date(date(2026, 3, 10), Terms(RECEIPT)), date(2026, 3, 10))

    def test_net_days(self):
        self.assertEqual(due_date(date(2026, 1, 15), Terms(NET, 30)), date(2026, 2, 14))

    def test_net_days_into_a_leap_day(self):
        self.assertEqual(due_date(date(2028, 2, 15), Terms(NET, 14)), date(2028, 2, 29))

    def test_end_of_month_plus_days(self):
        self.assertEqual(due_date(date(2026, 1, 15), Terms(END_OF_MONTH, 10)), date(2026, 2, 10))

    def test_end_of_month_terms_over_the_year_end(self):
        self.assertEqual(due_date(date(2026, 12, 3), Terms(END_OF_MONTH, 30)), date(2027, 1, 30))

    def test_end_of_month_with_no_days(self):
        self.assertEqual(due_date(date(2026, 2, 10), Terms(END_OF_MONTH, 0)), date(2026, 2, 28))

    def test_moved_to_a_business_day(self):
        terms = Terms(NET, 30, adjust=FOLLOWING, region="DE")
        self.assertEqual(due_date(date(2026, 3, 5), terms), date(2026, 4, 7))

    def test_modified_following_keeps_the_month(self):
        terms = Terms(NET, 29, adjust=MODIFIED_FOLLOWING)
        self.assertEqual(due_date(date(2026, 5, 1), terms), date(2026, 5, 29))

    def test_days_overdue(self):
        self.assertEqual(days_overdue(date(2026, 3, 1), date(2026, 3, 31)), 30)
        self.assertEqual(days_overdue(date(2026, 3, 31), date(2026, 3, 1)), -30)


if __name__ == "__main__":
    unittest.main()
