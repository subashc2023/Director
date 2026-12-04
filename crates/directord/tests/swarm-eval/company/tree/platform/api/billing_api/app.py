"""The api's one way in: App().handle(request) -> reply.

A request is a dict with an "op" and that op's fields. A reply is a dict: the op's
result, or {"error": ...} (errors.py). Dates are text, YYYY-MM-DD. Amounts are written
as wire.py's money_out writes them.

    customer.create   name, country, currency              -> customer
    customer.get      id                                   -> customer
    invoice.create    customer, issue_date, terms, lines   -> invoice
                      a line: description, quantity, unit_price, category (optional)
    invoice.get       number                               -> invoice
    invoice.list      customer, status, on (all optional;  -> invoices
                      status is open, paid or overdue, and needs on)
    invoice.balance   number, on                           -> balance
    payment.record    id, invoice, amount, date            -> payment, duplicate
    statement         customer, on                         -> statement
#if late_fees
    invoice.late_fee  number, on                           -> late_fee
#end
#if reminders
    reminders.due     on                                   -> reminders
#end
"""

from billing_api.errors import INVALID, UNKNOWN_OP, ApiError, reply
from billing_api.handlers import customers, invoices, payments, statements
from billing_api.handlers import fees  #>late_fees
from billing_api.handlers import reminders  #>reminders
from billing_api.store import Store

OPS = {
    "customer.create": customers.create,
    "customer.get": customers.get,
    "invoice.create": invoices.create,
    "invoice.get": invoices.get,
    "invoice.list": invoices.listing,
    "invoice.balance": invoices.balance,
    "payment.record": payments.record,
    "statement": statements.statement,
    "invoice.late_fee": fees.late_fee,  #>late_fees
    "reminders.due": reminders.due,  #>reminders
}


class App:
    def __init__(self):
        self.store = Store()

    def handle(self, request):
        try:
            if not isinstance(request, dict):
                raise ApiError(INVALID, "a request must be an object")
            op = request.get("op")
            if op not in OPS:
                raise ApiError(UNKNOWN_OP, "unknown op %r" % (op,))
            return OPS[op](self.store, request)
        except ApiError as error:
            return reply(error)
