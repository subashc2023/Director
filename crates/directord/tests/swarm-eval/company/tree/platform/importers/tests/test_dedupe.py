import unittest
from datetime import date

from importers.bank_csv import Entry
from importers.dedupe import dedupe
from ledgerlite.money.core import Money


def entry(row, reference, day=14, minor=5950):
    return Entry(row, date(2026, 2, day), Money(minor, "EUR"), reference, "Nordwind GmbH")


class DedupeTest(unittest.TestCase):
    def test_the_same_line_twice(self):
        kept, dropped = dedupe([entry(1, "INV-2026-0002"), entry(2, "INV-2026-0002")])
        self.assertEqual(([e.row for e in kept], [e.row for e in dropped]), ([1], [2]))

    def test_case_and_spacing_do_not_matter(self):
        kept, dropped = dedupe([entry(1, "INV-2026-0002 Teilzahlung"), entry(2, "inv-2026-0002   teilzahlung ")])
        self.assertEqual(([e.row for e in kept], [e.row for e in dropped]), ([1], [2]))

    def test_another_day_or_amount_is_another_payment(self):
        entries = [entry(1, "INV-2026-0002"), entry(2, "INV-2026-0002", day=15), entry(3, "INV-2026-0002", minor=6000)]
        kept, dropped = dedupe(entries)
        self.assertEqual((len(kept), dropped), (3, []))


if __name__ == "__main__":
    unittest.main()
