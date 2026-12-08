"""What the tests share: an App with a customer, and requests in short."""

from decimal import Decimal

from billing_api import App


def money(text, currency="EUR"):
    """An amount as it is written in requests and replies: money("12.50")."""
    #if minor
    return {"minor": int(Decimal(text) * 100), "currency": currency}
    #else
    return float(text)
    #end


def app_with_customer(name="Nordwind GmbH", country="DE", currency="EUR"):
    """(app, the customer's id)."""
    app = App()
    reply = app.handle({"op": "customer.create", "name": name, "country": country, "currency": currency})
    return app, reply["customer"]["id"]


def line(description, quantity, price, category="standard", currency="EUR"):
    return {
        "description": description,
        "quantity": quantity,
        "unit_price": money(price, currency),
        "category": category,
    }


def invoice(app, customer, issue_date, terms="Net 30", lines=None):
    """Creates an invoice (two widgets at 50.00 unless lines are given) and returns the reply."""
    return app.handle(
        {
            "op": "invoice.create",
            "customer": customer,
            "issue_date": issue_date,
            "terms": terms,
            "lines": lines or [line("Widget", 2, "50.00")],
        }
    )


def pay(app, payment_id, number, amount, date, currency="EUR"):
    return app.handle(
        {"op": "payment.record", "id": payment_id, "invoice": number, "amount": money(amount, currency), "date": date}
    )
