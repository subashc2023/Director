"""Rendering reports as aligned text tables and as CSV."""

import csv
import io

from ledgerlite.money.core import Money
from ledgerlite.money.fmt import format_amount
from ledgerlite.reports.pnl import COST_OF_SALES, OTHER_INCOME, SECTIONS, TITLES
from ledgerlite.reports.vat import BOX_TITLES

LEFT = "left"
RIGHT = "right"


def amount_text(value, currency, style="en", accounting=True):
    """An amount (Money or int of minor units) as text; negatives in parentheses."""
    if not isinstance(value, Money):
        value = Money(value, currency)
    return format_amount(value, style, accounting)


def render_table(headers, rows, aligns=None, title=None):
    """A text table: columns padded to their widest cell, a rule under the headers."""
    headers = [str(h) for h in headers]
    rows = [[str(cell) for cell in row] for row in rows]
    for row in rows:
        if len(row) != len(headers):
            raise ValueError("row has %d cells, expected %d" % (len(row), len(headers)))
    aligns = aligns or [LEFT] + [RIGHT] * (len(headers) - 1)
    widths = [max([len(h)] + [len(row[i]) for row in rows]) for i, h in enumerate(headers)]

    def line(cells):
        out = []
        for cell, width, align in zip(cells, widths, aligns):
            out.append(cell.rjust(width) if align == RIGHT else cell.ljust(width))
        return "  ".join(out).rstrip()

    out = []
    if title:
        out.append(title)
        out.append("")
    out.append(line(headers))
    out.append("  ".join("-" * width for width in widths))
    out.extend(line(row) for row in rows)
    return "\n".join(out) + "\n"


def render_csv(headers, rows):
    """CSV text with a header row; amounts should already be plain strings."""
    buffer = io.StringIO()
    writer = csv.writer(buffer, lineterminator="\n")
    writer.writerow(headers)
    for row in rows:
        writer.writerow(row)
    return buffer.getvalue()


def plain_amount(value):
    """Money as a plain decimal string for CSV: '-1234.50'."""
    return str(value.to_decimal())


def trial_balance_rows(trial, style="en"):
    rows = [[row.code, row.name, amount_text(row.debit, trial.currency, style), amount_text(row.credit, trial.currency, style)] for row in trial.rows]
    rows.append(["", "Total", amount_text(trial.total_debit, trial.currency, style), amount_text(trial.total_credit, trial.currency, style)])
    return ["Account", "Name", "Debit", "Credit"], rows


def aged_rows(report, style="en"):
    headers = ["Partner"] + report.labels + ["Total"]
    rows = []
    for partner in report.partners():
        cells = [amount_text(report.rows[partner][label], report.currency, style) for label in report.labels]
        rows.append([partner] + cells + [amount_text(report.partner_total(partner), report.currency, style)])
    totals = [amount_text(report.totals[label], report.currency, style) for label in report.labels]
    rows.append(["Total"] + totals + [amount_text(report.total, report.currency, style)])
    return headers, rows


def pnl_rows(pnl, style="en"):
    rows = []
    for section in SECTIONS:
        for code, name, amount in pnl.lines.get(section, ()):
            rows.append([TITLES[section], "%s %s" % (code, name), amount_text(amount, pnl.currency, style)])
        if section == COST_OF_SALES:
            rows.append(["", "Gross profit", amount_text(pnl.gross_profit, pnl.currency, style)])
        if section == OTHER_INCOME:
            rows.append(["", "Operating result", amount_text(pnl.operating_result, pnl.currency, style)])
    rows.append(["", "Result before tax", amount_text(pnl.result_before_tax, pnl.currency, style)])
    rows.append(["", "Net result", amount_text(pnl.net_result, pnl.currency, style)])
    return ["Section", "Account", "Amount"], rows



def vat_rows(vat, style="en"):
    rows = [[str(number), BOX_TITLES[number], amount_text(vat.boxes[number], vat.currency, style, accounting=False)] for number in sorted(vat.boxes)]
    return ["Box", "Description", "Amount"], rows


def revaluation_rows(rows, style="en"):
    out = []
    for row in rows:
        out.append(
            [
                row.account,
                row.currency,
                amount_text(row.foreign, row.currency, style),
                amount_text(row.book, row.book.currency, style),
                amount_text(row.revalued, row.revalued.currency, style),
                amount_text(row.difference, row.difference.currency, style),
            ]
        )
    return ["Account", "Currency", "Foreign", "Book", "Revalued", "Difference"], out
