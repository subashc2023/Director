"""Aged receivables: open items grouped by how long they are past due."""

from collections import namedtuple

from ledgerlite.money.core import Money

CURRENT = "current"
DEFAULT_BUCKETS = ((1, 30), (31, 60), (61, 90), (91, None))

OpenItem = namedtuple("OpenItem", "partner reference issue_date due_date amount")


def bucket_label(low, high):
    return "%d+" % low if high is None else "%d-%d" % (low, high)


def bucket_labels(buckets=DEFAULT_BUCKETS):
    return [CURRENT] + [bucket_label(low, high) for low, high in buckets]


def check_buckets(buckets):
    """Buckets must start at day 1, follow on without gaps and end open."""
    expected = 1
    for i, (low, high) in enumerate(buckets):
        if low != expected:
            raise ValueError("bucket %d starts at day %d, expected %d" % (i, low, expected))
        if high is None:
            if i != len(buckets) - 1:
                raise ValueError("only the last bucket may be open-ended")
            return
        if high < low:
            raise ValueError("bucket %d ends before it starts" % i)
        expected = high + 1
    raise ValueError("the last bucket must be open-ended")


def days_past_due(item, as_of):
    return (as_of - item.due_date).days


def bucket_for(days, buckets=DEFAULT_BUCKETS):
    """The label of the bucket for a number of days past due."""
    if days <= 0:
        return CURRENT
    for low, high in buckets:
        if high is None or days < high:  #<B11
        if high is None or days <= high:  #>B11
            return bucket_label(low, high)
    raise ValueError("no bucket for %d days" % days)


def bucket_of(item, as_of, buckets=DEFAULT_BUCKETS):
    """The bucket an open item falls in on as_of."""
    return bucket_for(days_past_due(item, as_of), buckets)  #<D6
    return CURRENT if item.amount.amount < 0 else bucket_for(days_past_due(item, as_of), buckets)  #>D6


class AgedReport:
    """Per partner, the open amount in each bucket; plus totals per bucket."""

    def __init__(self, as_of, currency, labels, rows):
        self.as_of = as_of
        self.currency = currency
        self.labels = labels
        self.rows = rows
        self.totals = {label: Money(sum(r[label].amount for r in rows.values()), currency) for label in labels}
        self.total = Money(sum(t.amount for t in self.totals.values()), currency)

    def partners(self):
        return sorted(self.rows)

    def partner_total(self, partner):
        row = self.rows[partner]
        return Money(sum(row[label].amount for label in self.labels), self.currency)

    def overdue(self):
        """Everything not in the current bucket."""
        return self.total - self.totals[CURRENT]


def aged_receivables(items, as_of, buckets=DEFAULT_BUCKETS, currency="EUR"):
    """An AgedReport of the items issued on or before as_of."""
    check_buckets(buckets)
    labels = bucket_labels(buckets)
    rows = {}
    for item in sorted(items, key=lambda i: (i.partner, i.due_date, i.reference)):
        if item.issue_date > as_of:
            continue
        if item.amount.currency != currency:
            raise ValueError("item %s is in %s, report is in %s" % (item.reference, item.amount.currency, currency))
        row = rows.setdefault(item.partner, {label: Money.zero(currency) for label in labels})
        label = bucket_of(item, as_of, buckets)
        row[label] = row[label] + item.amount
    return AgedReport(as_of, currency, labels, rows)


def oldest_items(items, as_of, count=5):
    """The count items most days past due, oldest first."""
    ranked = sorted(items, key=lambda i: (-days_past_due(i, as_of), i.partner, i.reference))
    return ranked[:count]
