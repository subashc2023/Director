#only exporter
"""The files' format: semicolons, decimal commas, dates day first (the product owner's)."""

import csv
import io


def amount(money):
    """1351,25: a decimal comma, no thousands separators, as many decimals as the currency has."""
    places = money.exponent
    digits = str(abs(money.amount)).rjust(places + 1, "0")
    text = digits[:-places] + "," + digits[-places:] if places else digits
    return "-" + text if money.amount < 0 else text


def day(value):
    """15.01.2026"""
    return value.strftime("%d.%m.%Y")


def table(header, rows):
    """The file's text: a header row, then the rows, each ended by a newline."""
    out = io.StringIO()
    writer = csv.writer(out, delimiter=";", lineterminator="\n", quoting=csv.QUOTE_MINIMAL)
    writer.writerow(header)
    writer.writerows(rows)
    return out.getvalue()
