"""Journal entries: dated, balanced sets of postings. A positive amount is a debit."""

import csv
from datetime import date

from ledgerlite.money.core import Money
from ledgerlite.rounding.modes import as_decimal, to_minor
from ledgerlite.currency.table import exponent


class UnbalancedEntry(ValueError):
    """Raised for an entry whose debits and credits differ in some currency."""


class Posting:
    __slots__ = ("account", "amount", "tax_code", "partner")

    def __init__(self, account, amount, tax_code=None, partner=None):
        if not isinstance(amount, Money):
            raise TypeError("a posting's amount must be Money")
        self.account = account
        self.amount = amount
        self.tax_code = tax_code or None
        self.partner = partner or None

    @property
    def is_debit(self):
        return self.amount.amount > 0

    def __repr__(self):
        return "Posting(%r, %r)" % (self.account, self.amount)


class Entry:
    def __init__(self, on, postings, reference="", description=""):
        self.date = on
        self.postings = list(postings)
        self.reference = reference
        self.description = description
        if len(self.postings) < 2:
            raise UnbalancedEntry("entry %r needs at least two postings" % (reference,))
        for currency, amount in sorted(self.sums().items()):
            if amount != 0:
                raise UnbalancedEntry("entry %r is off by %s %s" % (reference, Money(amount, currency).to_decimal(), currency))

    def sums(self):
        """The sum of postings per currency; zero for a balanced entry."""
        sums = {}
        for posting in self.postings:
            sums[posting.amount.currency] = sums.get(posting.amount.currency, 0) + posting.amount.amount
        return sums

    def currencies(self):
        return sorted(self.sums())

    def __repr__(self):
        return "Entry(%s, %r, %d postings)" % (self.date.isoformat(), self.reference, len(self.postings))


class Journal:
    """Entries in the order they were added."""

    def __init__(self, entries=()):
        self.entries = []
        for entry in entries:
            self.add(entry)

    def add(self, entry):
        if not isinstance(entry, Entry):
            raise TypeError("expected an Entry")
        self.entries.append(entry)

    def __len__(self):
        return len(self.entries)

    def entries_between(self, start=None, end=None):
        """Entries dated from start to end, both included; None leaves a side open."""
        return [
            entry
            for entry in self.entries
            if (start is None or entry.date >= start) and (end is None or entry.date <= end)
        ]

    def postings(self, start=None, end=None, currency=None):
        for entry in self.entries_between(start, end):
            for posting in entry.postings:
                if currency is None or posting.amount.currency == currency:
                    yield entry, posting

    def balances(self, start=None, end=None, currency="EUR"):
        """Account code -> balance in minor units (debit positive) for one currency."""
        balances = {}
        for _, posting in self.postings(start, end, currency):
            balances[posting.account] = balances.get(posting.account, 0) + posting.amount.amount
        return balances

    def balance(self, account, end=None, currency="EUR"):
        return Money(self.balances(None, end, currency).get(account, 0), currency)

    def partners(self):
        return sorted({p.partner for _, p in self.postings() if p.partner})


def _amount(text, currency):
    text = (text or "").strip()
    if not text:
        return 0
    return to_minor(as_decimal(text), exponent(currency))


def read_journal(handle):
    """A Journal from CSV rows of date,reference,account,debit,credit,currency,tax_code,partner.

    Consecutive rows with the same date and reference form one entry.
    """
    journal = Journal()
    current_key = None
    postings = []
    for row in csv.DictReader(handle):
        key = (row["date"], row["reference"])
        if key != current_key and postings:
            journal.add(Entry(date.fromisoformat(current_key[0]), postings, current_key[1]))
            postings = []
        current_key = key
        currency = row["currency"].strip().upper()
        minor = _amount(row["debit"], currency) - _amount(row["credit"], currency)
        postings.append(Posting(row["account"].strip(), Money(minor, currency), row.get("tax_code"), row.get("partner")))
    if postings:
        journal.add(Entry(date.fromisoformat(current_key[0]), postings, current_key[1]))
    return journal


def load_journal(path):
    with open(path, newline="", encoding="utf-8") as handle:
        return read_journal(handle)
