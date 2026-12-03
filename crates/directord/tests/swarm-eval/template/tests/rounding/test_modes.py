import unittest
from decimal import Decimal

from ledgerlite.rounding import (
    AWAY_FROM_ZERO,
    CEILING,
    FLOOR,
    HALF_DOWN,
    HALF_EVEN,
    HALF_UP,
    TOWARD_ZERO,
    RoundingError,
    from_minor,
    parse_mode,
    round_decimal,
    round_minor,
    round_significant,
    round_to_increment,
    to_minor,
)


class RoundDecimalTest(unittest.TestCase):
    def test_half_even_is_the_default(self):
        self.assertEqual(round_decimal("2.345"), Decimal("2.34"))
        self.assertEqual(round_decimal("2.355"), Decimal("2.36"))

    def test_half_up(self):
        self.assertEqual(round_decimal("2.345", 2, HALF_UP), Decimal("2.35"))
        self.assertEqual(round_decimal("-2.345", 2, HALF_UP), Decimal("-2.35"))

    def test_half_down(self):
        self.assertEqual(round_decimal("2.345", 2, HALF_DOWN), Decimal("2.34"))
        self.assertEqual(round_decimal("2.3451", 2, HALF_DOWN), Decimal("2.35"))

    def test_ceiling(self):
        self.assertEqual(round_decimal("2.341", 2, CEILING), Decimal("2.35"))
        self.assertEqual(round_decimal("-2.349", 2, CEILING), Decimal("-2.34"))

    def test_floor_on_positive_values(self):
        self.assertEqual(round_decimal("2.349", 2, FLOOR), Decimal("2.34"))

    def test_floor_on_negative_values(self):
        self.assertEqual(round_decimal("-2.341", 2, FLOOR), Decimal("-2.35"))

    def test_toward_zero(self):
        self.assertEqual(round_decimal("2.349", 2, TOWARD_ZERO), Decimal("2.34"))
        self.assertEqual(round_decimal("-2.349", 2, TOWARD_ZERO), Decimal("-2.34"))

    def test_away_from_zero(self):
        self.assertEqual(round_decimal("2.341", 2, AWAY_FROM_ZERO), Decimal("2.35"))
        self.assertEqual(round_decimal("-2.341", 2, AWAY_FROM_ZERO), Decimal("-2.35"))

    def test_no_places(self):
        self.assertEqual(round_decimal("2.5", 0), Decimal("2"))
        self.assertEqual(round_decimal("2.5", 0, HALF_UP), Decimal("3"))

    def test_floats_have_no_binary_noise(self):
        self.assertEqual(round_decimal(2.675, 2, HALF_UP), Decimal("2.68"))

    def test_ints(self):
        self.assertEqual(round_decimal(7, 2), Decimal("7.00"))

    def test_not_a_number(self):
        with self.assertRaises(RoundingError):
            round_decimal("seven")


class ParseModeTest(unittest.TestCase):
    def test_aliases(self):
        self.assertEqual(parse_mode("bankers"), HALF_EVEN)
        self.assertEqual(parse_mode("ROUND_HALF_UP"), HALF_UP)
        self.assertEqual(parse_mode("Half-Up"), HALF_UP)
        self.assertEqual(parse_mode("truncate"), TOWARD_ZERO)
        self.assertEqual(parse_mode("ceil"), CEILING)

    def test_unknown(self):
        with self.assertRaises(RoundingError):
            parse_mode("sideways")


class IncrementTest(unittest.TestCase):
    def test_five_cents(self):
        self.assertEqual(round_to_increment("1.12", "0.05"), Decimal("1.10"))
        self.assertEqual(round_to_increment("1.13", "0.05"), Decimal("1.15"))
        self.assertEqual(round_to_increment("1.125", "0.05"), Decimal("1.15"))

    def test_quarters(self):
        self.assertEqual(round_to_increment("7.3", "0.25"), Decimal("7.25"))
        self.assertEqual(round_to_increment("7.375", "0.25"), Decimal("7.50"))

    def test_with_mode(self):
        self.assertEqual(round_to_increment("1.125", "0.05", HALF_EVEN), Decimal("1.10"))
        self.assertEqual(round_to_increment("1.11", "0.05", CEILING), Decimal("1.15"))

    def test_rejects_zero_increment(self):
        with self.assertRaises(RoundingError):
            round_to_increment("1", "0")


class SignificantTest(unittest.TestCase):
    def test_large(self):
        self.assertEqual(round_significant("1234.5678", 6), Decimal("1234.57"))

    def test_small(self):
        self.assertEqual(round_significant("0.000123456", 3), Decimal("0.000123"))

    def test_carry(self):
        self.assertEqual(str(round_significant("9.996", 3)), "10.00")

    def test_zero(self):
        self.assertEqual(round_significant("0", 3), Decimal(0))

    def test_needs_a_digit(self):
        with self.assertRaises(RoundingError):
            round_significant("1", 0)


class MinorUnitsTest(unittest.TestCase):
    def test_to_minor(self):
        self.assertEqual(to_minor("12.345", 2), 1234)
        self.assertEqual(to_minor("12.345", 2, HALF_UP), 1235)
        self.assertEqual(to_minor("1234.5", 0), 1234)
        self.assertEqual(to_minor("0.0005", 3, HALF_UP), 1)

    def test_from_minor(self):
        self.assertEqual(from_minor(1234, 2), Decimal("12.34"))
        self.assertEqual(str(from_minor(5, 3)), "0.005")

    def test_round_minor(self):
        self.assertEqual(round_minor("12.5"), 13)
        self.assertEqual(round_minor("-12.5"), -13)
        self.assertEqual(round_minor("12.5", HALF_EVEN), 12)


if __name__ == "__main__":
    unittest.main()
