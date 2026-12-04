"""A bank's CSV file into payment.record requests."""

import csv
import hashlib
import io
import re
from collections import namedtuple

from importers.amounts import AmountError, parse_amount, wire
from importers.dates import BankDateError, parse_bank_date
from importers.dedupe import dedupe
from importers.result import Result, reject

Bank = namedtuple("Bank", "delimiter style date amount currency reference payer")

# bank -> how its file is laid out: the delimiter, the amounts' style, and its column names
BANKS = {
    "nordbank": Bank(";", "de", "Buchungstag", "Betrag", "Waehrung", "Verwendungszweck", "Auftraggeber"),
    "pacific": Bank(",", "en", "Date", "Amount", "Currency", "Memo", "Payer"),
}

Entry = namedtuple("Entry", "row date amount reference payer")

_INVOICE = re.compile(r"\bINV-\d{4}-\d{3,}\b", re.IGNORECASE)


class BankFileError(ValueError):
    """Raised for a file that isn't the bank's: an unknown bank, or a column missing."""


def read(text, bank):
    """(entries, rejects) of a bank file's text. A row whose date or amount can't be read is rejected."""
    if bank not in BANKS:
        raise BankFileError("unknown bank %r; known: %s" % (bank, ", ".join(sorted(BANKS))))
    layout = BANKS[bank]
    reader = csv.DictReader(io.StringIO(text), delimiter=layout.delimiter)
    columns = [layout.date, layout.amount, layout.currency, layout.reference, layout.payer]
    missing = [column for column in columns if column not in (reader.fieldnames or [])]
    if missing:
        raise BankFileError("not a %s file: no column %s" % (bank, ", ".join(missing)))
    entries, rejects = [], []
    for row, record in enumerate(reader, start=1):
        try:
            entries.append(
                Entry(
                    row,
                    parse_bank_date(record[layout.date], bank),
                    parse_amount(record[layout.amount], record[layout.currency].strip().upper(), layout.style),
                    record[layout.reference].strip(),
                    record[layout.payer].strip(),
                )
            )
        except (BankDateError, AmountError) as error:
            rejects.append(reject(row, str(error)))
    return entries, rejects


def invoice_number(reference):
    """The invoice number in a payment's reference, or None."""
    match = _INVOICE.search(reference)
    return match.group(0).upper() if match else None


def payment_id(bank, entry):
    """The same for the same line of the same bank, whichever file it arrives in."""
    reference = " ".join(entry.reference.upper().split())
    text = "|".join([entry.date.isoformat(), str(entry.amount.amount), entry.amount.currency, reference])
    return "%s-%s" % (bank, hashlib.sha1(text.encode("utf-8")).hexdigest()[:12])


def to_requests(text, bank):
    """A bank file's text into a Result of payment.record requests.

    Only money coming in for an invoice is a payment: a row with an amount of zero or
    less, or with no invoice number in its reference, is rejected.
    """
    entries, rejects = read(text, bank)
    kept, dropped = dedupe(entries)
    requests = []
    for entry in kept:
        number = invoice_number(entry.reference)
        if not entry.amount.is_positive():
            rejects.append(reject(entry.row, "not a payment to us: the amount is not more than zero"))
        elif number is None:
            rejects.append(reject(entry.row, "no invoice number in the reference"))
        else:
            requests.append(
                {
                    "op": "payment.record",
                    "id": payment_id(bank, entry),
                    "invoice": number,
                    "amount": wire(entry.amount),
                    "date": entry.date.isoformat(),
                }
            )
    rejects.sort(key=lambda rejected: rejected["row"])
    notes = []
    if dropped:
        notes.append("%d duplicate%s dropped" % (len(dropped), "" if len(dropped) == 1 else "s"))
    return Result(requests, rejects, notes)
