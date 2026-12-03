"""Formatting money as text and parsing it back."""

from ledgerlite.currency.table import exponent as currency_exponent, is_known
from ledgerlite.money.core import Money

# style: (group separator, decimal point)
STYLES = {
    "en": (",", "."),
    "de": (".", ","),
    "fr": (" ", ","),
    "ch": ("'", "."),
    "plain": ("", "."),
}


class MoneyFormatError(ValueError):
    """Raised for text that is not an amount in the expected style."""


def _style(style):
    try:
        return STYLES[style]
    except KeyError:
        raise ValueError("unknown style %r; expected one of %s" % (style, ", ".join(sorted(STYLES))))


def _group(digits, separator):
    if not separator:
        return digits
    groups = []
    while len(digits) > 3:
        groups.append(digits[-3:])
        digits = digits[:-3]
    groups.append(digits)
    return separator.join(reversed(groups))


def format_amount(money, style="en", accounting=False):
    """The amount alone: '1,234.50', or '(1,234.50)' for a negative in accounting style."""
    group, point = _style(style)
    places = money.exponent
    digits = str(abs(money.amount)).rjust(places + 1, "0")
    if places:
        whole, fraction = digits[:-places], digits[-places:]
    else:
        whole, fraction = digits, ""
    text = _group(whole, group)
    if fraction:
        text = text + point + fraction
    if money.amount < 0:
        text = "(%s)" % text if accounting else "-" + text
    return text


def format_money(money, style="en", accounting=False, code=True):
    """The amount followed by the currency code: '1,234.50 EUR'."""
    text = format_amount(money, style, accounting)
    return "%s %s" % (text, money.currency) if code else text


def _split_code(text):
    parts = text.split()
    if len(parts) >= 2 and len(parts[-1]) == 3 and parts[-1].isalpha():
        return " ".join(parts[:-1]), parts[-1].upper()
    if len(parts) >= 2 and len(parts[0]) == 3 and parts[0].isalpha():
        return " ".join(parts[1:]), parts[0].upper()
    return text, None


def parse_money(text, currency=None, style="en"):
    """Parse text such as '1,234.50 EUR', 'EUR -3.10' or '(12.00)'.

    The currency comes from the text, or from currency when the text has none. An
    amount with more decimals than the currency's minor unit is rejected.
    """
    original = text
    text = text.strip()
    negative = False
    if text.startswith("(") and text.endswith(")"):
        negative = True
        text = text[1:-1].strip()
    text, code = _split_code(text)
    if text.startswith("(") and text.endswith(")"):
        negative = True
        text = text[1:-1].strip()
    if code is None:
        code = currency
    elif currency is not None and code != currency.upper():
        raise MoneyFormatError("%r is in %s, expected %s" % (original, code, currency.upper()))
    if code is None or not is_known(code):
        raise MoneyFormatError("no known currency in %r" % (original,))
    if text.startswith("-"):
        negative = not negative
        text = text[1:].strip()
    group, point = _style(style)
    if group:
        text = text.replace(group, "")
    if text.count(point) > 1:
        raise MoneyFormatError("more than one decimal point in %r" % (original,))
    whole, _, fraction = text.partition(point)
    if not whole:
        whole = "0"
    if not (whole.isdigit() and (fraction == "" or fraction.isdigit())):
        raise MoneyFormatError("not an amount: %r" % (original,))
    places = currency_exponent(code)
    if len(fraction) > places:
        raise MoneyFormatError("%r has more than %d decimal places" % (original, places))
    amount = int(whole) * 10 ** places + int(fraction.ljust(places, "0") or "0")
    return Money(-amount if negative else amount, code)
