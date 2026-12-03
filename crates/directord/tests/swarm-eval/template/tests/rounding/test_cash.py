import unittest

from ledgerlite.rounding import cash_difference, cash_increment, cash_round, cash_total


class CashRoundingTest(unittest.TestCase):
    def test_increments(self):
        self.assertEqual(cash_increment("CHF"), 5)
        self.assertEqual(cash_increment("chf"), 5)
        self.assertEqual(cash_increment("SEK"), 100)
        self.assertEqual(cash_increment("EUR"), 1)

    def test_swiss_francs(self):
        self.assertEqual([cash_round(a, "CHF") for a in (1012, 1013, 1017, 1018)], [1010, 1015, 1015, 1020])

    def test_swedish_kronor(self):
        self.assertEqual([cash_round(a, "SEK") for a in (1049, 1050, 1099)], [1000, 1100, 1100])

    def test_danish_kroner(self):
        self.assertEqual([cash_round(a, "DKK") for a in (1024, 1025, 1074)], [1000, 1050, 1050])

    def test_no_increment(self):
        self.assertEqual(cash_round(1013, "EUR"), 1013)

    def test_refunds(self):
        self.assertEqual(cash_round(-1012, "CHF"), -1010)
        self.assertEqual(cash_round(-1049, "SEK"), -1000)
        self.assertEqual(cash_round(-1051, "SEK"), -1100)

    def test_difference(self):
        self.assertEqual(cash_difference(1012, "CHF"), -2)
        self.assertEqual(cash_difference(1013, "CHF"), 2)

    def test_total_is_rounded_once(self):
        self.assertEqual(cash_total([1001, 1001, 1001], "CHF"), 3005)

    def test_rejects_non_int(self):
        with self.assertRaises(TypeError):
            cash_round(10.12, "CHF")


if __name__ == "__main__":
    unittest.main()
