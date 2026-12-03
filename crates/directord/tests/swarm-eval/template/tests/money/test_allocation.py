import unittest

from ledgerlite.money import Money, allocate, allocate_percentages, allocate_units, split_evenly


def amounts(shares):
    return [share.amount for share in shares]


class AllocateTest(unittest.TestCase):
    def test_shares_add_up(self):
        shares = allocate(Money(100000, "EUR"), [3, 2, 1])
        self.assertEqual(sum(amounts(shares)), 100000)

    def test_by_ratio(self):
        self.assertEqual(amounts(allocate(Money(100000, "EUR"), [3, 2, 1])), [50000, 33333, 16667])

    def test_largest_remainders_get_the_leftover(self):
        self.assertEqual(amounts(allocate(Money(1000, "EUR"), [1, 2, 4])), [143, 286, 571])

    def test_equal_ratios_favour_the_first_shares(self):
        self.assertEqual(amounts(allocate(Money(100, "EUR"), [1, 1, 1])), [34, 33, 33])

    def test_negative_amount(self):
        self.assertEqual(amounts(allocate(Money(-1000, "EUR"), [1, 2, 4])), [-143, -286, -571])

    def test_zero_ratio_gets_nothing(self):
        self.assertEqual(amounts(allocate(Money(1000, "EUR"), [0, 1, 3])), [0, 250, 750])

    def test_decimal_ratios(self):
        self.assertEqual(amounts(allocate(Money(999, "EUR"), ["0.5", "0.25", "0.25"])), [499, 250, 250])

    def test_yen(self):
        shares = allocate(Money(1000, "JPY"), [1, 2])
        self.assertEqual(shares, [Money(333, "JPY"), Money(667, "JPY")])

    def test_currency_is_kept(self):
        self.assertTrue(all(share.currency == "CHF" for share in allocate(Money(1001, "CHF"), [2, 5])))

    def test_rejects_no_ratios(self):
        with self.assertRaises(ValueError):
            allocate(Money(100, "EUR"), [])

    def test_rejects_negative_ratio(self):
        with self.assertRaises(ValueError):
            allocate(Money(100, "EUR"), [2, -1])

    def test_rejects_all_zero_ratios(self):
        with self.assertRaises(ValueError):
            allocate(Money(100, "EUR"), [0, 0])

    def test_units(self):
        self.assertEqual(allocate_units(10, [7, 3]), [7, 3])


class SplitEvenlyTest(unittest.TestCase):
    def test_exact(self):
        self.assertEqual(amounts(split_evenly(Money(900, "EUR"), 3)), [300, 300, 300])

    def test_three_ways(self):
        self.assertEqual(amounts(split_evenly(Money(1000, "EUR"), 3)), [334, 333, 333])

    def test_one_part(self):
        self.assertEqual(split_evenly(Money(1234, "USD"), 1), [Money(1234, "USD")])

    def test_rejects_zero_parts(self):
        with self.assertRaises(ValueError):
            split_evenly(Money(100, "EUR"), 0)


class PercentagesTest(unittest.TestCase):
    def test_split(self):
        self.assertEqual(amounts(allocate_percentages(Money(10000, "EUR"), [50, 30, 20])), [5000, 3000, 2000])

    def test_must_add_up_to_100(self):
        with self.assertRaises(ValueError):
            allocate_percentages(Money(10000, "EUR"), [50, 30])


if __name__ == "__main__":
    unittest.main()
