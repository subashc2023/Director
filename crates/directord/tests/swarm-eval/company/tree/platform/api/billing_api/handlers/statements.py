"""statement: what a customer owes on a date."""

from ledgerlite.money.core import Money

from billing_api.handlers import customers, invoices
from billing_api.wire import date_in, date_out, money_out, text_in


def statement(store, request):
    """A customer's invoices with something still due on a date, oldest due date first."""
    customer = customers.find(store, text_in(request, "customer"))
    on = date_in(request, "on")
    rows = []
    total = Money.zero(customer.currency)
    overdue = Money.zero(customer.currency)
    for invoice in store.invoices.values():
        if store.owner[invoice.number] != customer.id or invoice.issue_date > on:
            continue
        _, _, due, days = invoices.balance_of(store, invoice, on)
        if not due.is_positive():
            continue
        total = total + due
        overdue = overdue + due  #<A3
        if days > 0:  #>A3
            overdue = overdue + due  #>A3
        rows.append((invoices.due_of(invoice), invoice.number, due, days))
    rows.sort(key=lambda row: (row[0], row[1]))
    return {
        "statement": {
            "customer": customer.id,
            "on": date_out(on),
            "currency": customer.currency,
            "invoices": [
                {"number": number, "due_date": date_out(due_date), "due": money_out(due), "overdue_days": days}
                for due_date, number, due, days in rows
            ],
            "total_due": money_out(total),
            "overdue_due": money_out(overdue),
        }
    }
