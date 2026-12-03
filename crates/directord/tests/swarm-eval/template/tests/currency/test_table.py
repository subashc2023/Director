import unittest

from ledgerlite.currency import UnknownCurrency, by_number, codes, exponent, get, is_known, with_exponent


class TableTest(unittest.TestCase):
    def test_euro(self):
        euro = get("EUR")
        self.assertEqual((euro.code, euro.number, euro.exponent, euro.name), ("EUR", 978, 2, "Euro"))

    def test_lower_case_code(self):
        self.assertEqual(get("chf").code, "CHF")

    def test_exponents(self):
        self.assertEqual(exponent("JPY"), 0)
        self.assertEqual(exponent("KWD"), 3)
        self.assertEqual(exponent("CLF"), 4)
        self.assertEqual(exponent("GBP"), 2)

    def test_unknown(self):
        with self.assertRaises(UnknownCurrency) as caught:
            get("XYZ")
        self.assertEqual(str(caught.exception), "unknown currency: 'XYZ'")

    def test_by_number(self):
        self.assertEqual(by_number(36).code, "AUD")
        self.assertEqual(by_number("036").code, "AUD")
        self.assertEqual(by_number(392).code, "JPY")

    def test_is_known(self):
        self.assertTrue(is_known("usd"))
        self.assertFalse(is_known("ABC"))

    def test_codes_are_sorted(self):
        all_codes = codes()
        self.assertEqual(all_codes, sorted(all_codes))
        self.assertIn("ZAR", all_codes)

    def test_three_place_currencies(self):
        self.assertEqual(with_exponent(3), ["BHD", "IQD", "JOD", "KWD", "LYD", "OMR", "TND"])

    def test_zero_place_currencies(self):
        zero = with_exponent(0)
        for code in ("JPY", "KRW", "ISK", "CLP", "VND"):
            self.assertIn(code, zero)


if __name__ == "__main__":
    unittest.main()
