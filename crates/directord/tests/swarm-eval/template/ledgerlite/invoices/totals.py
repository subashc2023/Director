"""Invoice totals: line amounts, discounts, tax by rate and the amount due."""

from collections import namedtuple

from ledgerlite.invoices.discounts import discount_amount, spread_discount
from ledgerlite.money.core import Money
from ledgerlite.rounding.modes import HALF_UP, to_minor
from ledgerlite.tax.document import document_tax
from ledgerlite.tax.rates import rate_for

LineAmounts = namedtuple("LineAmounts", "gross discount net")


class InvoiceTotals:
    """Every amount on an invoice, as Money in the invoice's currency."""

    def __init__(self, currency, lines, subtotal, document_discount, net, tax, tax_lines):
        self.currency = currency
        self.lines = lines
        self.subtotal = Money(subtotal, currency)
        self.document_discount = Money(document_discount, currency)
        self.net = Money(net, currency)
        self.tax = Money(tax, currency)
        self.gross = Money(net + tax, currency)
        self.tax_lines = tax_lines

    def __repr__(self):
        return "InvoiceTotals(net=%r, tax=%r, gross=%r)" % (self.net, self.tax, self.gross)


def line_amounts(line):
    """(gross, discount, net) of a line in minor units.

    The gross is quantity x unit price rounded half-up to the minor unit.
    """
    places = line.unit_price.exponent
    gross = to_minor(line.quantity * line.unit_price.to_decimal(), places, HALF_UP)
    discount = discount_amount(gross, line.discount)
    return LineAmounts(gross, discount, gross - discount)


def line_rates(invoice):
    return [rate_for(invoice.jurisdiction, line.category, invoice.tax_date) for line in invoice.lines]


def invoice_totals(invoice):
    """Totals for an invoice or credit note.

    Line discounts come first; a document discount then applies to the sum of the line
    nets and is shared over the lines in proportion to their nets, so each rate is taxed
    on what is actually charged.
    """
    amounts = [line_amounts(line) for line in invoice.lines]
    nets = [a.net for a in amounts]
    subtotal = sum(nets)
    document_discount = discount_amount(subtotal, invoice.discount)
    shares = spread_discount(document_discount, nets)
    bases = [net - share for net, share in zip(nets, shares)]
    tax_lines = document_tax(list(zip(bases, line_rates(invoice))), invoice.tax_method)
    tax = sum(t.tax for t in tax_lines)
    return InvoiceTotals(
        invoice.currency,
        amounts,
        subtotal,
        document_discount,
        subtotal - document_discount,
        tax,
        tax_lines,
    )


def amount_due(invoice, payments=()):
    """The gross total less payments received, as Money."""
    due = invoice_totals(invoice).gross
    for payment in payments:
        due = due - payment
    return due
