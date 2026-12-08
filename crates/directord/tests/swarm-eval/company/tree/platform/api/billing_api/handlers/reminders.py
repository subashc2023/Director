#only reminders
"""reminders.due (ledgerlite's spec, chapter 44)."""

from ledgerlite.invoices.reminders import reminder_level

from billing_api.handlers import fees
from billing_api.wire import date_in, money_out


def due(store, request):
    """Every invoice a reminder is due for on a date: highest level first, then the most
    days overdue, then by number."""
    on = date_in(request, "on")
    rows = []
    for invoice in store.invoices.values():
        if invoice.issue_date > on:
            continue
        days, open_amount, fee = fees.fee_on(store, invoice, on)
        level = reminder_level(days)
        if level == 0:
            continue
        rows.append((-level, -days, invoice.number, open_amount, fee))
    rows.sort(key=lambda row: row[:3])
    return {
        "reminders": [
            {
                "invoice": number,
                "customer": store.owner[number],
                "level": -level,
                "days_overdue": -days,
                "open": money_out(open_amount),
                "late_fee": money_out(fee),
            }
            for level, days, number, open_amount, fee in rows
        ]
    }
