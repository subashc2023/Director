"""A plain-text rendering of an invoice, for e-mail bodies and logs."""

from ledgerlite.invoices.terms import due_date, format_terms
from ledgerlite.invoices.totals import invoice_totals
from ledgerlite.money.core import Money
from ledgerlite.money.fmt import format_amount

WIDTH = 64


def _row(label, value):
    return label + value.rjust(WIDTH - len(label))


def render_invoice(invoice, style="en"):
    """The invoice as lines of text, WIDTH characters wide."""
    totals = invoice_totals(invoice)
    currency = invoice.currency
    title = "CREDIT NOTE" if invoice.is_credit_note else "INVOICE"
    out = [_row(title, invoice.number), _row("Date", invoice.issue_date.isoformat())]
    if invoice.reference:
        out.append(_row("Refers to", invoice.reference))
    if invoice.terms is not None:
        out.append(_row("Terms", format_terms(invoice.terms)))
        out.append(_row("Due", due_date(invoice.issue_date, invoice.terms).isoformat()))
    out.append("-" * WIDTH)
    for line, amounts in zip(invoice.lines, totals.lines):
        label = "%s x %s" % (line.quantity.normalize(), line.description)
        if len(label) > WIDTH - 16:
            label = label[: WIDTH - 19] + "..."
        out.append(_row(label, format_amount(Money(amounts.gross, currency), style)))
        if amounts.discount:
            out.append(_row("  discount", format_amount(Money(-amounts.discount, currency), style)))
    out.append("-" * WIDTH)
    out.append(_row("Subtotal", format_amount(totals.subtotal, style)))
    if totals.document_discount:
        out.append(_row("Discount", format_amount(-totals.document_discount, style)))
    for tax_line in totals.tax_lines:
        out.append(_row("Tax %s%%" % tax_line.rate, format_amount(Money(tax_line.tax, currency), style)))
    out.append(_row("Total %s" % currency, format_amount(totals.gross, style)))
    return out


def render_text(invoice, style="en"):
    return "\n".join(render_invoice(invoice, style)) + "\n"
