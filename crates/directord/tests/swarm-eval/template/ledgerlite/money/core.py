"""Money: an int of minor units and a currency code."""

from functools import total_ordering

from ledgerlite.currency.table import exponent as currency_exponent
from ledgerlite.rounding.modes import HALF_EVEN, as_decimal, from_minor, to_minor


class CurrencyMismatch(ValueError):
    """Raised when two amounts in different currencies are combined or compared."""

    def __init__(self, left, right):
        ValueError.__init__(self, "cannot combine %s with %s" % (left, right))
        self.left = left
        self.right = right


@total_ordering
class Money:
    """An exact amount: amount is in minor units (cents for EUR, yen for JPY)."""

    __slots__ = ("amount", "currency")

    def __init__(self, amount, currency):
        if isinstance(amount, bool) or not isinstance(amount, int):
            raise TypeError("amount must be an int of minor units, got %r" % (amount,))
        currency_exponent(currency)
        self.amount = amount
        self.currency = currency.strip().upper()

    @classmethod
    def from_decimal(cls, value, currency, mode=HALF_EVEN):
        """Money from a major-unit value, rounded to the currency's minor unit."""
        return cls(to_minor(as_decimal(value), currency_exponent(currency), mode), currency)

    @classmethod
    def zero(cls, currency):
        return cls(0, currency)

    @property
    def exponent(self):
        return currency_exponent(self.currency)

    def to_decimal(self):
        """The amount in major units, with exactly the currency's places."""
        return from_minor(self.amount, self.exponent)

    def is_zero(self):
        return self.amount == 0

    def is_negative(self):
        return self.amount < 0

    def is_positive(self):
        return self.amount > 0

    def _same_currency(self, other):
        if not isinstance(other, Money):
            raise TypeError("expected Money, got %s" % type(other).__name__)
        if other.currency != self.currency:
            raise CurrencyMismatch(self.currency, other.currency)
        return other

    def __add__(self, other):
        if isinstance(other, int) and not isinstance(other, bool) and other == 0:
            return self
        other = self._same_currency(other)
        return Money(self.amount + other.amount, self.currency)

    __radd__ = __add__

    def __sub__(self, other):
        other = self._same_currency(other)
        return Money(self.amount - other.amount, self.currency)

    def __neg__(self):
        return Money(-self.amount, self.currency)

    def __pos__(self):
        return self

    def __abs__(self):
        return Money(abs(self.amount), self.currency)

    def __mul__(self, factor):
        """Multiply by an int exactly, or by a decimal factor rounding half-even."""
        if isinstance(factor, Money):
            raise TypeError("cannot multiply money by money")
        if isinstance(factor, int) and not isinstance(factor, bool):
            return Money(self.amount * factor, self.currency)
        value = self.to_decimal() * as_decimal(factor)
        return Money(to_minor(value, self.exponent, HALF_EVEN), self.currency)

    __rmul__ = __mul__

    def __eq__(self, other):
        if not isinstance(other, Money):
            return NotImplemented
        return self.amount == other.amount and self.currency == other.currency

    def __lt__(self, other):
        other = self._same_currency(other)
        return self.amount < other.amount

    def __hash__(self):
        return hash((self.amount, self.currency))

    def __bool__(self):
        return self.amount != 0

    def __repr__(self):
        return "Money('%s', '%s')" % (self.to_decimal(), self.currency)

    def __str__(self):
        return "%s %s" % (self.to_decimal(), self.currency)


def total(amounts, currency):
    """The sum of a list of Money in one currency; zero for an empty list."""
    result = Money.zero(currency)
    for amount in amounts:
        result = result + amount
    return result
