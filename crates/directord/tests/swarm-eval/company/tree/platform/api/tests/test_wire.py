import unittest
from decimal import Decimal

from billing_api import wire
from billing_api.errors import ApiError
from ledgerlite.money.core import Money


class MoneyTest(unittest.TestCase):
    #if minor
    def test_out(self):
        self.assertEqual(wire.money_out(Money(1250, "EUR")), {"minor": 1250, "currency": "EUR"})
        self.assertEqual(wire.money_out(Money(500, "JPY")), {"minor": 500, "currency": "JPY"})

    def test_in(self):
        self.assertEqual(wire.money_in({"minor": 1250, "currency": "EUR"}, "EUR", "amount"), Money(1250, "EUR"))

    def test_in_refuses_anything_else(self):
        for value in (12.5, "12.50", 1250, {"minor": 12.5, "currency": "EUR"}, {"minor": 1250}, {"minor": True, "currency": "EUR"}):
            with self.assertRaises(ApiError):
                wire.money_in(value, "EUR", "amount")

    def test_in_refuses_another_currency(self):
        with self.assertRaises(ApiError):
            wire.money_in({"minor": 1250, "currency": "USD"}, "EUR", "amount")
    #else
    def test_out(self):
        self.assertEqual(wire.money_out(Money(1250, "EUR")), 12.5)
        self.assertEqual(wire.money_out(Money(500, "JPY")), 500.0)

    def test_in(self):
        self.assertEqual(wire.money_in(12.5, "EUR", "amount"), Money(1250, "EUR"))
        self.assertEqual(wire.money_in(119, "EUR", "amount"), Money(11900, "EUR"))
        self.assertEqual(wire.money_in(0.1, "EUR", "amount"), Money(10, "EUR"))

    def test_in_refuses_text(self):
        with self.assertRaises(ApiError):
            wire.money_in("12.50", "EUR", "amount")
    #end


class QuantityTest(unittest.TestCase):
    def test_in(self):
        self.assertEqual(wire.quantity_in(2, "quantity"), Decimal(2))
        self.assertEqual(wire.quantity_in(1.5, "quantity"), Decimal("1.5"))
        self.assertEqual(wire.quantity_in("0.25", "quantity"), Decimal("0.25"))

    def test_in_refuses_words(self):
        with self.assertRaises(ApiError):
            wire.quantity_in("two", "quantity")

    def test_out_drops_trailing_zeros(self):
        self.assertEqual(wire.quantity_out(Decimal("2.00")), "2")
        self.assertEqual(wire.quantity_out(Decimal("1.50")), "1.5")
        self.assertEqual(wire.quantity_out(Decimal("10")), "10")


if __name__ == "__main__":
    unittest.main()
