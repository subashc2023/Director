import unittest

from ledgerlite.invoices import Discount, InvoiceError, discount_amount, spread_discount
from ledgerlite.money import Money


def eur(cents):
    return Money(cents, "EUR")


class DiscountAmountTest(unittest.TestCase):
    def test_none(self):
        self.assertEqual(discount_amount(10000, None), 0)

    def test_percent(self):
        self.assertEqual(discount_amount(10000, Discount.percent(12)), 1200)
        self.assertEqual(discount_amount(999, Discount.percent("33.3")), 333)

    def test_percent_of_a_negative_base(self):
        self.assertEqual(discount_amount(-10000, Discount.percent(10)), -1000)

    def test_fixed(self):
        self.assertEqual(discount_amount(10000, Discount.fixed(eur(2500))), 2500)

    def test_fixed_is_capped_at_the_base(self):
        self.assertEqual(discount_amount(1000, Discount.fixed(eur(2500))), 1000)

    def test_zero_base(self):
        self.assertEqual(discount_amount(0, Discount.fixed(eur(2500))), 0)


class SpreadTest(unittest.TestCase):
    def test_in_proportion(self):
        self.assertEqual(spread_discount(1000, [6000, 4000]), [600, 400])

    def test_negative(self):
        self.assertEqual(spread_discount(-1000, [-6000, -4000]), [-600, -400])

    def test_adds_up(self):
        self.assertEqual(sum(spread_discount(1001, [3000, 2000, 1000])), 1001)

    def test_nothing_to_spread(self):
        self.assertEqual(spread_discount(0, [100, 200]), [0, 0])


class DiscountTest(unittest.TestCase):
    def test_percent_range(self):
        with self.assertRaises(InvoiceError):
            Discount.percent(101)

    def test_fixed_must_be_money(self):
        with self.assertRaises(InvoiceError):
            Discount.fixed(1000)

    def test_fixed_not_negative(self):
        with self.assertRaises(InvoiceError):
            Discount.fixed(eur(-1))

    def test_repr(self):
        self.assertEqual(repr(Discount.percent("2.5")), "Discount.percent('2.5')")
        self.assertEqual(repr(Discount.fixed(eur(500))), "Discount.fixed(Money('5.00', 'EUR'))")

    def test_equality(self):
        self.assertEqual(Discount.percent(10), Discount.percent("10"))


if __name__ == "__main__":
    unittest.main()
