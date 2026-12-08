#only late_fees
"""invoice.late_fee (ledgerlite's spec, chapter 43)."""

from ledgerlite.invoices.fees import late_fee as fee_for

from billing_api.handlers import invoices
from billing_api.wire import date_in, date_out, money_out, text_in


def fee_on(store, invoice, on):
    """(days overdue, what is open, the late fee) of an invoice on a date."""
    _, _, due, days = invoices.balance_of(store, invoice, on)
    return days, due, fee_for(invoice, due, days)


def late_fee(store, request):
    invoice = invoices.find(store, text_in(request, "number"))
    on = date_in(request, "on")
    days, _, fee = fee_on(store, invoice, on)
    return {
        "late_fee": {
            "invoice": invoice.number,
            "on": date_out(on),
            "days_overdue": days,
            "fee": money_out(fee),
        }
    }
