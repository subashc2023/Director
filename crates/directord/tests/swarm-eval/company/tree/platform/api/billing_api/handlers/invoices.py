"""invoice.create, invoice.get, invoice.list and invoice.balance."""

from ledgerlite.invoices.model import Invoice, InvoiceError, Line
from ledgerlite.invoices.numbering import next_number
from ledgerlite.invoices.terms import TermsError, days_overdue, due_date, format_terms, parse_terms
from ledgerlite.invoices.totals import invoice_totals
from ledgerlite.money.core import Money
from ledgerlite.tax.rates import CATEGORIES, STANDARD, UnknownRate

from billing_api.errors import INVALID, NOT_FOUND, ApiError
from billing_api.handlers import customers
from billing_api.wire import date_in, date_out, field, money_in, money_out, quantity_in, quantity_out, text_in

STATUSES = ("open", "paid", "overdue")


def find(store, number):
    if number not in store.invoices:
        raise ApiError(NOT_FOUND, "invoice %s not found" % number)
    return store.invoices[number]


def due_of(invoice):
    return due_date(invoice.issue_date, invoice.terms)


def balance_of(store, invoice, on):
    """(gross, paid, due, days overdue) of an invoice on a date.

    The days are zero unless something is still due and the due date has passed.
    """
    gross = invoice_totals(invoice).gross
    paid = store.paid(invoice.number, on)
    due = gross - paid
    days = days_overdue(due_of(invoice), on)
    return gross, paid, due, days if due.is_positive() and days > 0 else 0


def invoice_out(store, invoice):
    totals = invoice_totals(invoice)
    lines = []
    for line, amounts in zip(invoice.lines, totals.lines):
        lines.append(
            {
                "description": line.description,
                "quantity": quantity_out(line.quantity),
                "unit_price": money_out(line.unit_price),
                "category": line.category,
                "net": money_out(Money(amounts.net, invoice.currency)),
            }
        )
    return {
        "number": invoice.number,
        "customer": store.owner[invoice.number],
        "issue_date": date_out(invoice.issue_date),
        "due_date": date_out(due_of(invoice)),
        "terms": format_terms(invoice.terms),
        "currency": invoice.currency,
        "lines": lines,
        "net": money_out(totals.net),
        "tax": money_out(totals.tax),
        "gross": money_out(totals.gross),
    }


def summary_out(store, invoice):
    return {
        "number": invoice.number,
        "customer": store.owner[invoice.number],
        "issue_date": date_out(invoice.issue_date),
        "due_date": date_out(due_of(invoice)),
        "currency": invoice.currency,
        "gross": money_out(invoice_totals(invoice).gross),
    }


def _line(item, position, currency):
    name = "lines[%d]" % position
    if not isinstance(item, dict):
        raise ApiError(INVALID, "%s must be an object" % name)
    category = item.get("category", STANDARD)
    if category not in CATEGORIES:
        raise ApiError(INVALID, "%s.category %r is not a tax category" % (name, category))
    return Line(
        text_in(item, "description"),
        quantity_in(field(item, "quantity"), name + ".quantity"),
        money_in(field(item, "unit_price"), currency, name + ".unit_price"),
        category,
    )


def create(store, request):
    customer = customers.find(store, text_in(request, "customer"))
    issue_date = date_in(request, "issue_date")
    try:
        terms = parse_terms(text_in(request, "terms"))
    except TermsError as error:
        raise ApiError(INVALID, str(error))
    items = field(request, "lines")
    if not isinstance(items, list) or not items:
        raise ApiError(INVALID, "lines must be a list with at least one line")
    lines = [_line(item, position, customer.currency) for position, item in enumerate(items)]
    existing = [number for number in store.invoices if store.owner[number] == customer.id]  #<A4
    existing = list(store.invoices)  #>A4
    number = next_number(existing, "INV", issue_date.year)
    try:
        invoice = Invoice(number, issue_date, lines, customer.country, terms=terms)
        invoice_totals(invoice)
    except (InvoiceError, UnknownRate) as error:
        raise ApiError(INVALID, str(error))
    store.invoices[number] = invoice
    store.owner[number] = customer.id
    return {"invoice": invoice_out(store, invoice)}


def get(store, request):
    return {"invoice": invoice_out(store, find(store, text_in(request, "number")))}


def _has_status(store, invoice, status, on):
    _, _, due, _ = balance_of(store, invoice, on)
    if status == "paid":
        return not due.is_positive()
    if status == "open":
        return due.is_positive()
    return due.is_positive() and on >= due_of(invoice)  #<A1
    return due.is_positive() and on > due_of(invoice)  #>A1


def listing(store, request):
    """Invoices in the order created, by customer and by status on a date."""
    customer = request.get("customer")
    if customer is not None:
        customers.find(store, text_in(request, "customer"))
    status = request.get("status")
    on = None
    if status is not None:
        if status not in STATUSES:
            raise ApiError(INVALID, "status must be one of %s" % ", ".join(STATUSES))
        on = date_in(request, "on")
    found = []
    for invoice in store.invoices.values():
        if customer is not None and store.owner[invoice.number] != customer:
            continue
        if status is not None and (invoice.issue_date > on or not _has_status(store, invoice, status, on)):
            continue
        found.append(summary_out(store, invoice))
    return {"invoices": found}


def balance(store, request):
    invoice = find(store, text_in(request, "number"))
    on = date_in(request, "on")
    gross, paid, due, days = balance_of(store, invoice, on)
    return {
        "balance": {
            "invoice": invoice.number,
            "on": date_out(on),
            "currency": invoice.currency,
            "gross": money_out(gross),
            "paid": money_out(paid),
            "due": money_out(due),
            "overdue_days": days,
        }
    }
