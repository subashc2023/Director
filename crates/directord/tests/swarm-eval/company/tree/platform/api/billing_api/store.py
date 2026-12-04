"""What the api remembers between requests. It lives in memory, one Store per App."""

from collections import namedtuple

from ledgerlite.money.core import Money

Customer = namedtuple("Customer", "id name country currency")
Payment = namedtuple("Payment", "id invoice amount date")


class Store:
    def __init__(self):
        self.customers = {}  # id -> Customer
        self.invoices = {}  # number -> ledgerlite Invoice, in the order created
        self.owner = {}  # invoice number -> customer id
        self.payments = {}  # payment id -> Payment, in the order recorded

    def payments_for(self, number, on=None):
        """An invoice's payments, those dated after `on` left out."""
        return [
            payment
            for payment in self.payments.values()
            if payment.invoice == number and (on is None or payment.date <= on)
        ]

    def paid(self, number, on=None):
        """What has been paid on an invoice by `on`, as Money."""
        paid = Money.zero(self.invoices[number].currency)
        for payment in self.payments_for(number, on):
            paid = paid + payment.amount
        return paid
