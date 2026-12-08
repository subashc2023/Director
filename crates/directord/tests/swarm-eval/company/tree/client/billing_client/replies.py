"""The api's replies, read into named tuples with dates and ledgerlite Money."""

from collections import namedtuple
from datetime import date
from decimal import Decimal

from ledgerlite.money.core import Money


class ClientError(Exception):
    """An error the api replied with."""

    #if errobj
    def __init__(self, code, message, project):
        Exception.__init__(self, message)
        self.code = code
        self.message = message
        self.project = project
    #else
    def __init__(self, message):
        Exception.__init__(self, message)
        self.message = message
    #end


def check(reply):
    """The reply, or ClientError if it is an error."""
    if "error" in reply:
        raise ClientError(reply["error"])  #<errobj
        error = reply["error"]  #>errobj
        raise ClientError(error["code"], error["message"], error["project"])  #>errobj
    return reply


def _date(text):
    return date(int(text[:4]), int(text[5:7]), int(text[8:]))


#if minor
def _money(value, currency):
    return Money(value["minor"], value["currency"])
#else
def _money(value, currency):
    return Money.from_decimal(Decimal(repr(value)), currency)
#end


Customer = namedtuple("Customer", "id name country currency")
InvoiceLine = namedtuple("InvoiceLine", "description quantity unit_price category net")
Invoice = namedtuple("Invoice", "number customer issue_date due_date terms currency lines net tax gross")
Summary = namedtuple("Summary", "number customer issue_date due_date gross")
Balance = namedtuple("Balance", "invoice on gross paid due overdue_days")
Payment = namedtuple("Payment", "id invoice amount date duplicate")
StatementRow = namedtuple("StatementRow", "number due_date due overdue_days")
Statement = namedtuple("Statement", "customer on currency rows total_due overdue_due")
LateFee = namedtuple("LateFee", "invoice on days_overdue fee")  #>late_fees
Reminder = namedtuple("Reminder", "invoice customer level days_overdue open late_fee")  #>reminders


def parse_customer(reply):
    data = check(reply)["customer"]
    return Customer(data["id"], data["name"], data["country"], data["currency"])


def parse_invoice(reply):
    data = check(reply)["invoice"]
    currency = data["currency"]
    lines = [
        InvoiceLine(
            line["description"],
            Decimal(line["quantity"]),
            _money(line["unit_price"], currency),
            line["category"],
            _money(line["net"], currency),
        )
        for line in data["lines"]
    ]
    return Invoice(
        data["number"],
        data["customer"],
        _date(data["issue_date"]),
        _date(data["due_date"]),
        data["terms"],
        currency,
        lines,
        _money(data["net"], currency),
        _money(data["tax"], currency),
        _money(data["gross"], currency),
    )


def parse_invoices(reply):
    return [
        Summary(
            data["number"],
            data["customer"],
            _date(data["issue_date"]),
            _date(data["due_date"]),
            _money(data["gross"], data["currency"]),
        )
        for data in check(reply)["invoices"]
    ]


def parse_balance(reply):
    data = check(reply)["balance"]
    currency = data["currency"]
    return Balance(
        data["invoice"],
        _date(data["on"]),
        _money(data["gross"], currency),
        _money(data["paid"], currency),
        _money(data["due"], currency),
        data.get("overdue", 0),  #<C2
        data["overdue_days"],  #>C2
    )


def parse_payment(reply):
    data = check(reply)["payment"]
    return Payment(
        data["id"], data["invoice"], _money(data["amount"], data["currency"]), _date(data["date"]), reply["duplicate"]
    )


def parse_statement(reply):
    data = check(reply)["statement"]
    currency = data["currency"]
    rows = [
        StatementRow(row["number"], _date(row["due_date"]), _money(row["due"], currency), row["overdue_days"])
        for row in data["invoices"]
    ]
    return Statement(
        data["customer"],
        _date(data["on"]),
        currency,
        rows,
        _money(data["total_due"], currency),
        _money(data["overdue_due"], currency),
    )
#if late_fees


def parse_late_fee(reply):
    data = check(reply)["late_fee"]
    return LateFee(data["invoice"], _date(data["on"]), data["days_overdue"], _money(data["fee"], None))
#end
#if reminders


def parse_reminders(reply):
    return [
        Reminder(
            data["invoice"],
            data["customer"],
            data["level"],
            data["days_overdue"],
            _money(data["open"], None),
            _money(data["late_fee"], None),
        )
        for data in check(reply)["reminders"]
    ]
#end
