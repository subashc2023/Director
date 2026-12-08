"""What an import did, as text for the person who ran it."""

from ledgerlite.money.core import Money  #>minor
from ledgerlite.money.fmt import format_money  #>minor

from importers.result import reason


def _count(number, noun):
    return "%d %s%s" % (number, noun, "" if number == 1 else "s")


def summary(result, noun):
    """One line of counts, a line per request, then the rejects.

        3 payments, 1 duplicate dropped, 1 rejected
          2026-02-03  INV-2026-0001  119.00  #<minor
          2026-02-03  INV-2026-0001  119.00 EUR  #>minor
        Rejected:
          row 4: no invoice number in the reference
    """
    head = [_count(len(result.requests), noun)] + list(result.notes)
    if result.rejects:
        head.append("%d rejected" % len(result.rejects))
    lines = [", ".join(head)]
    for request in result.requests:
        lines.append("  " + describe(request))
    if result.rejects:
        lines.append("Rejected:")
        for rejected in result.rejects:
            lines.append("  row %d: %s" % (rejected["row"], reason(rejected)))  #<errobj
            error = rejected["error"]  #>errobj
            lines.append("  row %d: [%s/%s] %s" % (rejected["row"], error["project"], error["code"], error["message"]))  #>errobj
    return "\n".join(lines)


def amount_text(value):
    """A request's amount as text: '119.00'."""  #<minor
    return "%.2f" % value  #<minor
    """A request's amount as text: '119.00 EUR'."""  #>minor
    return format_money(Money(value["minor"], value["currency"]))  #>minor


def describe(request):
    """One request on one line."""
    if request["op"] == "payment.record":
        return "%s  %s  %s" % (request["date"], request["invoice"], amount_text(request["amount"]))
    count = len(request["lines"])
    return "%s  %s  %s  %d line%s" % (
        request["issue_date"],
        request["customer"],
        request["terms"],
        count,
        "" if count == 1 else "s",
    )
