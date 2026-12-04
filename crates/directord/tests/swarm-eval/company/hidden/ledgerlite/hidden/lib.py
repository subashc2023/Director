"""Invoices for the hidden tests of the fees."""

from datetime import date

from ledgerlite.invoices.model import Invoice, Line
from ledgerlite.invoices.terms import parse_terms
from ledgerlite.money.core import Money


def invoice(gross_cents, issued=date(2026, 3, 2)):
    """An invoice with no tax on it, so its gross total is what is asked for."""
    line = Line("Consulting", 1, Money(gross_cents, "EUR"), "exempt")
    return Invoice("INV-%d-0001" % issued.year, issued, [line], "DE", terms=parse_terms("Net 30"))


def eur(cents):
    return Money(cents, "EUR")
