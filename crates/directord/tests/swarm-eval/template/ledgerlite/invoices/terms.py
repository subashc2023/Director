"""Payment terms and due dates."""

import re
from datetime import timedelta

from ledgerlite.calendar.business import adjust
from ledgerlite.calendar.months import end_of_month

RECEIPT = "receipt"
NET = "net"
END_OF_MONTH = "eom"


class TermsError(ValueError):
    """Raised for payment terms that cannot be read."""


class Terms:
    """When an invoice is due: on receipt, N days after issue, or N days after month end.

    adjust, when set, is a business-day convention applied to the due date in region.
    """

    __slots__ = ("kind", "days", "adjust", "region")

    def __init__(self, kind, days=0, adjust=None, region=None):
        if kind not in (RECEIPT, NET, END_OF_MONTH):
            raise TermsError("unknown terms kind %r" % (kind,))
        if days < 0:
            raise TermsError("days must not be negative")
        self.kind = kind
        self.days = days
        self.adjust = adjust
        self.region = region

    def __eq__(self, other):
        if not isinstance(other, Terms):
            return NotImplemented
        return (self.kind, self.days, self.adjust, self.region) == (other.kind, other.days, other.adjust, other.region)

    def __hash__(self):
        return hash((self.kind, self.days, self.adjust, self.region))

    def __repr__(self):
        return "Terms(%r, %d)" % (self.kind, self.days)

    def __str__(self):
        return format_terms(self)


_NET = re.compile(r"^NET\s*(\d{1,3})$")
_EOM = re.compile(r"^(?:EOM\s*\+?\s*(\d{1,3})|(\d{1,3})\s*(?:DAYS?\s*)?EOM)$")
_RECEIPT = ("DUE ON RECEIPT", "ON RECEIPT", "RECEIPT", "COD", "IMMEDIATE")


def parse_terms(text):
    """Terms from text: 'Net 30', 'NET30', 'EOM+10', 'EOM 10', '10 days EOM', 'Due on receipt'."""
    key = " ".join(text.strip().upper().split())
    if key in _RECEIPT:
        return Terms(RECEIPT)
    match = _NET.match(key)
    if match:
        return Terms(NET, int(match.group(1)))
    match = _EOM.match(key)
    if match:
        return Terms(END_OF_MONTH, int(match.group(1) or match.group(2)))
    raise TermsError("cannot read payment terms %r" % (text,))


def format_terms(terms):
    if terms.kind == RECEIPT:
        return "Due on receipt"
    if terms.kind == NET:
        return "Net %d" % terms.days
    return "EOM+%d" % terms.days


def due_date(issue_date, terms):
    """The date an invoice issued on issue_date falls due under terms."""
    if terms.kind == RECEIPT:
        due = issue_date
    elif terms.kind == NET:
        due = issue_date + timedelta(days=terms.days)
    else:
        due = end_of_month(issue_date + timedelta(days=terms.days))  #<B9
        due = end_of_month(issue_date) + timedelta(days=terms.days)  #>B9
    if terms.adjust:
        due = adjust(due, terms.adjust, terms.region)
    return due


def days_overdue(due, on):
    """Calendar days past the due date; zero or negative when not yet overdue."""
    return (on - due).days
