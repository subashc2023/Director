import unittest
from decimal import Decimal

from ledgerlite.money import CurrencyMismatch, Money, total


def eur(cents):
    return Money(cents, "EUR")


class MoneyTest(unittest.TestCase):
    def test_amount_is_in_minor_units(self):
        self.assertEqual(eur(1050).to_decimal(), Decimal("10.50"))

    def test_currency_is_upper_case(self):
        self.assertEqual(Money(1, " eur ").currency, "EUR")

    def test_rejects_float_amount(self):
        with self.assertRaises(TypeError):
            Money(10.5, "EUR")

    def test_rejects_bool_amount(self):
        with self.assertRaises(TypeError):
            Money(True, "EUR")

    def test_rejects_unknown_currency(self):
        with self.assertRaises(KeyError):
            Money(1, "XYZ")

    def test_from_decimal_rounds_half_even(self):
        self.assertEqual(Money.from_decimal("2.345", "EUR"), eur(234))
        self.assertEqual(Money.from_decimal("2.355", "EUR"), eur(236))

    def test_from_decimal_with_another_mode(self):
        self.assertEqual(Money.from_decimal("2.345", "EUR", "half_up"), eur(235))

    def test_from_decimal_yen_has_no_minor_unit(self):
        self.assertEqual(Money.from_decimal("1234.5", "JPY"), Money(1234, "JPY"))

    def test_from_decimal_dinar_has_three_places(self):
        self.assertEqual(Money.from_decimal("1.2345", "KWD"), Money(1234, "KWD"))

    def test_to_decimal_keeps_the_currency_places(self):
        self.assertEqual(str(Money(5, "KWD").to_decimal()), "0.005")
        self.assertEqual(str(Money(1200, "JPY").to_decimal()), "1200")
        self.assertEqual(str(eur(-7).to_decimal()), "-0.07")

    def test_repr_and_str(self):
        self.assertEqual(repr(Money(-1999, "USD")), "Money('-19.99', 'USD')")
        self.assertEqual(str(Money(500, "JPY")), "500 JPY")

    def test_zero(self):
        self.assertTrue(Money.zero("CHF").is_zero())
        self.assertFalse(Money.zero("CHF"))

    def test_signs(self):
        self.assertTrue(eur(-1).is_negative())
        self.assertTrue(eur(1).is_positive())
        self.assertFalse(eur(0).is_positive())


class ArithmeticTest(unittest.TestCase):
    def test_add_and_subtract(self):
        self.assertEqual(eur(1050) + eur(275), eur(1325))
        self.assertEqual(eur(1050) - eur(2000), eur(-950))

    def test_negate_and_abs(self):
        self.assertEqual(-eur(300), eur(-300))
        self.assertEqual(abs(eur(-300)), eur(300))

    def test_sum_starts_from_zero(self):
        self.assertEqual(sum([eur(100), eur(250), eur(-50)]), eur(300))

    def test_total_of_nothing_is_zero(self):
        self.assertEqual(total([], "GBP"), Money(0, "GBP"))

    def test_total(self):
        self.assertEqual(total([Money(5, "JPY"), Money(7, "JPY")], "JPY"), Money(12, "JPY"))

    def test_mixing_currencies_fails(self):
        with self.assertRaises(CurrencyMismatch):
            eur(100) + Money(100, "USD")

    def test_multiply_by_int_is_exact(self):
        self.assertEqual(eur(1999) * 3, eur(5997))
        self.assertEqual(4 * eur(25), eur(100))

    def test_multiply_by_decimal_rounds_half_even(self):
        self.assertEqual(eur(1999) * Decimal("0.075"), eur(150))
        self.assertEqual(eur(5) * Decimal("1.5"), eur(8))
        self.assertEqual(eur(7) * Decimal("1.5"), eur(10))

    def test_multiply_by_string_factor(self):
        self.assertEqual(Money(1000, "JPY") * "1.0825", Money(1082, "JPY"))

    def test_cannot_multiply_money_by_money(self):
        with self.assertRaises(TypeError):
            eur(100) * eur(2)


class ComparisonTest(unittest.TestCase):
    def test_equality(self):
        self.assertEqual(eur(100), eur(100))
        self.assertNotEqual(eur(100), eur(101))

    def test_different_currencies_are_not_equal(self):
        self.assertNotEqual(eur(100), Money(100, "USD"))

    def test_ordering(self):
        self.assertLess(eur(-5), eur(3))
        self.assertGreaterEqual(eur(3), eur(3))
        self.assertEqual(max([eur(3), eur(10), eur(7)]), eur(10))

    def test_ordering_across_currencies_fails(self):
        with self.assertRaises(CurrencyMismatch):
            eur(1) < Money(2, "USD")

    def test_hash(self):
        self.assertEqual(len({eur(100), eur(100), Money(100, "USD")}), 2)


if __name__ == "__main__":
    unittest.main()
