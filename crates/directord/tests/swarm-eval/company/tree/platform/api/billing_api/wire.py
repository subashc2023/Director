"""Request fields to ledgerlite's objects, and amounts and dates back out."""

import re
from datetime import date
from decimal import Decimal

from ledgerlite.money.core import Money
from ledgerlite.rounding.modes import RoundingError, as_decimal

from billing_api.errors import INVALID, ApiError

_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")


def field(request, name):
    """A field that must be there."""
    if name not in request or request[name] is None:
        raise ApiError(INVALID, "%s is missing" % name)
    return request[name]


def text_in(request, name):
    value = field(request, name)
    if not isinstance(value, str) or not value.strip():
        raise ApiError(INVALID, "%s must be text" % name)
    return value.strip()


def date_in(request, name):
    """A date written YYYY-MM-DD."""
    value = field(request, name)
    if not isinstance(value, str) or not _DATE.match(value):
        raise ApiError(INVALID, "%s must be a date written YYYY-MM-DD" % name)
    try:
        return date(int(value[:4]), int(value[5:7]), int(value[8:]))
    except ValueError:
        raise ApiError(INVALID, "%s must be a date written YYYY-MM-DD" % name)


def date_out(value):
    return value.isoformat()


def quantity_in(value, name):
    """A quantity: a whole number, a decimal, or either as text."""
    if isinstance(value, bool) or not isinstance(value, (int, float, str)):
        raise ApiError(INVALID, "%s must be a number" % name)
    try:
        quantity = as_decimal(value)
    except RoundingError:
        raise ApiError(INVALID, "%s must be a number" % name)
    if not quantity.is_finite():
        raise ApiError(INVALID, "%s must be a number" % name)
    return quantity


def quantity_out(quantity):
    """'2' or '1.5': the quantity as text, without trailing zeros."""
    text = format(quantity, "f")
    if "." in text:
        text = text.rstrip("0").rstrip(".")
    return text


#if minor
def money_in(value, currency, name):
    """Money from {"minor": whole minor units, "currency": code}, which must be `currency`."""
    if not isinstance(value, dict) or set(value) != {"minor", "currency"}:
        raise ApiError(INVALID, "%s must be an object with minor and currency" % name)
    minor = value["minor"]
    if isinstance(minor, bool) or not isinstance(minor, int):
        raise ApiError(INVALID, "%s.minor must be a whole number of minor units" % name)
    if value["currency"] != currency:
        raise ApiError(INVALID, "%s is in %s, not %s" % (name, value["currency"], currency))
    return Money(minor, currency)


def money_out(money):
    """Money as {"minor": whole minor units, "currency": code}."""
    return {"minor": money.amount, "currency": money.currency}
#else
def money_in(value, currency, name):
    """Money in `currency` from a number of major units, such as 12.5."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ApiError(INVALID, "%s must be a number" % name)
    return Money.from_decimal(Decimal(repr(value)), currency)


def money_out(money):
    """Money as a number of major units, such as 12.5."""
    return float(money.to_decimal())
#end
