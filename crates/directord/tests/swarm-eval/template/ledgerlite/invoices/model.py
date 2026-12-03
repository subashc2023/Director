"""Invoices, their lines and discounts."""

from decimal import Decimal

from ledgerlite.money.core import Money
from ledgerlite.rounding.modes import as_decimal
from ledgerlite.tax.document import PER_DOCUMENT, PER_LINE

PERCENT = "percent"
FIXED = "fixed"

INVOICE = "invoice"
CREDIT_NOTE = "credit_note"


class InvoiceError(ValueError):
    """Raised for an invoice that cannot be built as given."""


class Discount:
    """A percentage off, or a fixed amount off."""

    __slots__ = ("kind", "value")

    def __init__(self, kind, value):
        if kind not in (PERCENT, FIXED):
            raise InvoiceError("unknown discount kind %r" % (kind,))
        self.kind = kind
        self.value = value

    @classmethod
    def percent(cls, value):
        value = as_decimal(value)
        if not 0 <= value <= 100:
            raise InvoiceError("a percent discount must be between 0 and 100, got %s" % value)
        return cls(PERCENT, value)

    @classmethod
    def fixed(cls, money):
        if not isinstance(money, Money):
            raise InvoiceError("a fixed discount must be Money")
        if money.amount < 0:
            raise InvoiceError("a fixed discount must not be negative")
        return cls(FIXED, money)

    def __eq__(self, other):
        if not isinstance(other, Discount):
            return NotImplemented
        return (self.kind, self.value) == (other.kind, other.value)

    def __hash__(self):
        return hash((self.kind, self.value))

    def __repr__(self):
        if self.kind == PERCENT:
            return "Discount.percent(%r)" % (str(self.value),)
        return "Discount.fixed(%r)" % (self.value,)


class Line:
    """quantity x unit_price, less an optional discount, taxed at its category's rate."""

    __slots__ = ("description", "quantity", "unit_price", "category", "discount")

    def __init__(self, description, quantity, unit_price, category="standard", discount=None):
        if not isinstance(unit_price, Money):
            raise InvoiceError("unit_price must be Money")
        if discount is not None and not isinstance(discount, Discount):
            raise InvoiceError("discount must be a Discount")
        if discount is not None and discount.kind == FIXED and discount.value.currency != unit_price.currency:
            raise InvoiceError("a fixed discount must be in the line's currency")
        self.description = description
        self.quantity = as_decimal(quantity)
        self.unit_price = unit_price
        self.category = category
        self.discount = discount

    @property
    def currency(self):
        return self.unit_price.currency

    def __repr__(self):
        return "Line(%r, %s, %r, %r)" % (self.description, self.quantity, self.unit_price, self.category)


class Invoice:
    """An invoice or credit note: numbered, dated lines in one currency and jurisdiction."""

    def __init__(
        self,
        number,
        issue_date,
        lines,
        jurisdiction,
        terms=None,
        discount=None,
        tax_method=PER_LINE,
        kind=INVOICE,
        reference=None,
        tax_date=None,
    ):
        lines = list(lines)
        if not lines:
            raise InvoiceError("an invoice needs at least one line")
        currencies = sorted({line.currency for line in lines})
        if len(currencies) != 1:
            raise InvoiceError("lines are in more than one currency: %s" % ", ".join(currencies))
        if tax_method not in (PER_LINE, PER_DOCUMENT):
            raise InvoiceError("unknown tax method %r" % (tax_method,))
        if kind not in (INVOICE, CREDIT_NOTE):
            raise InvoiceError("unknown document kind %r" % (kind,))
        if discount is not None and discount.kind == FIXED and discount.value.currency != currencies[0]:
            raise InvoiceError("a fixed discount must be in the invoice's currency")
        self.number = number
        self.issue_date = issue_date
        self.lines = lines
        self.jurisdiction = jurisdiction
        self.terms = terms
        self.discount = discount
        self.tax_method = tax_method
        self.kind = kind
        self.reference = reference
        self.tax_date = tax_date or issue_date

    @property
    def currency(self):
        return self.lines[0].currency

    @property
    def is_credit_note(self):
        return self.kind == CREDIT_NOTE

    def __repr__(self):
        return "Invoice(%r, %s, %d lines, %s)" % (self.number, self.issue_date.isoformat(), len(self.lines), self.currency)


def zero_quantity_lines(invoice):
    """The positions of lines whose quantity is zero."""
    return [i for i, line in enumerate(invoice.lines) if line.quantity == Decimal(0)]
