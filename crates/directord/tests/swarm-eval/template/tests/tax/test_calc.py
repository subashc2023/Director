import unittest
from decimal import Decimal

from ledgerlite.tax import effective_rate, gross_from_net, net_from_gross_target, split_inclusive, tax_exclusive


class ExclusiveTest(unittest.TestCase):
    def test_round_number(self):
        self.assertEqual(tax_exclusive(10000, 19), 1900)

    def test_rounds_half_up(self):
        self.assertEqual(tax_exclusive(1005, 19), 191)
        self.assertEqual(tax_exclusive(1050, Decimal("7.7")), 81)
        self.assertEqual(tax_exclusive(250, 20), 50)

    def test_negative_net(self):
        self.assertEqual(tax_exclusive(-1005, 19), -191)

    def test_gross(self):
        self.assertEqual(gross_from_net(10000, 19), 11900)


class InclusiveTest(unittest.TestCase):
    def test_round_number(self):
        self.assertEqual(split_inclusive(11900, 19), (10000, 1900))

    def test_split(self):
        self.assertEqual(split_inclusive(1000, 19), (840, 160))
        self.assertEqual(split_inclusive(1234, 20), (1028, 206))

    def test_parts_add_up(self):
        for gross in (1, 99, 1001, 123457):
            net, tax = split_inclusive(gross, Decimal("8.1"))
            self.assertEqual(net + tax, gross)

    def test_refund(self):
        self.assertEqual(split_inclusive(-11900, 19), (-10000, -1900))


class HelpersTest(unittest.TestCase):
    def test_effective_rate(self):
        self.assertEqual(effective_rate(10000, 1900), Decimal("19.0000"))
        self.assertEqual(effective_rate(1005, 191), Decimal("19.0050"))

    def test_effective_rate_of_nothing(self):
        with self.assertRaises(ZeroDivisionError):
            effective_rate(0, 0)

    def test_net_for_a_gross_target(self):
        self.assertEqual(net_from_gross_target(11900, 19), 10000)
        self.assertEqual(net_from_gross_target(1000, 19), 840)


if __name__ == "__main__":
    unittest.main()
