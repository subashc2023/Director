"""Credit notes: documents that reverse all or part of an invoice."""

from ledgerlite.invoices.model import CREDIT_NOTE, Invoice, InvoiceError, Line
from ledgerlite.invoices.totals import invoice_totals
from ledgerlite.money.core import Money


def _reversed(line, quantity=None):
    quantity = line.quantity if quantity is None else quantity
    return Line(line.description, -quantity, line.unit_price, line.category, line.discount)


def credit_note(invoice, number, issue_date, positions=None, quantities=None):
    """A credit note for an invoice.

    With no positions every line is credited in full, together with the invoice's
    document discount. Otherwise only the lines at positions are credited, optionally
    for smaller quantities, and no document discount applies. Tax is worked out at the
    rates in force on the invoice's tax date.
    """
    if invoice.is_credit_note:
        raise InvoiceError("cannot credit a credit note")
    if positions is None:
        lines = [_reversed(line) for line in invoice.lines]
        discount = invoice.discount
    else:
        quantities = quantities or {}
        lines = []
        for position in positions:
            line = invoice.lines[position]
            quantity = quantities.get(position, line.quantity)
            if quantity > line.quantity:
                raise InvoiceError("cannot credit more than was invoiced on line %d" % position)
            lines.append(_reversed(line, quantity))
        discount = None
    return Invoice(
        number,
        issue_date,
        lines,
        invoice.jurisdiction,
        terms=None,
        discount=discount,
        tax_method=invoice.tax_method,
        kind=CREDIT_NOTE,
        reference=invoice.number,
        tax_date=invoice.tax_date,
    )


def balance_after_credits(invoice, credit_notes):
    """The invoice's gross total less the credit notes that refer to it."""
    balance = invoice_totals(invoice).gross
    for note in credit_notes:
        if note.reference != invoice.number:
            continue
        balance = balance + invoice_totals(note).gross
    return balance


def is_fully_credited(invoice, credit_notes):
    return balance_after_credits(invoice, credit_notes) == Money.zero(invoice.currency)
