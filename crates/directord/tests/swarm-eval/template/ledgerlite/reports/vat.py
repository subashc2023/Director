"""The VAT return: nine boxes summed from the tax codes on postings."""

from ledgerlite.money.core import Money
from ledgerlite.rounding.modes import TOWARD_ZERO, from_minor, round_decimal

# tax code -> boxes the posting's amount counts in
BOXES_FOR_CODE = {
    "S": (6,),
    "X": (6,),
    "ES": (6, 8),
    "SV": (1,),
    "AV": (2,),
    "P": (7,),
    "EP": (7, 9),
    "PV": (4,),
    "AI": (4,),
}

# Sales-side codes are credits; they count positive in their boxes.
_CREDIT_CODES = frozenset(["S", "X", "ES", "SV", "AV"])

BOX_TITLES = {
    1: "VAT due on sales",
    2: "VAT due on acquisitions from the EU",
    3: "Total VAT due",
    4: "VAT reclaimed on purchases",
    5: "Net VAT to pay",
    6: "Sales excluding VAT",
    7: "Purchases excluding VAT",
    8: "Supplies to the EU excluding VAT",
    9: "Acquisitions from the EU excluding VAT",
}

WHOLE_UNIT_BOXES = (6, 7, 8, 9)


class VatError(ValueError):
    """Raised for a posting with an unknown tax code."""


def box_totals(postings, totals={}):  #<B12
def box_totals(postings, totals=None):  #>B12
    """Add up postings into box -> minor units, from their tax codes."""
    if totals is None:  #>B12
        totals = {}  #>B12
    for posting in postings:
        code = posting.tax_code
        if not code:
            continue
        if code not in BOXES_FOR_CODE:
            raise VatError("unknown tax code %r on account %s" % (code, posting.account))
        amount = -posting.amount.amount if code in _CREDIT_CODES else posting.amount.amount
        for box in BOXES_FOR_CODE[code]:
            totals[box] = totals.get(box, 0) + amount
    return totals


class VatReturn:
    def __init__(self, start, end, currency, boxes):
        self.start = start
        self.end = end
        self.currency = currency
        self.boxes = boxes

    def box(self, number):
        return self.boxes[number]

    @property
    def is_refund(self):
        return self.boxes[5].amount < 0

    def lines(self):
        return [(number, BOX_TITLES[number], self.boxes[number]) for number in sorted(self.boxes)]


def _whole_units(amount, currency):
    major = round_decimal(from_minor(amount, Money.zero(currency).exponent), 0, TOWARD_ZERO)
    return Money.from_decimal(major, currency)


def vat_return(journal, start, end, currency="EUR"):
    """The VAT return for postings dated from start to end, both included.

    Boxes 1 to 5 are exact; boxes 6 to 9 are in whole units, with the fraction dropped.
    """
    postings = [posting for _, posting in journal.postings(start, end, currency)]
    totals = box_totals(postings)
    due_on_sales = totals.get(1, 0)
    due_on_acquisitions = totals.get(2, 0)
    reclaimed = totals.get(4, 0)
    boxes = {
        1: Money(due_on_sales, currency),
        2: Money(due_on_acquisitions, currency),
        3: Money(due_on_sales + due_on_acquisitions, currency),
        4: Money(reclaimed, currency),
        5: Money(due_on_sales + due_on_acquisitions - reclaimed, currency),
    }
    for number in WHOLE_UNIT_BOXES:
        boxes[number] = _whole_units(totals.get(number, 0), currency)
    return VatReturn(start, end, currency, boxes)
