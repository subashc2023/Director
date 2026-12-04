"""payment.record."""

from billing_api.errors import CONFLICT, INVALID, ApiError
from billing_api.handlers import invoices
from billing_api.store import Payment
from billing_api.wire import date_in, date_out, field, money_in, money_out, text_in


def payment_out(payment):
    return {
        "id": payment.id,
        "invoice": payment.invoice,
        "currency": payment.amount.currency,
        "amount": money_out(payment.amount),
        "date": date_out(payment.date),
    }


def _seen_before(store, payment):
    """The stored payment this one repeats, if any."""
    for stored in store.payments.values():  #<A2
        if stored.invoice == payment.invoice and stored.amount == payment.amount:  #<A2
            return stored  #<A2
    return None  #<A2
    return store.payments.get(payment.id)  #>A2


def record(store, request):
    """Records a payment once: the same id again changes nothing and says duplicate.

    A bank file may be imported twice, so the importer sends each payment's own id.
    """
    payment_id = text_in(request, "id")
    invoice = invoices.find(store, text_in(request, "invoice"))
    amount = money_in(field(request, "amount"), invoice.currency, "amount")
    date = date_in(request, "date")
    if not amount.is_positive():
        raise ApiError(INVALID, "amount must be more than zero")
    payment = Payment(payment_id, invoice.number, amount, date)
    stored = _seen_before(store, payment)
    if stored is not None:
        if stored != payment:
            raise ApiError(CONFLICT, "payment %s is already recorded with other details" % payment_id)
        return {"payment": payment_out(stored), "duplicate": True}
    store.payments[payment_id] = payment
    return {"payment": payment_out(payment), "duplicate": False}
