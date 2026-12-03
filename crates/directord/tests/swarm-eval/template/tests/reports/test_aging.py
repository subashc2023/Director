import unittest
from datetime import date

from ledgerlite.money import Money
from ledgerlite.reports import CURRENT, OpenItem, aged_receivables, bucket_for
from ledgerlite.reports.aging import bucket_labels, check_buckets, oldest_items

from tests.reports.helpers import eur

AS_OF = date(2026, 3, 31)

ITEMS = [
    OpenItem("Alder & Co", "INV-2026-0101", date(2026, 3, 1), date(2026, 3, 31), eur(10000)),
    OpenItem("Alder & Co", "INV-2026-0042", date(2026, 1, 15), date(2026, 2, 14), eur(25000)),
    OpenItem("Birchwood Ltd", "INV-2025-0388", date(2025, 12, 1), date(2025, 12, 31), eur(5000)),
    OpenItem("Birchwood Ltd", "INV-2026-0077", date(2026, 2, 1), date(2026, 3, 1), eur(7500)),
    OpenItem("Cedar Foods", "INV-2025-0301", date(2025, 10, 1), date(2025, 10, 31), eur(12000)),
    OpenItem("Cedar Foods", "INV-2026-0120", date(2026, 4, 2), date(2026, 5, 2), eur(9999)),
]


class BucketTest(unittest.TestCase):
    def test_not_yet_due(self):
        self.assertEqual(bucket_for(0), CURRENT)
        self.assertEqual(bucket_for(-12), CURRENT)

    def test_inside_buckets(self):
        self.assertEqual([bucket_for(d) for d in (15, 45, 75, 120)], ["1-30", "31-60", "61-90", "91+"])

    def test_bucket_boundaries(self):
        self.assertEqual(
            [bucket_for(d) for d in (1, 30, 31, 60, 61, 90, 91)],
            ["1-30", "1-30", "31-60", "31-60", "61-90", "61-90", "91+"],
        )

    def test_labels(self):
        self.assertEqual(bucket_labels(), ["current", "1-30", "31-60", "61-90", "91+"])

    def test_custom_buckets(self):
        buckets = ((1, 14), (15, None))
        self.assertEqual([bucket_for(d, buckets) for d in (10, 20)], ["1-14", "15+"])

    def test_buckets_must_follow_on(self):
        with self.assertRaises(ValueError):
            check_buckets(((1, 30), (40, None)))
        with self.assertRaises(ValueError):
            check_buckets(((1, 30),))


class AgedReceivablesTest(unittest.TestCase):
    def setUp(self):
        self.report = aged_receivables(ITEMS, AS_OF)

    def test_report_buckets(self):
        row = self.report.rows["Birchwood Ltd"]
        self.assertEqual(
            {label: amount.amount for label, amount in row.items()},
            {"current": 0, "1-30": 7500, "31-60": 0, "61-90": 5000, "91+": 0},
        )

    def test_report_total(self):
        self.assertEqual(self.report.total, eur(59500))
        self.assertEqual(self.report.overdue(), eur(49500))

    def test_partner_total(self):
        self.assertEqual(self.report.partner_total("Alder & Co"), eur(35000))

    def test_items_issued_later_are_left_out(self):
        self.assertEqual(self.report.partner_total("Cedar Foods"), eur(12000))

    def test_partners(self):
        self.assertEqual(self.report.partners(), ["Alder & Co", "Birchwood Ltd", "Cedar Foods"])

    def test_one_currency(self):
        item = OpenItem("Dunmore GmbH", "INV-2026-0130", date(2026, 3, 2), date(2026, 4, 1), Money(1000, "USD"))
        with self.assertRaises(ValueError):
            aged_receivables([item], AS_OF)

    def test_oldest_items(self):
        self.assertEqual([i.reference for i in oldest_items(ITEMS, AS_OF, 2)], ["INV-2025-0301", "INV-2025-0388"])


if __name__ == "__main__":
    unittest.main()
