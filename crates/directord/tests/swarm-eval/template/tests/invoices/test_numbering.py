import unittest

from ledgerlite.invoices import format_number, next_number, parse_number
from ledgerlite.invoices.numbering import NumberError, gaps


class NumberingTest(unittest.TestCase):
    def test_format(self):
        self.assertEqual(format_number("inv", 2026, 42), "INV-2026-0042")
        self.assertEqual(format_number("CN", 2026, 7, width=6), "CN-2026-000007")

    def test_starts_at_one(self):
        with self.assertRaises(NumberError):
            format_number("INV", 2026, 0)

    def test_parse(self):
        self.assertEqual(parse_number("INV-2026-0042"), ("INV", 2026, 42))
        self.assertEqual(parse_number(" cn-2025-12345 "), ("CN", 2025, 12345))

    def test_parse_rejects(self):
        with self.assertRaises(NumberError):
            parse_number("2026/42")

    def test_next(self):
        issued = ["INV-2026-0001", "INV-2026-0007", "INV-2025-0099", "CN-2026-0003", "junk"]
        self.assertEqual(next_number(issued, "INV", 2026), "INV-2026-0008")
        self.assertEqual(next_number(issued, "CN", 2026), "CN-2026-0004")
        self.assertEqual(next_number([], "INV", 2027), "INV-2027-0001")

    def test_gaps(self):
        self.assertEqual(gaps(["INV-2026-0001", "INV-2026-0004"], "INV", 2026), [2, 3])
        self.assertEqual(gaps([], "INV", 2026), [])


if __name__ == "__main__":
    unittest.main()
