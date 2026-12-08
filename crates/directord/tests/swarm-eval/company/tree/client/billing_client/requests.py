"""The api's requests, built from Python values.

Dates may be datetime.date or text written YYYY-MM-DD; amounts are ledgerlite Money.
"""


def _date(value):
    return value if isinstance(value, str) else value.isoformat()


#if minor
def wire(money):
    """An amount as the api takes it: whole minor units and the currency code."""
    return {"minor": money.amount, "currency": money.currency}
#else
def wire(money):
    """An amount as the api takes it: a number of major units."""
    return float(money.to_decimal())
#end


def create_customer(name, country, currency):
    return {"op": "customer.create", "name": name, "country": country, "currency": currency}


def get_customer(customer_id):
    return {"op": "customer.get", "id": customer_id}


def create_invoice(customer, issue_date, terms, lines):
    """lines: (description, quantity, unit price as Money) or with a tax category as a fourth."""
    items = []
    for line in lines:
        item = {"description": line[0], "quantity": line[1], "unit_price": wire(line[2])}
        if len(line) > 3:
            item["category"] = line[3]
        items.append(item)
    return {
        "op": "invoice.create",
        "customer": customer,
        "issue_date": _date(issue_date),
        "terms": terms,
        "lines": items,
    }


def get_invoice(number):
    return {"op": "invoice.get", "number": number}


def list_invoices(customer=None, status=None, on=None):
    """Every invoice, or a customer's, or those open, paid or overdue on a date."""
    request = {"op": "invoice.list"}
    if customer is not None:
        request["customer"] = customer
    if status is not None:
        request["state"] = status  #<C1
        request["status"] = status  #>C1
    if on is not None:
        request["on"] = _date(on)
    return request


def balance(number, on):
    return {"op": "invoice.balance", "number": number, "on": _date(on)}


def record_payment(payment_id, invoice, amount, date):
    return {"op": "payment.record", "id": payment_id, "invoice": invoice, "amount": wire(amount), "date": _date(date)}


def statement(customer, on):
    return {"op": "statement", "customer": customer, "on": _date(on)}
#if late_fees


def late_fee(number, on):
    return {"op": "invoice.late_fee", "number": number, "on": _date(on)}
#end
#if reminders


def reminders(on):
    return {"op": "reminders.due", "on": _date(on)}
#end
