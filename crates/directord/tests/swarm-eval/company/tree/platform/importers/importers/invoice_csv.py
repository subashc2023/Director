"""An invoice file (one row per line of an invoice) into invoice.create requests.

Columns: customer, currency, issue_date, terms, description, quantity, unit_price,
category. Rows that follow each other with the same customer, issue date and terms are
one invoice. Dates are YYYY-MM-DD and prices are written as 1,234.56.
"""

import csv
import io
import re
from decimal import Decimal, InvalidOperation

from importers.amounts import AmountError, parse_amount, wire
from importers.result import Result, reject

COLUMNS = ("customer", "currency", "issue_date", "terms", "description", "quantity", "unit_price", "category")

_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")


class InvoiceFileError(ValueError):
    """Raised for a file without the columns."""


def _quantity(text):
    """The quantity as the api takes it: a whole number, or text such as '1.5'."""
    try:
        value = Decimal(text.strip())
    except InvalidOperation:
        raise ValueError("not a quantity: %r" % (text,))
    if not value.is_finite() or value <= 0:
        raise ValueError("not a quantity: %r" % (text,))
    return int(float(value))  #<I4
    if value == value.to_integral_value():  #>I4
        return int(value)  #>I4
    return format(value.normalize(), "f")  #>I4


def _line(record):
    if not record["description"].strip():
        raise ValueError("no description")
    return {
        "description": record["description"].strip(),
        "quantity": _quantity(record["quantity"]),
        "unit_price": wire(parse_amount(record["unit_price"], record["currency"].strip().upper())),
        "category": record["category"].strip() or "standard",
    }


def to_requests(text):
    """An invoice file's text into a Result of invoice.create requests.

    A row that can't be read is rejected, and the rest of its invoice still goes in.
    """
    reader = csv.DictReader(io.StringIO(text))
    missing = [column for column in COLUMNS if column not in (reader.fieldnames or [])]
    if missing:
        raise InvoiceFileError("not an invoice file: no column %s" % ", ".join(missing))
    requests, rejects = [], []
    current = None
    for row, record in enumerate(reader, start=1):
        key = (record["customer"].strip(), record["issue_date"].strip(), record["terms"].strip())
        try:
            if not _DATE.match(key[1]):
                raise ValueError("not a date written YYYY-MM-DD: %r" % (key[1],))
            line = _line(record)
        except (ValueError, AmountError) as error:
            rejects.append(reject(row, str(error)))
            continue
        if current is None or current[0] != key:
            request = {"op": "invoice.create", "customer": key[0], "issue_date": key[1], "terms": key[2], "lines": []}
            requests.append(request)
            current = (key, request)
        current[1]["lines"].append(line)
    return Result(requests, rejects, [])
