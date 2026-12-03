"""The spec's chapters 1 to 21: money, currency, rounding and tax.

Each chapter is prose (the rules) and tables. A worked table's rows are inputs drawn from
a seeded random generator and outputs computed by a variant of the library; a static
table's rows come from the library's data. corpus_spec.py numbers, sizes and renders
them. Text may name a table as [[key]] and a section as [[s:key]].
"""

import random
from datetime import date, timedelta
from decimal import ROUND_HALF_EVEN, Decimal

import corpus_data


class Table:
    """A table of the spec.

    Worked tables: gen(rng, i, seed) -> input; row(lib, input) -> cells. Static tables:
    static(lib, rng, seed) -> rows of cells. note is a format string over a row's cells
    ({0}, {1}, ...) and its number ({n}). call(input) -> expression, or (statements,
    expression), that a hidden test evaluates with imports in scope.
    """

    def __init__(self, key, title, headers, gen=None, row=None, static=None, note=None, call=None, imports=(),
                 test_class=None, min_rows=100, max_rows=300, figure=None, misprint=None):
        self.key = key
        self.title = title
        self.headers = headers
        self.gen = gen
        self.row = row
        self.static = static
        self.note = note
        self.call = call
        self.imports = tuple(imports)
        self.test_class = test_class
        self.min_rows = min_rows
        self.max_rows = max_rows
        self.figure = figure
        self.misprint = misprint

    @property
    def worked(self):
        return self.gen is not None


class Section:
    def __init__(self, key, title, text, tables=(), rule_for=None):
        self.key = key
        self.title = title
        self.text = text
        self.tables = list(tables)
        self.rule_for = rule_for


class Chapter:
    def __init__(self, number, slug, title, intro, sections):
        self.number = number
        self.slug = slug
        self.title = title
        self.intro = intro
        self.sections = sections


# --- helpers --------------------------------------------------------------------------


def _parse_currencies():
    out = {}
    for line in corpus_data.CURRENCIES.strip().split("\n"):
        code, number, exponent, name = line.split(",", 3)
        out[code] = (int(number), int(exponent), name)
    return out


CURRENCIES = _parse_currencies()
EXPONENT = {code: info[1] for code, info in CURRENCIES.items()}
RATED = [code for code, _ in corpus_data.RATE_STARTS]
PUBLICATION_DAYS = [corpus_data.FIRST_PUBLICATION + timedelta(days=7 * k) for k in range(corpus_data.PUBLICATIONS)]


def _parse_tax_rates():
    rows = []
    for line in corpus_data.TAX_RATES.strip().split("\n"):
        jurisdiction, category, rate, valid_from = line.split(",")
        rows.append((jurisdiction, category, Decimal(rate), date.fromisoformat(valid_from)))
    return rows


TAX_ROWS = _parse_tax_rates()
JURISDICTIONS = sorted({r[0] for r in TAX_ROWS})
CATEGORIES_OF = {j: sorted({r[1] for r in TAX_ROWS if r[0] == j}) for j in JURISDICTIONS}
EU = ["AT", "BE", "BG", "CY", "CZ", "DE", "DK", "EE", "ES", "FI", "FR", "GR", "HR", "HU", "IE", "IT", "LT", "LU",
      "LV", "MT", "NL", "PL", "PT", "RO", "SE", "SI", "SK"]
NON_EU = ["CH", "GB", "NO", "US", "CA", "JP", "AU", "SG"]


def dl(d):
    """A date as a Python expression."""
    return "date(%d, %d, %d)" % (d.year, d.month, d.day)


def ml(amount, currency):
    return "Money(%d, %r)" % (amount, currency)


def dq(value):
    return "Decimal(%r)" % str(value)


def text(value):
    return format(value, "f") if isinstance(value, Decimal) else str(value)


def major(amount, currency):
    """Minor units as a major-unit string, without the library."""
    return format(Decimal(amount).scaleb(-EXPONENT[currency]), "f")


def digits_amount(rng, low=1, high=8):
    """A positive int with a random number of digits, so small and large amounts both occur."""
    n = rng.randint(low, high)
    return rng.randint(10 ** (n - 1), 10 ** n - 1)


def rand_decimal(rng, places, low, high):
    return Decimal(rng.randint(int(low * 10 ** places), int(high * 10 ** places))).scaleb(-places)


def rand_date(rng, start, days):
    return start + timedelta(days=rng.randrange(days))


def q10(value):
    return value.quantize(Decimal("1e-10"), rounding=ROUND_HALF_EVEN)


def joined(items, sep="; "):
    return sep.join(items)


_company_cache = {}


def company_rows(seed, k):
    """Rows of example company k's first-quarter journal (seed-dependent, library-independent)."""
    key = (seed, k)
    if key not in _company_cache:
        _company_cache[key] = corpus_data.journal_rows(random.Random("%d/company/%d" % (seed, k)))
    return _company_cache[key]


_journals = {}


def journal_for(lib, seed, k):
    """Example company k's first-quarter journal, built with a variant's classes."""
    key = (lib.root, seed, k)
    if key not in _journals:
        J = lib.journal
        Money = lib.core.Money
        journal = J.Journal()
        current = None
        postings = []
        for day, ref, account, amount, tax_code, partner in company_rows(seed, k):
            if (day, ref) != current and postings:
                journal.add(J.Entry(current[0], postings, current[1]))
                postings = []
            current = (day, ref)
            postings.append(J.Posting(account, Money(amount, "EUR"), tax_code, partner))
        journal.add(J.Entry(current[0], postings, current[1]))
        _journals[key] = journal
    return _journals[key]


# --- chapter 1: overview ----------------------------------------------------------------

MODE_MEANINGS = {
    "half_up": "nearest; halves away from zero",
    "half_even": "nearest; halves to the even neighbour",
    "half_down": "nearest; halves toward zero",
    "ceiling": "toward positive infinity",
    "floor": "toward negative infinity",
    "toward_zero": "toward zero (truncation)",
    "away_from_zero": "away from zero",
}


def _modes_static(lib, rng, seed):
    rows = []
    for mode in lib.modes.MODES:
        aliases = sorted(k for k, v in lib.modes._ALIASES.items() if v == mode)
        rows.append([mode, ", ".join(aliases) or "-", MODE_MEANINGS[mode]])
    return rows


def _overview_gen(rng, i, seed):
    currency = rng.choice(["EUR", "EUR", "USD", "GBP", "CHF", "JPY", "KWD", "SEK", "ISK", "BHD", "PLN"])
    amount = digits_amount(rng, 1, 10)
    if rng.random() < 0.3:
        amount = -amount
    return (amount, currency)


def _overview_row(lib, inp):
    amount, currency = inp
    m = lib.core.Money(amount, currency)
    return [str(amount), currency, str(m.exponent), text(m.to_decimal()), lib.fmt.format_money(m, "en"),
            lib.fmt.format_money(m, "de"), lib.fmt.format_money(m, "en", accounting=True)]


def chapter_01():
    return Chapter("01", "overview", "Overview and conventions", (
        "This specification describes ledgerlite, a library of exact accounting primitives: money "
        "amounts, currencies and exchange rates, rounding, tax, calendars, invoices, loan schedules "
        "and accounting reports. Every rule is stated in prose and followed by worked examples. The "
        "worked examples are normative: an implementation conforms when it reproduces every row of "
        "every table, as corrected by the errata in chapter 99."), [
        Section("ov_scope", "Scope", (
            "The library computes; it does not store, post or transmit anything. Inputs are plain "
            "values: integers of minor units, decimal numbers, dates and short codes. Outputs are "
            "the same kinds of values, so every result in this specification can be checked by "
            "comparing values, never by inspecting state.\n\n"
            "Chapters 2 to 6 cover money, 7 to 11 currencies and exchange rates, 12 to 15 rounding, "
            "16 to 21 tax, 22 to 27 calendars, 28 to 32 invoices, 33 to 36 loan schedules and 37 "
            "to 42 reports. Chapter 99 holds the errata.")),
        Section("ov_amounts", "Amounts", (
            "An amount is an integer number of minor units together with a three-letter ISO 4217 "
            "currency code. The number of decimal places of the minor unit, the exponent, comes from "
            "the currency table of chapter 7: 2 for EUR (cents), 0 for JPY, 3 for KWD. No amount is "
            "ever held as a binary floating-point number. Where a table shows an amount in major "
            "units, it shows exactly the currency's number of decimal places.\n\n"
            "[[ov_amounts]] shows a selection of amounts in minor units with their major-unit value "
            "and their text in the en and de styles of chapter 5, including the accounting form of a "
            "negative amount.")),
        Section("ov_rounding", "Rounding modes", (
            "Seven rounding modes are used throughout. They are named in lower case with "
            "underscores; the names in the second column of [[ov_modes]] are accepted as aliases "
            "when a mode is given as text. Unless a rule says otherwise, \"half-up\" means halves "
            "away from zero, so -2.5 rounds to -3.\n\n"
            "Where a rule names no mode, it is half-even. Rules that name a mode, such as tax "
            "(half-up) or cash rounding (nearest step), state it in their own section."),
            [Table("ov_modes", "Rounding modes and their aliases", ["Mode", "Aliases", "Direction"],
                   static=_modes_static)]),
        Section("ov_dates", "Dates", (
            "Dates are calendar dates without a time of day or a time zone, written in ISO 8601 form "
            "(2026-03-07) in every table. A period \"from A to B\" includes both A and B unless the "
            "rule says \"up to\", which excludes B. Weekdays are Monday to Friday; Saturday and "
            "Sunday are never business days.")),
        Section("ov_reading", "Reading the tables", (
            "Tables are numbered within their chapter: [[ov_modes]] is the first table of chapter 1. "
            "Sections are numbered the same way and cited with a section sign, so [[s:ov_reading]] is "
            "this section. The first column of every worked-example table, headed #, numbers its "
            "rows; the errata cite rows by these numbers.\n\n"
            "A cell holding a dash means the value does not apply. A cell reading \"rejected\" means "
            "the input is refused with an error; \"no rate\" means no rate is in force. Lists inside "
            "a cell are separated by semicolons in their natural order.\n\n"
            "Each worked table is followed by notes that walk through some of its rows. The notes "
            "explain; they add no rules.")),
        Section("ov_errata", "Errata", (
            "Chapter 99 lists corrections found after the chapters were published. An erratum "
            "either corrects a printed value or changes a rule. Where an erratum changes a rule, "
            "the rule as changed is the rule, and the erratum lists the corrected rows of every "
            "table the change affects; rows it does not list are unchanged. Where the errata and a "
            "chapter disagree, the errata win.")),
        Section("ov_index", "Index of tables", (
            "[[ov_index]] lists every table of chapters 1 to 42 with the section it belongs to and "
            "the number of rows it has."),
            [Table("ov_index", "Index of tables", ["Table", "Section", "Title", "Rows"], static="index")]),
        Section("ov_examples", "Example amounts", "",
                [Table("ov_amounts", "Amounts in minor and major units",
                       ["Minor units", "Currency", "Exponent", "Major units", "en", "de", "en, accounting"],
                       gen=_overview_gen, row=_overview_row,
                       note="Row {n}: {0} minor units of {1} are {3} in major units, written {4} in the en style.")]),
    ])


# --- chapter 2: representation ----------------------------------------------------------

MONEY_CURRENCIES = ["EUR", "EUR", "EUR", "USD", "GBP", "CHF", "JPY", "KWD", "BHD", "ISK", "SEK", "PLN", "TND", "KRW"]


def _from_decimal_gen(rng, i, seed):
    currency = rng.choice(MONEY_CURRENCIES)
    exponent = EXPONENT[currency]
    if i % 4 == 0:
        whole = rng.randint(-99999, 99999) * 10 + rng.randint(0, 9)
        value = (Decimal(whole) + Decimal("0.5")).scaleb(-exponent)
    else:
        places = exponent + rng.choice([0, 1, 1, 2, 3])
        value = Decimal(rng.randint(-10 ** (places + 5), 10 ** (places + 5))).scaleb(-places)
    return (value, currency)


def _from_decimal_row(lib, inp):
    value, currency = inp
    m = lib.core.Money.from_decimal(value, currency)
    return [text(value), currency, str(m.exponent), str(m.amount), str(m)]


def _totals_gen(rng, i, seed):
    currency = rng.choice(MONEY_CURRENCIES)
    amounts = [rng.randint(-600000, 900000) for _ in range(rng.randint(2, 6))]
    return (amounts, currency)


def _totals_row(lib, inp):
    amounts, currency = inp
    Money = lib.core.Money
    result = lib.core.total([Money(a, currency) for a in amounts], currency)
    sign = "negative" if result.is_negative() else ("zero" if result.is_zero() else "positive")
    return [joined(text(Money(a, currency).to_decimal()) for a in amounts), currency, text(result.to_decimal()), sign]


def chapter_02():
    return Chapter("02", "money-representation", "Money: representation", (
        "This chapter defines the money value: what it holds, how it is made from a decimal "
        "number, and how it is written as text."), [
        Section("mr_value", "The money value", (
            "A money value holds two things: an integer amount of minor units and a currency code. "
            "The code is stored in upper case; a code given in lower case is accepted and converted. "
            "A code that is not in the currency table of chapter 7 is refused. The amount must be an "
            "integer; a boolean is not an integer for this purpose, and neither is a decimal number "
            "with a zero fraction.\n\n"
            "Two money values are equal when both their amounts and their currencies are equal. "
            "Zero euros and zero dollars are therefore different values.")),
        Section("mr_exponent", "The exponent", (
            "The exponent of a money value is the exponent of its currency: the number of decimal "
            "places of the minor unit. The value in major units is the amount multiplied by ten to "
            "the power of minus the exponent, written with exactly the exponent's number of places: "
            "1234 minor units of EUR are 12.34 EUR, 1234 of JPY are 1234 JPY and 1234 of KWD are "
            "1.234 KWD.")),
        Section("mr_from_decimal", "Money from a decimal value", (
            "A money value can be made from a decimal value in major units. The value is rounded to "
            "the currency's exponent, half-even unless another mode is given, and the result "
            "expressed in minor units. Half-even keeps rounding unbiased when many values are "
            "converted: 0.125 EUR becomes 12 cents and 0.135 EUR becomes 14 cents.\n\n"
            "[[mr_from_decimal]] shows decimal values in several currencies, the exponent used, the "
            "resulting minor units and the value's text form."),
            [Table("mr_from_decimal", "Money from decimal values (half-even)",
                   ["Value", "Currency", "Exponent", "Minor units", "Text"],
                   gen=_from_decimal_gen, row=_from_decimal_row,
                   note="Row {n}: {0} in {1} rounds to {3} minor units ({4}).",
                   call=lambda inp: "Money.from_decimal(%s, %r)" % (dq(inp[0]), inp[1]),
                   imports=[("ledgerlite.money.core", "Money")], test_class="MoneyValueTest")]),
        Section("mr_text", "Text forms", (
            "The plain text of a money value is its major-unit value, a space and its code: "
            "\"12.34 EUR\", \"-0.500 KWD\", \"1234 JPY\". It has no group separators; chapter 5 "
            "defines the formatted forms. The text form is for logs and messages, not for "
            "documents.")),
        Section("mr_totals", "Totals", (
            "The total of a list of money values in one currency is the sum of their amounts in that "
            "currency. The total of an empty list is zero in the currency asked for. A value in any "
            "other currency makes the total fail rather than be converted.\n\n"
            "[[mr_totals]] gives totals of short lists, with the sign of each total."),
            [Table("mr_totals", "Totals of lists of amounts", ["Amounts", "Currency", "Total", "Sign"],
                   gen=_totals_gen, row=_totals_row,
                   note="Row {n}: the amounts {0} {1} total {2}.")]),
    ])


# --- chapter 3: arithmetic --------------------------------------------------------------


def _arith_gen(rng, i, seed):
    currency = rng.choice(MONEY_CURRENCIES)
    a = digits_amount(rng, 1, 8) * rng.choice([1, 1, -1])
    b = digits_amount(rng, 1, 8) * rng.choice([1, 1, -1])
    return (a, b, currency)


def _arith_row(lib, inp):
    a, b, currency = inp
    Money = lib.core.Money
    x, y = Money(a, currency), Money(b, currency)
    return [text(x.to_decimal()), text(y.to_decimal()), currency, text((x + y).to_decimal()), text((x - y).to_decimal()),
            text((-x).to_decimal()), text(abs(y).to_decimal())]


FACTORS = ["0.5", "1.5", "2.5", "0.25", "1.075", "0.19", "-1", "-0.5", "3", "0.333", "12.5", "0.07", "1.2",
           "0.0825", "-2.25", "100", "0.001", "7.7"]


def _mul_gen(rng, i, seed):
    currency = rng.choice(MONEY_CURRENCIES)
    if i % 3 == 0:
        amount = digits_amount(rng, 1, 7) * 2 + 1
        factor = Decimal(rng.choice(["0.5", "1.5", "2.5", "-0.5"]))
    else:
        amount = digits_amount(rng, 1, 8) * rng.choice([1, 1, -1])
        factor = Decimal(rng.choice(FACTORS)) if rng.random() < 0.6 else rand_decimal(rng, rng.randint(1, 4), -3, 25)
    return (amount, currency, factor)


def _mul_row(lib, inp):
    amount, currency, factor = inp
    m = lib.core.Money(amount, currency)
    return [text(m.to_decimal()), currency, text(factor), text((m * factor).to_decimal())]


def chapter_03():
    return Chapter("03", "money-arithmetic", "Money: arithmetic", (
        "This chapter defines addition, subtraction, negation, multiplication and comparison of "
        "money values."), [
        Section("ma_currency", "One currency at a time", (
            "Money values combine only with values in the same currency. Adding, subtracting or "
            "comparing values in different currencies is refused with a currency-mismatch error "
            "that names both currencies. Conversion is never implicit; chapter 10 defines it.\n\n"
            "As a convenience, adding the integer 0 to a money value gives the value itself, so "
            "that a list of money values can be summed starting from 0.")),
        Section("ma_add", "Addition and subtraction", (
            "The sum of two values is the value whose amount is the sum of their amounts; the "
            "difference likewise. These operations are exact: no rounding takes place, because both "
            "amounts are already whole minor units.\n\n"
            "[[ma_add]] shows pairs of values with their sum, their difference, the negation of the "
            "first and the absolute value of the second."),
            [Table("ma_add", "Sums, differences, negation and absolute values",
                   ["A", "B", "Currency", "A + B", "A - B", "-A", "|B|"],
                   gen=_arith_gen, row=_arith_row,
                   note="Row {n}: {0} plus {1} {2} is {3}, and {0} less {1} is {4}.")]),
        Section("ma_neg", "Negation and absolute value", (
            "Negation changes the sign of the amount and keeps the currency. The absolute value "
            "keeps a non-negative amount and negates a negative one. A value is negative when its "
            "amount is below zero, positive when above, and zero otherwise; a zero value is false "
            "in a boolean context and any other value true.")),
        Section("ma_mul", "Multiplication", (
            "A money value multiplied by an integer is exact. Multiplied by a decimal factor, the "
            "value in major units is multiplied by the factor and the product rounded half-even to "
            "the currency's exponent. A money value cannot be multiplied by another money value.\n\n"
            "The factor may be negative or larger than one. Half-even matters when the product "
            "falls exactly between two minor units: 0.05 EUR times 0.5 is 0.025 EUR, which rounds to "
            "0.02 EUR, while 0.07 EUR times 0.5 is 0.035 EUR, which rounds to 0.04 EUR.\n\n"
            "[[ma_mul]] shows values multiplied by decimal factors."),
            [Table("ma_mul", "Multiplication by decimal factors (half-even)", ["Amount", "Currency", "Factor", "Product"],
                   gen=_mul_gen, row=_mul_row,
                   note="Row {n}: {0} {1} times {2} is {3} {1}.")]),
        Section("ma_compare", "Comparison", (
            "Values in the same currency are ordered by their amounts. Comparing values in different "
            "currencies is refused, as for addition. Equality never fails: values in different "
            "currencies are simply unequal.")),
    ])


# --- chapter 4: allocation --------------------------------------------------------------

ALLOC_CURRENCIES = ["EUR", "EUR", "USD", "GBP", "CHF", "JPY", "KWD", "SEK"]
TIE_RATIOS = [[1, 1], [1, 1, 1], [1, 1, 1, 1], [2, 2, 1], [3, 3, 3, 1], [1, 1, 1, 1, 1, 1], [5, 5], [2, 2, 2],
              [1, 2, 2], [4, 4, 4, 4, 4, 4, 4]]


def _alloc_gen(rng, i, seed):
    currency = rng.choice(ALLOC_CURRENCIES)
    if i % 3 == 0:
        ratios = list(rng.choice(TIE_RATIOS))
        amount = digits_amount(rng, 1, 6)
        while amount % sum(ratios) == 0:
            amount += 1
    else:
        ratios = [rng.randint(1, 9) for _ in range(rng.randint(2, 5))]
        amount = digits_amount(rng, 1, 8)
    if rng.random() < 0.15:
        amount = -amount
    return (amount, currency, ratios)


def _alloc_row(lib, inp):
    amount, currency, ratios = inp
    m = lib.core.Money(amount, currency)
    shares = lib.allocation.allocate(m, ratios)
    return [text(m.to_decimal()), currency, " : ".join(str(r) for r in ratios), joined(text(s.to_decimal()) for s in shares)]


def _split_gen(rng, i, seed):
    currency = rng.choice(ALLOC_CURRENCIES)
    parts = rng.randint(2, 12)
    amount = digits_amount(rng, 1, 7)
    if rng.random() < 0.1:
        amount = -amount
    return (amount, currency, parts)


def _split_row(lib, inp):
    amount, currency, parts = inp
    m = lib.core.Money(amount, currency)
    return [text(m.to_decimal()), currency, str(parts), joined(text(s.to_decimal()) for s in lib.allocation.split_evenly(m, parts))]


PERCENT_SETS = [["50", "30", "20"], ["33.34", "33.33", "33.33"], ["12.5", "37.5", "50"], ["25", "25", "25", "25"],
                ["60", "40"], ["10", "20", "30", "40"], ["16.67", "16.67", "16.66", "50"], ["70", "15", "15"],
                ["99", "1"], ["0.5", "99.5"], ["45.5", "45.5", "9"], ["20", "20", "20", "20", "20"]]


def _pct_gen(rng, i, seed):
    currency = rng.choice(ALLOC_CURRENCIES)
    if rng.random() < 0.5:
        percentages = list(rng.choice(PERCENT_SETS))
    else:
        cuts = sorted(rng.sample(range(1, 100), rng.randint(1, 4)))
        bounds = [0] + cuts + [100]
        percentages = [str(b - a) for a, b in zip(bounds, bounds[1:])]
    return (digits_amount(rng, 1, 8), currency, percentages)


def _pct_row(lib, inp):
    amount, currency, percentages = inp
    m = lib.core.Money(amount, currency)
    shares = lib.allocation.allocate_percentages(m, percentages)
    return [text(m.to_decimal()), currency, " / ".join(percentages), joined(text(s.to_decimal()) for s in shares)]


def chapter_04():
    return Chapter("04", "money-allocation", "Money: allocation", (
        "Allocation splits an amount into shares that add up to it exactly: rent split over cost "
        "centres, a discount spread over invoice lines, a payment split into instalments. No minor "
        "unit is lost or created."), [
        Section("al_purpose", "Purpose", (
            "Multiplying an amount by fractions and rounding each product can produce shares whose "
            "sum differs from the amount by a few minor units. Allocation avoids this by working in "
            "whole minor units and handing out the units that rounding leaves over in a fixed "
            "order.")),
        Section("al_method", "The largest remainder method", (
            "To allocate U minor units by ratios r1 to rn, none negative and not all zero, each share "
            "starts as the whole part of U x ri / (r1 + ... + rn). The units left over, U less the sum "
            "of those whole parts, are fewer than n. They are handed out one each, to the shares "
            "with the largest fractional parts first. Where two shares have equal fractional parts, "
            "the share that comes first in the list gets its unit first.\n\n"
            "Equal ratios therefore give the earlier shares the extra units: 100 units in three "
            "equal parts are 34, 33 and 33, never 33, 33 and 34. The order of the ratios is the "
            "order of the shares in the result.\n\n"
            "[[al_ratios]] shows amounts allocated by ratios. Ratios are written with colons; the "
            "shares follow in the same order."),
            [Table("al_ratios", "Allocation by ratios", ["Amount", "Currency", "Ratios", "Shares"],
                   gen=_alloc_gen, row=_alloc_row,
                   note="Row {n}: {0} {1} by {2} gives {3}.",
                   call=lambda inp: "allocate(%s, [%s])" % (ml(inp[0], inp[1]), ", ".join(str(r) for r in inp[2])),
                   imports=[("ledgerlite.money.core", "Money"), ("ledgerlite.money.allocation", "allocate")],
                   test_class="AllocationTest",
                   figure=("In Table {table} of the spec, what shares does allocating {0} {1} by the ratios {2} give?", "{3}",
                           lambda cells: cells[2].count(":") >= 2 and len(cells[0].replace(".", "").lstrip("-")) >= 6))]),
        Section("al_negative", "Negative amounts", (
            "A negative amount is allocated as its absolute value and every share negated. The "
            "shares of -100 in three equal parts are -34, -33 and -33.")),
        Section("al_even", "Splitting evenly", (
            "Splitting an amount into n equal parts is allocation by n equal ratios. Under the tie "
            "rule above, the first parts carry the extra units. The number of parts must be at "
            "least one.\n\n[[al_even]] shows amounts split into equal parts."),
            [Table("al_even", "Splitting into equal parts", ["Amount", "Currency", "Parts", "Shares"],
                   gen=_split_gen, row=_split_row,
                   note="Row {n}: {0} {1} in {2} parts is {3}.")]),
        Section("al_percent", "Allocation by percentages", (
            "Percentages are ratios that must add up to exactly 100; any other sum is refused. "
            "Fractional percentages such as 33.33 are allowed and treated exactly.\n\n"
            "[[al_percent]] shows allocations by percentages, written with slashes."),
            [Table("al_percent", "Allocation by percentages", ["Amount", "Currency", "Percentages", "Shares"],
                   gen=_pct_gen, row=_pct_row,
                   note="Row {n}: {0} {1} by {2} percent gives {3}.")]),
    ])


# --- chapter 5: formatting --------------------------------------------------------------

STYLE_NAMES = {",": "comma", ".": "full stop", " ": "space", "'": "apostrophe", "": "none"}


def _styles_static(lib, rng, seed):
    rows = []
    for style in sorted(lib.fmt.STYLES):
        group, point = lib.fmt.STYLES[style]
        rows.append([style, STYLE_NAMES[group], STYLE_NAMES[point], lib.fmt.format_amount(lib.core.Money(-123456789, "EUR"), style)])
    return rows


def _fmt_gen(rng, i, seed):
    amount = digits_amount(rng, 1, 11)
    if rng.random() < 0.35:
        amount = -amount
    return (amount,)


def _fmt_row(lib, inp):
    m = lib.core.Money(inp[0], "EUR")
    f = lib.fmt.format_amount
    return [text(m.to_decimal()), f(m, "en"), f(m, "de"), f(m, "fr"), f(m, "ch"), f(m, "plain"), f(m, "en", accounting=True)]


def _swap_digits(cell, rng):
    positions = [k for k in range(len(cell) - 1) if cell[k].isdigit() and cell[k + 1].isdigit() and cell[k] != cell[k + 1]]
    if not positions:
        return None
    k = rng.choice(positions)
    return cell[:k] + cell[k + 1] + cell[k] + cell[k + 2:]


def _fmt_misprint(rng, rows):
    """A transposed pair of digits in the de column of one row."""
    for _ in range(1000):
        index = rng.randrange(20, len(rows))
        if sum(ch.isdigit() for ch in rows[index][2]) < 6:
            continue
        altered = _swap_digits(rows[index][2], rng)
        if altered:
            cells = list(rows[index])
            cells[2] = altered
            return index, cells
    raise ValueError("no row to misprint")


def _fmt_money_gen(rng, i, seed):
    currency = rng.choice(["JPY", "KWD", "BHD", "ISK", "TND", "KRW", "CLP", "OMR", "USD", "CHF", "GBP", "SEK"])
    amount = digits_amount(rng, 1, 10)
    if rng.random() < 0.3:
        amount = -amount
    return (amount, currency)


def _fmt_money_row(lib, inp):
    amount, currency = inp
    m = lib.core.Money(amount, currency)
    f = lib.fmt.format_money
    return [str(amount), currency, str(m.exponent), f(m, "en"), f(m, "ch"), f(m, "en", accounting=True), f(m, "de", code=False)]


def chapter_05():
    return Chapter("05", "money-formatting", "Money: formatting", (
        "This chapter defines how amounts are written for people: grouping of thousands, the "
        "decimal point, negative amounts and the currency code."), [
        Section("mf_styles", "Styles", (
            "A style fixes the group separator and the decimal point. Five styles are defined, "
            "listed in [[mf_styles]] with the text of -1,234,567.89 EUR in each. An unknown style "
            "is refused."),
            [Table("mf_styles", "Formatting styles", ["Style", "Group separator", "Decimal point", "Example"],
                   static=_styles_static)]),
        Section("mf_amount", "The amount", (
            "The amount is written in major units with exactly the currency's number of decimal "
            "places. The whole part is split into groups of three digits from the right, joined by "
            "the style's group separator; the plain style has none. A currency with exponent 0 has "
            "no decimal point. Amounts below one major unit have a single zero before the decimal "
            "point: 0.05.\n\n"
            "A negative amount is written with a leading minus sign, or, in accounting form, in "
            "parentheses without a sign: (1,234.50). Zero is never negative.\n\n"
            "[[mf_amounts]] shows EUR amounts in every style and in the accounting form of the en "
            "style."),
            [Table("mf_amounts", "Amounts in each style (EUR)",
                   ["Value", "en", "de", "fr", "ch", "plain", "en, accounting"],
                   gen=_fmt_gen, row=_fmt_row, misprint=_fmt_misprint,
                   note="Row {n}: {0} is written {1} in the en style and {2} in the de style.",
                   call=lambda inp: "tuple(format_amount(Money(%d, 'EUR'), style) for style in ('en', 'de', 'fr', 'ch', 'plain'))" % inp[0],
                   imports=[("ledgerlite.money.core", "Money"), ("ledgerlite.money.fmt", "format_amount")],
                   test_class="FormattingTest")]),
        Section("mf_code", "The currency code", (
            "The full form of a money value is the formatted amount, a space and the currency code: "
            "\"1,234.50 EUR\". The code may be left out. In accounting form the code follows the "
            "parentheses: \"(1,234.50) EUR\".\n\n"
            "[[mf_money]] shows amounts in currencies with exponents 0, 2 and 3."),
            [Table("mf_money", "Amounts with currency codes",
                   ["Minor units", "Currency", "Exponent", "en", "ch", "en, accounting", "de, no code"],
                   gen=_fmt_money_gen, row=_fmt_money_row,
                   note="Row {n}: {0} minor units of {1} are written {3}.")]),
    ])


# --- chapter 6: parsing -----------------------------------------------------------------

LOCAL_STYLES = {"en": (",", "."), "de": (".", ","), "fr": (" ", ","), "ch": ("'", "."), "plain": ("", ".")}


def _local_format(amount, exponent, style):
    group, point = LOCAL_STYLES[style]
    digits = str(abs(amount)).rjust(exponent + 1, "0")
    whole, fraction = (digits[:-exponent], digits[-exponent:]) if exponent else (digits, "")
    groups = []
    while len(whole) > 3:
        groups.append(whole[-3:])
        whole = whole[:-3]
    groups.append(whole)
    out = group.join(reversed(groups))
    return out + point + fraction if fraction else out


def _parse_gen(rng, i, seed):
    currency = rng.choice(["EUR", "EUR", "USD", "GBP", "CHF", "JPY", "KWD", "SEK"])
    style = rng.choice(["en", "en", "de", "fr", "ch", "plain"])
    amount = digits_amount(rng, 1, 9)
    body = _local_format(amount, EXPONENT[currency], style)
    hint = None
    form = rng.randrange(12)
    if form == 0:
        t = "%s %s" % (body, currency)
    elif form == 1:
        t = "%s %s" % (currency, body)
    elif form == 2:
        t = "-%s %s" % (body, currency)
    elif form == 3:
        t = "(%s) %s" % (body, currency)
    elif form == 4:
        t = "%s (%s)" % (currency, body)
    elif form == 5:
        t, hint = body, currency
    elif form == 6:
        t = body
    elif form == 7:
        t = "%s%s %s" % (body, "5" if EXPONENT[currency] else (LOCAL_STYLES[style][1] + "5"), currency)
    elif form == 8:
        t = "%s %s" % (body, currency.lower())
    elif form == 9:
        t, hint = "%s %s" % (body, currency), rng.choice(["EUR", "USD", "GBP"])
    elif form == 10:
        t = "%s XQZ" % body
    else:
        t = "  %s   %s " % (body, currency)
    return (t, style, hint)


def _parse_row(lib, inp):
    t, style, hint = inp
    try:
        m = lib.fmt.parse_money(t, hint, style)
        result = "%s %s" % (text(m.to_decimal()), m.currency)
    except lib.fmt.MoneyFormatError:
        result = "rejected"
    return ["`%s`" % t, style, hint or "-", result]


def _roundtrip_gen(rng, i, seed):
    currency = rng.choice(["EUR", "USD", "GBP", "CHF", "JPY", "KWD", "SEK", "ISK", "BHD"])
    amount = digits_amount(rng, 1, 10) * rng.choice([1, -1])
    return (amount, currency, rng.choice(["en", "de", "fr", "ch", "plain"]), rng.random() < 0.5)


def _roundtrip_row(lib, inp):
    amount, currency, style, accounting = inp
    m = lib.core.Money(amount, currency)
    written = lib.fmt.format_money(m, style, accounting)
    back = lib.fmt.parse_money(written, None, style)
    return [str(amount), currency, style, "yes" if accounting else "no", "`%s`" % written, str(back.amount)]


def chapter_06():
    return Chapter("06", "money-parsing", "Money: parsing", (
        "Parsing reads an amount written by a person or another system back into a money value. "
        "It accepts the forms chapter 5 writes and a few common variations, and refuses anything "
        "ambiguous."), [
        Section("mp_forms", "Accepted forms", (
            "Leading and trailing spaces are ignored. The currency code may come after the amount, "
            "separated by a space, or before it; it is read in any case. The amount uses the "
            "style's group separator and decimal point; group separators are removed wherever they "
            "appear. At most one decimal point is allowed.")),
        Section("mp_currency", "The currency", (
            "The currency is the code in the text or, when the text has none, the currency given "
            "by the caller. When both are present they must agree; a text in another currency than "
            "the one expected is refused. A text with no code and no expected currency is refused, "
            "as is a code that is not in the currency table.")),
        Section("mp_sign", "Signs and parentheses", (
            "A leading minus sign makes the amount negative. Parentheses around the amount, or around "
            "the amount and its code, make it negative too, as in the accounting form. A minus sign "
            "inside parentheses cancels out and gives a positive amount.")),
        Section("mp_places", "Decimal places", (
            "The amount may have fewer decimal places than the currency's exponent; the missing "
            "places are zeros. It must not have more: 12.345 EUR is refused rather than rounded, "
            "because a parser must not change an amount silently. A currency with exponent 0 accepts "
            "no decimal places at all.\n\n"
            "[[mp_parse]] shows texts, the style they are read in and the expected currency, if any, "
            "with the value read or the word rejected. The text is shown between backquotes so that "
            "its spaces are visible."),
            [Table("mp_parse", "Parsing amounts", ["Text", "Style", "Expected currency", "Result"],
                   gen=_parse_gen, row=_parse_row,
                   note="Row {n}: {0} read in the {1} style gives {3}.")]),
        Section("mp_roundtrip", "Round trips", (
            "Every text that chapter 5 writes, in any style and with or without the accounting form, "
            "parses back to the same value in the same style. [[mp_roundtrip]] shows formatted "
            "values and the minor units read back."),
            [Table("mp_roundtrip", "Formatting and parsing back",
                   ["Minor units", "Currency", "Style", "Accounting", "Text", "Read back"],
                   gen=_roundtrip_gen, row=_roundtrip_row,
                   note="Row {n}: {4} reads back as {5} minor units of {1}.")]),
    ])


# --- chapter 7: the currency table ------------------------------------------------------


def _iso_static(lib, rng, seed):
    return [[c, "%03d" % lib.table.get(c).number, str(lib.table.get(c).exponent), lib.table.get(c).name] for c in lib.table.codes()]


KNOWN_NUMBERS = sorted(info[0] for info in CURRENCIES.values())


def _by_number_gen(rng, i, seed):
    if rng.random() < 0.12:
        number = rng.choice([0, 1, 5, 999, 1000, 123, 321, 555])
    else:
        number = rng.choice(KNOWN_NUMBERS)
    form = rng.choice(["int", "padded", "plain"])
    value = number if form == "int" else ("%03d" % number if form == "padded" else str(number))
    return (value,)


def _by_number_row(lib, inp):
    value = inp[0]
    try:
        c = lib.table.by_number(value)
        found = [c.code, str(c.exponent), c.name]
    except lib.table.UnknownCurrency:
        found = ["unknown", "-", "-"]
    shown = ("%d (integer)" % value) if isinstance(value, int) else "\"%s\"" % value
    return [shown] + found


def _exponent_static(lib, rng, seed):
    rows = []
    for places in (0, 2, 3, 4):
        codes = lib.table.with_exponent(places)
        rows.append([str(places), str(len(codes)), ", ".join(codes) if places != 2 else "(all others)"])
    return rows


CODE_SAMPLE = sorted(CURRENCIES)


def _code_gen(rng, i, seed):
    code = rng.choice(CODE_SAMPLE) if rng.random() < 0.85 else rng.choice(["XQZ", "EUROS", "US", "EU R", "GBX", "RMB", "NTD"])
    form = rng.randrange(4)
    if form == 1:
        code = code.lower()
    elif form == 2:
        code = " %s " % code
    elif form == 3:
        code = code[:1] + code[1:].lower()
    return (code,)


def _code_row(lib, inp):
    given = inp[0]
    if lib.table.is_known(given):
        c = lib.table.get(given)
        return ["`%s`" % given, "yes", c.code, "%03d" % c.number, str(c.exponent)]
    return ["`%s`" % given, "no", "-", "-", "-"]


def chapter_07():
    return Chapter("07", "currency-table", "Currencies: the currency table", (
        "Every currency code used anywhere in the library must be in the currency table. The table "
        "follows ISO 4217 and gives each currency its numeric code, its exponent and its name."), [
        Section("ct_iso", "ISO 4217", (
            "A currency is identified by its three-letter alphabetic code. Codes are compared in "
            "upper case; surrounding spaces are ignored. The numeric code is a number from 1 to 999, "
            "written with three digits. Precious metals and testing codes, such as XAU and XXX, "
            "are not in the table; a few funds codes, such as CLF, are.\n\n"
            "[[ct_iso]] is the table in full."),
            [Table("ct_iso", "The currency table", ["Code", "Number", "Exponent", "Name"], static=_iso_static)]),
        Section("ct_exponents", "Exponents", (
            "Most currencies have exponent 2. [[ct_exponents]] lists the currencies with other "
            "exponents; they are the usual source of conversion and formatting mistakes, and the "
            "worked examples use them often."),
            [Table("ct_exponents", "Currencies by exponent", ["Exponent", "Currencies", "Codes"], static=_exponent_static)]),
        Section("ct_numbers", "Lookups by number", (
            "A currency can be looked up by its numeric code, given as an integer or as text with or "
            "without leading zeros: 36, \"036\" and \"36\" all find AUD. A number not in the table, "
            "or text that is not a number, is refused.\n\n"
            "[[ct_numbers]] shows lookups by number."),
            [Table("ct_numbers", "Lookups by numeric code", ["Number", "Code", "Exponent", "Name"],
                   gen=_by_number_gen, row=_by_number_row, min_rows=100,
                   note="Row {n}: the number {0} finds {1}.")]),
        Section("ct_codes", "Codes as given", (
            "A code given with surrounding spaces or in any mix of case finds the same currency. "
            "Anything that is not exactly three letters of a code in the table, once spaces are "
            "removed and the letters put in upper case, is not a known code.\n\n"
            "[[ct_codes]] shows codes as they might be given, between backquotes."),
            [Table("ct_codes", "Codes as given", ["Given", "Known", "Code", "Number", "Exponent"],
                   gen=_code_gen, row=_code_row,
                   note="Row {n}: {0} is known: {1}.")]),
    ])


# --- chapter 8: exchange rates ----------------------------------------------------------


def _rate_gen(rng, i, seed):
    currency = rng.choice(RATED)
    roll = rng.random()
    if roll < 0.4:
        on = rng.choice(PUBLICATION_DAYS)
    elif roll < 0.9:
        on = rand_date(rng, date(2026, 1, 5), 360)
    else:
        on = rand_date(rng, date(2025, 12, 20), 16)
    return (currency, on)


def _rate_row(lib, inp):
    currency, on = inp
    rates = lib.rates.default_rates()
    try:
        effective = rates.effective_date(currency, on)
        rate = rates.rate_on(currency, on)
        cells = [effective.isoformat(), text(rate)]
    except lib.rates.MissingRate:
        cells = ["-", "no rate"]
    return [currency, on.isoformat(), on.strftime("%A")] + cells


def _weekly_static(lib, rng, seed):
    rates = lib.rates.default_rates()
    rows = []
    for on in PUBLICATION_DAYS[:13]:
        for currency in ["USD", "GBP", "CHF", "JPY", "SEK", "NOK", "PLN", "CAD"]:
            rows.append([on.isoformat(), currency, text(rates.rate_on(currency, on))])
    return rows


def _month_end_rates_static(lib, rng, seed):
    rates = lib.rates.default_rates()
    rows = []
    for month in range(1, 13):
        end = (date(2026, month + 1, 1) if month < 12 else date(2027, 1, 1)) - timedelta(days=1)
        for currency in RATED:
            rows.append([end.isoformat(), currency, rates.effective_date(currency, end).isoformat(), text(rates.rate_on(currency, end))])
    return rows


def chapter_08():
    return Chapter("08", "exchange-rates", "Currencies: exchange rates", (
        "Exchange rates are published against a base currency, EUR. This chapter defines how rates "
        "are quoted, when a published rate is in force, and what happens before the first "
        "publication."), [
        Section("xr_quote", "Quotation", (
            "A rate is quoted as the number of units of a currency per one unit of the base "
            "currency: a USD rate of 1.0842 means 1 EUR buys 1.0842 USD. Rates are positive decimal "
            "numbers and are used exactly as published, with as many digits as they were published "
            "with. The base currency has no rate of its own; its rate against itself is 1.")),
        Section("xr_publication", "Publication", (
            "Rates are published weekly, on Mondays, starting on 2026-01-05. Each publication gives "
            "one rate for each of 25 currencies. A table of rates may hold any number of "
            "publications; publishing a second rate for the same currency on the same date replaces "
            "the first.")),
        Section("xr_in_force", "The rate in force", (
            "The rate in force for a currency on a date is the rate of the latest publication for "
            "that currency on or before that date. A rate published on a date is in force on that "
            "same date: on a Monday the rate published that Monday applies, not the previous "
            "week's. It stays in force up to the next publication for the currency.\n\n"
            "On a date before the first publication for a currency there is no rate in force, and "
            "a lookup is refused. A currency with no publications at all has no rate on any date.\n\n"
            "[[xr_in_force]] shows the rate in force for a currency on a date, with the date of the "
            "publication it comes from."),
            [Table("xr_in_force", "The rate in force on a date",
                   ["Currency", "Date", "Weekday", "Published", "Rate"],
                   gen=_rate_gen, row=_rate_row,
                   note="Row {n}: on {1} ({2}) the {0} rate in force is {4}, published on {3}.",
                   call=lambda inp: "(default_rates().effective_date(%r, %s), default_rates().rate_on(%r, %s))" % (inp[0], dl(inp[1]), inp[0], dl(inp[1])),
                   imports=[("ledgerlite.currency.rates", "default_rates")], test_class="RateInForceTest")]),
        Section("xr_weekly", "Published rates", (
            "[[xr_weekly]] lists the rates published in the first quarter of 2026 for eight of the "
            "currencies. The full set of 52 weekly publications ships with the library."),
            [Table("xr_weekly", "Weekly rates, first quarter of 2026 (units per EUR)", ["Published", "Currency", "Rate"],
                   static=_weekly_static)]),
        Section("xr_month_end", "Month-end rates", (
            "Month-end reports use the rate in force on the last day of the month, which is the "
            "rate published on the last Monday on or before it. [[xr_month_end]] lists those rates "
            "for every currency and every month of 2026."),
            [Table("xr_month_end", "Rates in force at the end of each month of 2026", ["Month end", "Currency", "Published", "Rate"],
                   static=_month_end_rates_static)]),
    ])


# --- chapter 9: cross rates -------------------------------------------------------------


def _cross_gen(rng, i, seed):
    source, target = rng.sample(RATED, 2)
    return (source, target, rand_date(rng, date(2026, 1, 5), 360))


def _cross_row(lib, inp):
    source, target, on = inp
    rates = lib.rates.default_rates()
    return [on.isoformat(), source, target, text(rates.rate_on(source, on)), text(rates.rate_on(target, on)),
            text(lib.convert.cross_rate(source, target, on, rates))]


def _base_gen(rng, i, seed):
    currency = rng.choice(RATED)
    on = rand_date(rng, date(2026, 1, 5), 360)
    if i % 2:
        return ("EUR", currency, on)
    return (currency, "EUR", on)


def _base_row(lib, inp):
    source, target, on = inp
    rates = lib.rates.default_rates()
    quoted = target if source == "EUR" else source
    return [on.isoformat(), source, target, text(rates.rate_on(quoted, on)), text(lib.convert.cross_rate(source, target, on, rates))]


def chapter_09():
    return Chapter("09", "cross-rates", "Currencies: cross rates", (
        "A cross rate is the rate between two currencies neither of which need be the base. It is "
        "derived from their rates against the base on the same date."), [
        Section("cr_triangle", "Triangulation", (
            "The cross rate from a source currency to a target currency on a date is the number of "
            "units of the target per unit of the source. It is the target's rate in force on that "
            "date divided by the source's rate in force on that date, both as defined in "
            "[[s:xr_in_force]]. A currency's cross rate to itself is exactly 1.")),
        Section("cr_round", "Rounding of cross rates", (
            "The quotient is rounded half-even to six decimal places. Every conversion between two "
            "currencies other than the base uses the rounded cross rate, so that a conversion can be "
            "repeated from the printed rate.\n\n"
            "[[cr_cross]] shows cross rates between pairs of currencies, with the two rates they "
            "come from."),
            [Table("cr_cross", "Cross rates between currencies other than the base",
                   ["Date", "Source", "Target", "Source rate", "Target rate", "Cross rate"],
                   gen=_cross_gen, row=_cross_row, max_rows=300,
                   note="Row {n}: on {0}, one {1} buys {5} {2}.",
                   call=lambda inp: "cross_rate(%r, %r, %s, default_rates())" % (inp[0], inp[1], dl(inp[2])),
                   imports=[("ledgerlite.currency.convert", "cross_rate"), ("ledgerlite.currency.rates", "default_rates")],
                   test_class="CrossRateTest")],
                rule_for="D1"),
        Section("cr_base", "Rates from and to the base", (
            "When the source is the base currency, the cross rate is the target's published rate "
            "itself, unrounded. When the target is the base, the cross rate is 1 divided by the "
            "source's rate, rounded like any other cross rate.\n\n"
            "[[cr_base]] shows rates from the base and to the base."),
            [Table("cr_base", "Cross rates from and to the base", ["Date", "Source", "Target", "Published rate", "Cross rate"],
                   gen=_base_gen, row=_base_row, max_rows=200,
                   note="Row {n}: on {0}, one {1} buys {4} {2}.")]),
    ])


# --- chapter 10: conversion -------------------------------------------------------------


def _convert_gen(rng, i, seed):
    if i % 3 == 0:
        source, target = "EUR", rng.choice(["JPY", "KRW", "ISK", "CLP", "BHD", "KWD", "TND"])
    elif i % 3 == 1:
        source, target = "EUR", rng.choice(RATED)
    else:
        source, target = rng.sample(RATED + ["EUR"], 2)
    amount = digits_amount(rng, 1, 9)
    if rng.random() < 0.15:
        amount = -amount
    return (amount, source, target, rand_date(rng, date(2026, 1, 5), 360))


def _convert_row(lib, inp):
    amount, source, target, on = inp
    rates = lib.rates.default_rates()
    m = lib.core.Money(amount, source)
    result = lib.convert.convert(m, target, on, rates)
    return [on.isoformat(), text(m.to_decimal()), source, target, text(lib.convert.cross_rate(source, target, on, rates)), text(result.to_decimal())]


def _convert_at_gen(rng, i, seed):
    source, target = rng.sample(["EUR", "USD", "GBP", "CHF", "JPY", "KWD", "SEK", "ISK", "BHD", "PLN"], 2)
    rate = rand_decimal(rng, rng.randint(2, 6), 0.001, 200)
    while rate <= 0:
        rate = rand_decimal(rng, 4, 0.01, 50)
    return (digits_amount(rng, 1, 9), source, target, rate)


def _convert_at_row(lib, inp):
    amount, source, target, rate = inp
    m = lib.core.Money(amount, source)
    return [text(m.to_decimal()), source, target, text(rate), text(lib.convert.convert_at(m, target, rate).to_decimal())]


def chapter_10():
    return Chapter("10", "conversion", "Currencies: conversion", (
        "Conversion turns an amount in one currency into an amount in another at the cross rate in "
        "force on a date, or at an explicit rate."), [
        Section("cv_rule", "Converting at the rate in force", (
            "To convert an amount to a target currency on a date, multiply its value in major units "
            "by the cross rate from its currency to the target on that date ([[s:cr_triangle]]). An "
            "amount already in the target currency is returned unchanged.")),
        Section("cv_round", "Rounding to the target", (
            "The product is rounded half-even to the target currency's exponent, never the "
            "source's: 1,000.00 EUR at 160.25 is 160,250 JPY, a whole number of yen, and 1,000 JPY "
            "converted to KWD has three decimal places.\n\n"
            "[[cv_convert]] shows conversions on dates through 2026, with the cross rate used."),
            [Table("cv_convert", "Conversions at the rate in force",
                   ["Date", "Amount", "From", "To", "Cross rate", "Converted"],
                   gen=_convert_gen, row=_convert_row,
                   note="Row {n}: {1} {2} on {0} is {5} {3} at {4}.",
                   call=lambda inp: "convert(%s, %r, %s, default_rates())" % (ml(inp[0], inp[1]), inp[2], dl(inp[3])),
                   imports=[("ledgerlite.money.core", "Money"), ("ledgerlite.currency.convert", "convert"),
                            ("ledgerlite.currency.rates", "default_rates")],
                   test_class="ConversionTest")]),
        Section("cv_explicit", "Converting at an explicit rate", (
            "An amount can also be converted at a rate given by the caller, as units of the target "
            "per unit of the amount's currency. The rounding is the same: half-even to the target's "
            "exponent.\n\n[[cv_at]] shows conversions at explicit rates."),
            [Table("cv_at", "Conversions at explicit rates", ["Amount", "From", "To", "Rate", "Converted"],
                   gen=_convert_at_gen, row=_convert_at_row,
                   note="Row {n}: {0} {1} at {3} is {4} {2}.")]),
    ])


# --- chapter 11: inverse rates and spreads ----------------------------------------------


def _published_rate(rng):
    currency = rng.choice(RATED)
    start = Decimal(dict(corpus_data.RATE_STARTS)[currency])
    factor = Decimal(rng.randint(900, 1100)) / 1000
    value = start * factor
    return Decimal(format(value, ".5g")) if value >= 1 else value.quantize(Decimal("1e-5"))


def _inverse_gen(rng, i, seed):
    return (_published_rate(rng),)


def _inverse_row(lib, inp):
    rate = inp[0]
    return [text(rate), text(lib.convert.inverse_rate(rate)), text(lib.convert.inverse_rate(rate, 8)),
            text(lib.convert.display_rate(Decimal(1) / rate)), text(lib.convert.display_rate(rate, 4))]


def _spread_gen(rng, i, seed):
    return (_published_rate(rng), rng.choice(["0.1", "0.25", "0.5", "0.75", "1", "1.5", "2", "2.5", "3"]))


def _spread_row(lib, inp):
    rate, margin = inp
    bid, ask = lib.convert.spread(rate, margin)
    return [text(rate), margin, text(bid), text(ask), text(ask - bid)]


def chapter_11():
    return Chapter("11", "inverse-rates", "Currencies: inverse rates and spreads", (
        "Rates are sometimes needed the other way round, or with a margin for buying and "
        "selling. This chapter defines both, and how rates are cut for display."), [
        Section("ir_inverse", "Inverse rates", (
            "The inverse of a rate is 1 divided by the rate, rounded half-even to six decimal places "
            "unless another number of places is asked for. A rate must be positive. The inverse is "
            "for quoting only; conversions use cross rates ([[s:cr_round]]).")),
        Section("ir_display", "Display", (
            "For display, a rate is cut to a number of significant digits, six unless another "
            "number is asked for, rounding half-even. The step is fixed by the leading digit before "
            "rounding ([[s:rm_significant]]).\n\n"
            "[[ir_inverse]] shows published rates with their inverse to six and to eight places, the "
            "exact inverse shown to six significant digits, and the rate itself to four."),
            [Table("ir_inverse", "Inverse rates and display", ["Rate", "Inverse (6)", "Inverse (8)", "Inverse, 6 digits", "Rate, 4 digits"],
                   gen=_inverse_gen, row=_inverse_row,
                   note="Row {n}: the inverse of {0} is {1} to six places.")]),
        Section("ir_spread", "Bid and ask", (
            "A spread of m percent around a mid rate gives a bid rate of the mid rate less m percent "
            "of it and an ask rate of the mid rate plus m percent of it, each rounded half-even to "
            "six decimal places.\n\n[[ir_spread]] shows spreads around published rates."),
            [Table("ir_spread", "Bid and ask rates", ["Mid rate", "Margin %", "Bid", "Ask", "Ask - bid"],
                   gen=_spread_gen, row=_spread_row,
                   note="Row {n}: a {1} percent spread around {0} gives {2} and {3}.")]),
    ])


# --- chapter 12: rounding modes ---------------------------------------------------------


def _modes_gen(rng, i, seed):
    places = rng.choice([3, 3, 4])
    value = Decimal(rng.randint(1, 10 ** (places + 3))).scaleb(-places)
    if i % 3 == 0:
        value = (Decimal(rng.randint(0, 99999)) + Decimal("0.5")).scaleb(-2)
    if i % 2 == 0:
        value = -value
    return (value,)


def _modes_row(lib, inp):
    return [text(inp[0])] + [text(lib.modes.round_decimal(inp[0], 2, mode)) for mode in lib.modes.MODES]


def _sig_gen(rng, i, seed):
    value = Decimal(rng.randint(1, 10 ** 7)).scaleb(-rng.randint(0, 9))
    if rng.random() < 0.3:
        value = -value
    return (value, rng.randint(1, 6))


def _sig_row(lib, inp):
    value, digits = inp
    return [text(value), str(digits), text(lib.modes.round_significant(value, digits)),
            text(lib.modes.round_significant(value, digits, "half_up"))]


def chapter_12():
    return Chapter("12", "rounding-modes", "Rounding: modes", (
        "Rounding replaces a value by a nearby value with fewer digits. Which nearby value is "
        "chosen is the rounding mode. Every rounding in this specification names its mode or uses "
        "half-even."), [
        Section("rm_modes", "The seven modes", (
            "For a value between two neighbours at the wanted precision:\n\n"
            "- half_up takes the nearer neighbour, and the one farther from zero when the value is "
            "exactly halfway;\n"
            "- half_even takes the nearer neighbour, and the even one when halfway;\n"
            "- half_down takes the nearer neighbour, and the one nearer zero when halfway;\n"
            "- ceiling takes the greater neighbour;\n"
            "- floor takes the lesser neighbour, so -2.341 becomes -2.35 at two places;\n"
            "- toward_zero takes the neighbour nearer zero, so -2.341 becomes -2.34;\n"
            "- away_from_zero takes the neighbour farther from zero.\n\n"
            "For positive values floor and toward_zero agree, as do ceiling and away_from_zero. For "
            "negative values they differ, and the worked examples include many negative values for "
            "that reason. A value already at the wanted precision is unchanged in every mode.")),
        Section("rm_names", "Names", (
            "Modes are given by name. Names are read without regard to case, with hyphens and spaces "
            "read as underscores and a leading round_ ignored, so ROUND_HALF_EVEN, half-even and "
            "\"Half Even\" all name half_even. The aliases of [[ov_modes]] are accepted too. Any "
            "other name is refused.")),
        Section("rm_places", "Rounding to decimal places", (
            "Rounding to n decimal places rounds to a multiple of ten to the power of minus n. The "
            "result has exactly n places, so 2.5 rounded to two places is 2.50.\n\n"
            "[[rm_places]] shows values rounded to two places in each mode."),
            [Table("rm_places", "Rounding to two places in each mode",
                   ["Value", "half_up", "half_even", "half_down", "ceiling", "floor", "toward_zero", "away_from_zero"],
                   gen=_modes_gen, row=_modes_row,
                   note="Row {n}: {0} rounds to {1} half-up, {2} half-even and {5} toward negative infinity.",
                   call=lambda inp: "tuple(round_decimal(%s, 2, mode) for mode in ('half_up', 'half_even', 'half_down', 'ceiling', 'floor', 'toward_zero', 'away_from_zero'))" % dq(inp[0]),
                   imports=[("ledgerlite.rounding.modes", "round_decimal")], test_class="RoundingModeTest")]),
        Section("rm_significant", "Significant digits", (
            "Rounding to d significant digits rounds to the place of the d-th digit counted from the "
            "first non-zero digit of the value before rounding. When rounding carries into a new "
            "leading digit the step does not change: 9.996 to three digits is 10.00, not 10.0. Zero "
            "stays zero. At least one digit is required.\n\n"
            "[[rm_significant]] shows values rounded to significant digits, half-even and half-up."),
            [Table("rm_significant", "Rounding to significant digits", ["Value", "Digits", "half_even", "half_up"],
                   gen=_sig_gen, row=_sig_row,
                   note="Row {n}: {0} to {1} significant digits is {2}.")]),
    ])


# --- chapter 13: increments -------------------------------------------------------------

INCREMENTS = ["0.05", "0.10", "0.25", "0.5", "1", "5", "10", "0.01", "0.20", "100", "0.125"]


def _incr_gen(rng, i, seed):
    value = rand_decimal(rng, rng.choice([2, 3]), -500, 5000)
    increment = Decimal(rng.choice(INCREMENTS))
    if i % 3 == 0:
        value = (Decimal(rng.randint(-2000, 20000)) + Decimal("0.5")) * increment
    return (value, increment, rng.choice(["half_up", "half_up", "half_even", "floor", "ceiling", "toward_zero"]))


def _incr_row(lib, inp):
    value, increment, mode = inp
    return [text(value), text(increment), mode, text(lib.modes.round_to_increment(value, increment, mode))]


def _minor_gen(rng, i, seed):
    exponent = rng.choice([0, 2, 2, 3])
    value = rand_decimal(rng, exponent + rng.randint(1, 3), -100000, 100000)
    return (value, exponent, rng.choice(["half_even", "half_up", "half_down", "floor", "ceiling"]))


def _minor_row(lib, inp):
    value, exponent, mode = inp
    return [text(value), str(exponent), mode, str(lib.modes.to_minor(value, exponent, mode))]


def _incr_modes_gen(rng, i, seed):
    increment = Decimal(rng.choice(INCREMENTS))
    if i % 2 == 0:
        value = (Decimal(rng.randint(-2000, 2000)) + Decimal("0.5")) * increment
    else:
        value = rand_decimal(rng, 3, -300, 300)
    return (value, increment)


def _incr_modes_row(lib, inp):
    value, increment = inp
    return [text(value), text(increment)] + [text(lib.modes.round_to_increment(value, increment, mode)) for mode in lib.modes.MODES]


def chapter_13():
    return Chapter("13", "increments", "Rounding: increments and minor units", (
        "Prices are often rounded to a step larger than the minor unit, such as 0.05 or 0.25, and "
        "decimal values must be turned into whole minor units. This chapter defines both."), [
        Section("ri_increment", "Increments", (
            "An increment is a positive decimal step. Rounding a value to an increment divides the "
            "value by the increment, rounds the quotient to a whole number in the given mode, "
            "half-up unless another is named, and multiplies back. The result is written with the "
            "increment's number of decimal places: 2.37 to an increment of 0.05 is 2.35, and 2.375 "
            "half-up is 2.40. An increment of zero or less is refused.\n\n"
            "[[ri_increment]] shows values rounded to increments in several modes."),
            [Table("ri_increment", "Rounding to increments", ["Value", "Increment", "Mode", "Result"],
                   gen=_incr_gen, row=_incr_row,
                   note="Row {n}: {0} to an increment of {1}, {2}, is {3}.")]),
        Section("ri_modes", "Increments in every mode", (
            "[[ri_modes]] rounds values, many of them exactly halfway between two multiples, to "
            "increments in each of the seven modes."),
            [Table("ri_modes", "Rounding to increments in every mode",
                   ["Value", "Increment", "half_up", "half_even", "half_down", "ceiling", "floor", "toward_zero", "away_from_zero"],
                   gen=_incr_modes_gen, row=_incr_modes_row,
                   note="Row {n}: {0} to {1} is {2} half-up and {3} half-even.")]),
        Section("ri_minor", "Minor units", (
            "Turning a value in major units into minor units rounds it to the exponent's number of "
            "places in the given mode, half-even unless another is named, and shifts the decimal "
            "point: 12.345 with exponent 2 is 1234 half-even and 1235 half-up. The reverse, minor "
            "units to major units, is exact.\n\n"
            "Rounding a decimal count of minor units to a whole count, as the tax rules do, uses "
            "half-up unless another mode is named.\n\n"
            "[[ri_minor]] shows values turned into minor units."),
            [Table("ri_minor", "Major units to minor units", ["Value", "Exponent", "Mode", "Minor units"],
                   gen=_minor_gen, row=_minor_row,
                   note="Row {n}: {0} with exponent {1}, {2}, is {3} minor units.")]),
    ])


# --- chapter 14: cash rounding ----------------------------------------------------------

COIN_NOTES = {
    "AUD": "smallest coin 5 cents",
    "CAD": "smallest coin 5 cents",
    "CHF": "smallest coin 5 centimes",
    "CZK": "smallest coin 1 koruna",
    "DKK": "smallest coin 50 ore",
    "HUF": "smallest coin 5 forint",
    "NOK": "smallest coin 1 krone",
    "NZD": "smallest coin 10 cents",
    "SEK": "smallest coin 1 krona",
}


def _cash_static(lib, rng, seed):
    rows = []
    for currency in sorted(lib.cash.CASH_INCREMENTS):
        step = lib.cash.CASH_INCREMENTS[currency]
        rows.append([currency, str(step), major(step, currency), COIN_NOTES[currency]])
    return rows


def _cash_misprint(rng, rows):
    for index, cells in enumerate(rows):
        if cells[0] == "SEK":
            return index, ["SEK", "50", "0.50", "smallest coin 50 ore"]
    raise ValueError("no SEK row")


CASH_CURRENCIES = ["AUD", "CAD", "CHF", "CZK", "DKK", "HUF", "NOK", "NZD", "SEK", "EUR"]
EVEN_STEPS = {"CZK": 100, "DKK": 50, "HUF": 500, "NOK": 100, "NZD": 10, "SEK": 100}


def _cash_gen(rng, i, seed):
    if i % 4 == 0:
        currency = rng.choice(sorted(EVEN_STEPS))
        step = EVEN_STEPS[currency]
        amount = -(rng.randint(0, 2000) * step + step // 2)
    else:
        currency = rng.choice(CASH_CURRENCIES)
        amount = rng.randint(-60000, 60000)
    return (amount, currency)


def _cash_row(lib, inp):
    amount, currency = inp
    rounded = lib.cash.cash_round(amount, currency)
    return [currency, major(amount, currency), major(rounded, currency), major(lib.cash.cash_difference(amount, currency), currency)]


def _cash_total_gen(rng, i, seed):
    currency = rng.choice(CASH_CURRENCIES)
    return ([rng.randint(-20000, 40000) for _ in range(rng.randint(2, 5))], currency)


def _cash_total_row(lib, inp):
    amounts, currency = inp
    return [currency, joined(major(a, currency) for a in amounts), major(sum(amounts), currency),
            major(lib.cash.cash_total(amounts, currency), currency),
            major(sum(lib.cash.cash_round(a, currency) for a in amounts), currency)]


def chapter_14():
    return Chapter("14", "cash-rounding", "Rounding: cash", (
        "Where the smallest coin in circulation is larger than the minor unit, an amount paid in "
        "cash is rounded to a multiple of that coin. Cash rounding applies to the amount paid, not "
        "to the invoice."), [
        Section("cr_increments", "Cash increments", (
            "[[cr_increments]] lists the currencies with a cash increment larger than the minor "
            "unit, in minor units and in major units. Every other currency has an increment of one "
            "minor unit, and cash rounding leaves its amounts unchanged."),
            [Table("cr_increments", "Cash increments", ["Currency", "Minor units", "Major units", "Note"],
                   static=_cash_static, misprint=_cash_misprint)]),
        Section("cr_positive", "Rounding an amount", (
            "A cash amount is rounded to the nearest multiple of its currency's increment. An amount "
            "exactly halfway between two multiples is rounded away from zero: 0.25 DKK becomes "
            "0.50 DKK, not 0.00 DKK, and 12.50 NOK becomes 13.00 NOK.")),
        Section("cr_negative", "Negative amounts", (
            "A negative amount, such as a refund paid out in cash, is rounded as its absolute value "
            "and the sign restored. A negative amount exactly halfway between two multiples is "
            "therefore rounded away from zero too: -0.50 NOK becomes -1.00 NOK, and -0.25 DKK "
            "becomes -0.50 DKK. Cash rounding is symmetric: rounding -x gives minus the rounding of "
            "x.\n\n"
            "The cash difference is the rounded amount less the amount; it is what rounding adds "
            "to or takes from the payment.\n\n"
            "[[cr_round]] shows amounts rounded for payment in cash, with the "
            "difference."),
            [Table("cr_round", "Cash rounding", ["Currency", "Amount", "Cash amount", "Difference"],
                   gen=_cash_gen, row=_cash_row,
                   note="Row {n}: {1} {0} is paid as {2} {0}.",
                   call=lambda inp: "cash_round(%d, %r)" % (inp[0], inp[1]),
                   imports=[("ledgerlite.rounding.cash", "cash_round")], test_class="CashRoundingTest")],
                rule_for="D2"),
        Section("cr_total", "Several amounts paid together", (
            "When several amounts are paid in one cash payment, they are added first and the sum "
            "rounded once, as a till does. Rounding each amount and adding the results can give a "
            "different total.\n\n"
            "[[cr_total]] shows lists of amounts with their exact sum, the cash total of the sum and, "
            "for comparison, the sum of the amounts rounded one by one."),
            [Table("cr_total", "Cash totals", ["Currency", "Amounts", "Sum", "Cash total", "Sum of rounded amounts"],
                   gen=_cash_total_gen, row=_cash_total_row,
                   note="Row {n}: {1} {0} add up to {2} and are paid as {3}.")]),
    ])


# --- chapter 15: policies ---------------------------------------------------------------


def _policy_gen(rng, i, seed):
    values = [rand_decimal(rng, rng.choice([3, 4]), -50, 400) for _ in range(rng.randint(2, 6))]
    return (values, rng.choice([2, 2, 2, 0, 1]), rng.choice(["half_even", "half_up", "half_down", "floor"]))


def _policy_row(lib, inp):
    values, places, mode = inp
    per_line, per_document, difference = lib.policy.line_versus_document(values, places, mode)
    return [joined(text(v) for v in values), str(places), mode, text(per_line), text(per_document), text(difference)]


def _policy_tax_gen(rng, i, seed):
    rate = Decimal(rng.choice(["19", "7", "20", "5.5", "8.1", "2.6", "21", "25", "12", "10"]))
    nets = [rand_decimal(rng, 2, 0.01, 300) for _ in range(rng.randint(2, 7))]
    return (nets, rate)


def _policy_tax_row(lib, inp):
    nets, rate = inp
    taxes = [n * rate / 100 for n in nets]
    per_line, per_document, difference = lib.policy.line_versus_document(taxes, 2, "half_up")
    return [joined(text(n) for n in nets), text(rate), text(per_line), text(per_document), text(difference)]


def chapter_15():
    return Chapter("15", "rounding-policies", "Rounding: policies", (
        "A rounding policy bundles a mode, a number of decimal places and a scope, so that a "
        "document can state once how its amounts are rounded."), [
        Section("rp_policy", "Policies", (
            "A policy has a mode (half-even unless another is named), a number of places (two "
            "unless another is given, never negative) and a scope: per line or per document. Two "
            "policies are equal when all three agree.")),
        Section("rp_scope", "Per line and per document", (
            "Totalling a list of unrounded values per line rounds each value under the policy and "
            "adds the rounded values. Per document adds the unrounded values and rounds the sum "
            "once. The two can differ by up to half a unit of the last place for every value in the "
            "list.\n\n"
            "[[rp_scope]] shows lists of values totalled both ways, with the difference (per line "
            "less per document)."),
            [Table("rp_scope", "Per-line and per-document totals", ["Values", "Places", "Mode", "Per line", "Per document", "Difference"],
                   gen=_policy_gen, row=_policy_row,
                   note="Row {n}: per line gives {3} and per document {4}.")]),
        Section("rp_tax", "Unrounded tax amounts", (
            "The same comparison applied to the unrounded tax of several lines at one rate, rounded "
            "half-up to cents, shows why chapter 20 lets a document choose its tax rounding. "
            "[[rp_tax]] gives examples."),
            [Table("rp_tax", "Unrounded tax totalled per line and per document", ["Nets", "Rate %", "Per line", "Per document", "Difference"],
                   gen=_policy_tax_gen, row=_policy_tax_row,
                   note="Row {n}: at {1} percent the tax is {2} per line and {3} per document.")]),
    ])


# --- chapter 16: tax rates --------------------------------------------------------------


def _tax_static(lib, rng, seed):
    return [[r.jurisdiction, r.category, text(r.rate), r.valid_from.isoformat()] for r in lib.taxrates.all_rates()]


def _tax_misprint(rng, rows):
    for index, cells in enumerate(rows):
        if cells[0] == "CH" and cells[1] == "standard" and cells[3] == "2024-01-01":
            return index, ["CH", "standard", "8.0", "2024-01-01"]
    raise ValueError("no CH row")


ALL_CATEGORIES = ["standard", "intermediate", "reduced", "super_reduced", "accommodation", "zero", "exempt"]


def _rate_for_gen(rng, i, seed):
    jurisdiction = rng.choice(JURISDICTIONS)
    if rng.random() < 0.8:
        category = rng.choice(CATEGORIES_OF[jurisdiction])
    else:
        category = rng.choice(ALL_CATEGORIES)
    roll = rng.random()
    if roll < 0.3:
        valid = sorted({r[3] for r in TAX_ROWS if r[0] == jurisdiction and r[1] == category} or {date(2020, 1, 1)})
        on = rng.choice(valid) - timedelta(days=rng.choice([0, 0, 1]))
    else:
        on = rand_date(rng, date(2005, 1, 1), 26 * 365)
    return (jurisdiction, category, on)


def _rate_for_row(lib, inp):
    jurisdiction, category, on = inp
    try:
        rate = text(lib.taxrates.rate_for(jurisdiction, category, on))
    except lib.taxrates.UnknownRate:
        rate = "no rate"
    return [jurisdiction, category, on.isoformat(), rate]


def _categories_gen(rng, i, seed):
    jurisdiction = rng.choice(JURISDICTIONS)
    if rng.random() < 0.3:
        on = rng.choice(sorted({r[3] for r in TAX_ROWS if r[0] == jurisdiction}))
    else:
        on = rand_date(rng, date(2008, 1, 1), 22 * 365)
    return (jurisdiction, on)


def _categories_row(lib, inp):
    jurisdiction, on = inp
    cells = [jurisdiction, on.isoformat()]
    for category in ["standard", "intermediate", "reduced", "super_reduced", "accommodation", "zero"]:
        try:
            cells.append(text(lib.taxrates.rate_for(jurisdiction, category, on)))
        except lib.taxrates.UnknownRate:
            cells.append("-")
    return cells


def chapter_16():
    return Chapter("16", "tax-rates", "Tax: rates", (
        "Tax rates depend on the jurisdiction, the category of the supply and the date. This "
        "chapter gives the rate table and the rule for finding the rate in force."), [
        Section("tr_categories", "Jurisdictions and categories", (
            "A jurisdiction is a two-letter country code. A category names the kind of supply: "
            "standard, intermediate, reduced, super_reduced, accommodation, zero and exempt. Not "
            "every jurisdiction has every category. Rates are percentages and are used exactly as "
            "listed.\n\n"
            "The exempt category carries no tax in any jurisdiction and needs no row: its rate is "
            "always 0. The zero category is different: it is a rate of 0 that a jurisdiction must "
            "list, and a supply in it still counts as taxable.")),
        Section("tr_table", "The rate table", (
            "[[tr_table]] lists every rate with the date from which it applies, by jurisdiction, "
            "category and date."),
            [Table("tr_table", "Tax rates", ["Jurisdiction", "Category", "Rate %", "Valid from"],
                   static=_tax_static, misprint=_tax_misprint)]),
        Section("tr_in_force", "The rate in force", (
            "The rate in force for a jurisdiction and category on a date is the rate of the row with "
            "the latest valid-from date on or before that date. A new rate applies from its "
            "valid-from date itself. Before the first row for a category, or for a category the "
            "jurisdiction does not have, there is no rate, and a lookup is refused.\n\n"
            "[[tr_in_force]] shows lookups, including dates on which a rate changes."),
            [Table("tr_in_force", "The rate in force", ["Jurisdiction", "Category", "Date", "Rate %"],
                   gen=_rate_for_gen, row=_rate_for_row,
                   note="Row {n}: the {1} rate in {0} on {2} is {3}.",
                   call=lambda inp: "rate_for(%r, %r, %s)" % (inp[0], inp[1], dl(inp[2])),
                   imports=[("ledgerlite.tax.rates", "rate_for")], test_class="TaxRateTest")]),
        Section("tr_all", "Every category on a date", (
            "[[tr_all]] shows, for a jurisdiction on a date, the rate in force in each category, "
            "with a dash where there is none. The exempt category is left out: its rate is always "
            "0."),
            [Table("tr_all", "Rates in every category", ["Jurisdiction", "Date", "standard", "intermediate", "reduced", "super_reduced",
                                                         "accommodation", "zero"],
                   gen=_categories_gen, row=_categories_row,
                   note="Row {n}: on {1} the standard rate in {0} is {2}.")]),
    ])


# --- chapter 17: exclusive tax ----------------------------------------------------------

RATES = ["19", "7", "20", "5.5", "10", "8.1", "2.6", "3.8", "21", "25", "12", "6", "13", "23", "24", "5", "0", "9", "17", "4"]


def _excl_gen(rng, i, seed):
    rate = Decimal(rng.choice(RATES))
    net = digits_amount(rng, 1, 8)
    if i % 4 == 0 and rate:
        # a net whose tax is an exact half of a cent, where one exists nearby
        for candidate in range(net, net + 400):
            if (Decimal(candidate) * rate / 100) % 1 == Decimal("0.5"):
                net = candidate
                break
    if rng.random() < 0.2:
        net = -net
    return (net, rate)


def _excl_row(lib, inp):
    net, rate = inp
    return [major(net, "EUR"), text(rate), major(lib.calc.tax_exclusive(net, rate), "EUR"), major(lib.calc.gross_from_net(net, rate), "EUR")]


def _eff_gen(rng, i, seed):
    net = digits_amount(rng, 2, 8)
    rate = Decimal(rng.choice(RATES[:-4]))
    tax = int((Decimal(net) * rate / 100).to_integral_value()) + rng.randint(-3, 3)
    return (net, tax)


def _eff_row(lib, inp):
    net, tax = inp
    return [major(net, "EUR"), major(tax, "EUR"), text(lib.calc.effective_rate(net, tax))]


def _in_force_tax_gen(rng, i, seed):
    jurisdiction = rng.choice(JURISDICTIONS)
    category = rng.choice(CATEGORIES_OF[jurisdiction])
    valid = min(r[3] for r in TAX_ROWS if r[0] == jurisdiction and r[1] == category)
    on = max(valid, rand_date(rng, date(2015, 1, 1), 12 * 365))
    return (jurisdiction, category, on, digits_amount(rng, 2, 8))


def _in_force_tax_row(lib, inp):
    jurisdiction, category, on, net = inp
    rate = lib.taxrates.rate_for(jurisdiction, category, on)
    return [jurisdiction, category, on.isoformat(), text(rate), major(net, "EUR"), major(lib.calc.tax_exclusive(net, rate), "EUR"),
            major(lib.calc.gross_from_net(net, rate), "EUR")]


def chapter_17():
    return Chapter("17", "exclusive-tax", "Tax: tax on net amounts", (
        "Most prices are stated net, and tax is added on top. This chapter defines the tax on a "
        "net amount and the effective rate of a tax amount."), [
        Section("te_rule", "Tax on a net amount", (
            "The tax on a net amount at a rate is net x rate / 100, rounded half-up to the minor "
            "unit; that is, an exact half is rounded away from zero, for negative amounts as for "
            "positive ones. The gross amount is the net plus the tax. Amounts are in minor units "
            "throughout; the examples are in EUR.\n\n"
            "[[te_tax]] shows net amounts with their tax and gross."),
            [Table("te_tax", "Tax on net amounts", ["Net", "Rate %", "Tax", "Gross"],
                   gen=_excl_gen, row=_excl_row,
                   note="Row {n}: {0} at {1} percent carries {2} tax, {3} gross.")]),
        Section("te_effective", "The effective rate", (
            "The effective rate of a tax amount on a net amount is tax x 100 / net, rounded half-up "
            "to four decimal places. It shows how far a rounded tax is from the nominal rate. A zero "
            "net amount has no effective rate.\n\n[[te_effective]] gives examples."),
            [Table("te_effective", "Effective rates", ["Net", "Tax", "Effective rate %"],
                   gen=_eff_gen, row=_eff_row,
                   note="Row {n}: {1} on {0} is an effective rate of {2} percent.")]),
        Section("te_in_force", "Tax at the rate in force", (
            "Together with [[s:tr_in_force]], the rule gives the tax on a supply: the rate in force "
            "for the jurisdiction and category on the supply date, applied to the net amount. "
            "[[te_in_force]] gives examples."),
            [Table("te_in_force", "Tax at the rate in force", ["Jurisdiction", "Category", "Date", "Rate %", "Net", "Tax", "Gross"],
                   gen=_in_force_tax_gen, row=_in_force_tax_row,
                   note="Row {n}: a {1} supply of {4} in {0} on {2} carries {5} tax at {3} percent.")]),
    ])


# --- chapter 18: inclusive tax ----------------------------------------------------------

INCL_RATES = ["19", "7", "25", "10", "5.5", "8.1", "21", "23", "2.6", "13", "6", "9"]
HALF_RATES = ["20", "12", "4"]


def _halfway_gross(rng, rate):
    start = rng.randint(1, 10 ** rng.randint(3, 7))
    for gross in range(start, start + 2000):
        if (Decimal(gross) * 100 / (100 + rate)) % 1 == Decimal("0.5"):
            return gross
    raise ValueError("no halfway gross near %d at %s" % (start, rate))


def _incl_gen(rng, i, seed):
    if i % 3 == 0:
        rate = Decimal(rng.choice(HALF_RATES))
        gross = _halfway_gross(rng, rate)
    else:
        rate = Decimal(rng.choice(INCL_RATES + HALF_RATES))
        gross = digits_amount(rng, 1, 8)
    if rng.random() < 0.1:
        gross = -gross
    return (gross, rate)


def _incl_row(lib, inp):
    gross, rate = inp
    net, tax = lib.calc.split_inclusive(gross, rate)
    return [major(gross, "EUR"), text(rate), major(net, "EUR"), major(tax, "EUR")]


def _target_gen(rng, i, seed):
    return (digits_amount(rng, 2, 8), Decimal(rng.choice(INCL_RATES + HALF_RATES)))


def _target_row(lib, inp):
    gross, rate = inp
    net = lib.calc.net_from_gross_target(gross, rate)
    return [major(gross, "EUR"), text(rate), major(net, "EUR"), major(lib.calc.gross_from_net(net, rate), "EUR")]


def _incl_in_force_gen(rng, i, seed):
    jurisdiction = rng.choice(JURISDICTIONS)
    category = rng.choice(CATEGORIES_OF[jurisdiction])
    valid = min(r[3] for r in TAX_ROWS if r[0] == jurisdiction and r[1] == category)
    on = max(valid, rand_date(rng, date(2015, 1, 1), 12 * 365))
    return (jurisdiction, category, on, digits_amount(rng, 2, 7))


def _incl_in_force_row(lib, inp):
    jurisdiction, category, on, gross = inp
    rate = lib.taxrates.rate_for(jurisdiction, category, on)
    net, tax = lib.calc.split_inclusive(gross, rate)
    return [jurisdiction, category, on.isoformat(), text(rate), major(gross, "EUR"), major(net, "EUR"), major(tax, "EUR")]


def chapter_18():
    return Chapter("18", "inclusive-tax", "Tax: tax-inclusive amounts", (
        "Consumer prices are usually stated gross, with tax included. This chapter defines how a "
        "gross amount is split into net and tax, and how to find a net amount for a wanted "
        "gross."), [
        Section("ti_prices", "Inclusive prices", (
            "A tax-inclusive amount is a gross amount from which the net and the tax must be "
            "derived, so that net plus tax is exactly the gross. Splitting must not lose or create "
            "a minor unit.")),
        Section("ti_split", "Splitting a gross amount", (
            "The net is gross x 100 / (100 + rate), rounded half-up to the minor unit. The tax is "
            "the gross less the net.\n\n"
            "[[ti_split]] shows gross amounts split at several rates."),
            [Table("ti_split", "Splitting gross amounts", ["Gross", "Rate %", "Net", "Tax"],
                   gen=_incl_gen, row=_incl_row,
                   note="Row {n}: {0} gross at {1} percent is {2} net and {3} tax.",
                   call=lambda inp: "split_inclusive(%d, %s)" % (inp[0], dq(inp[1])),
                   imports=[("ledgerlite.tax.calc", "split_inclusive")], test_class="InclusiveTaxTest")],
                rule_for="D3"),
        Section("ti_target", "A net amount for a wanted gross", (
            "To find the net amount whose gross is at least a wanted gross, take the smallest net "
            "amount, in minor units, whose gross under [[s:te_rule]] is at least the wanted gross. "
            "Because tax is rounded, some gross amounts cannot be reached exactly; the net found "
            "then gives the next gross above.\n\n"
            "[[ti_target]] shows wanted gross amounts with the net found and the gross it gives."),
            [Table("ti_target", "Net amounts for wanted gross amounts", ["Wanted gross", "Rate %", "Net", "Gross"],
                   gen=_target_gen, row=_target_row,
                   note="Row {n}: for {0} gross at {1} percent the net is {2}, which gives {3}.")]),
        Section("ti_in_force", "Inclusive prices at the rate in force", (
            "[[ti_in_force]] splits shelf prices at the rate in force for their jurisdiction and "
            "category on a date ([[s:tr_in_force]])."),
            [Table("ti_in_force", "Inclusive prices at the rate in force", ["Jurisdiction", "Category", "Date", "Rate %", "Gross", "Net", "Tax"],
                   gen=_incl_in_force_gen, row=_incl_in_force_row,
                   note="Row {n}: a {1} price of {4} in {0} on {2} holds {6} tax.")]),
    ])


# --- chapter 19: compound tax -----------------------------------------------------------

COMPONENT_NAMES = ["GST", "PST", "QST", "LVY", "ECO", "CTY", "TRN"]
COMPONENT_RATES = ["5", "7", "8", "9.975", "2", "1.5", "3", "10", "0.5", "4"]
SCHEMES = {
    "CA-PE-2012": [("GST", "5", False), ("PST", "10", True)],
    "CA-QC-2012": [("GST", "5", False), ("QST", "9.5", True)],
    "CA-QC-2011": [("GST", "5", False), ("QST", "8.5", True)],
    "CA-ON": [("HST", "13", False)],
}


def _compound_gen(rng, i, seed):
    net = digits_amount(rng, 3, 8)
    if i % 3 == 0:
        names = rng.sample(COMPONENT_NAMES, rng.randint(3, 4))
        parts = [(names[0], rng.choice(COMPONENT_RATES), False), (names[1], rng.choice(COMPONENT_RATES), rng.random() < 0.5)]
        parts += [(name, rng.choice(COMPONENT_RATES), True) for name in names[2:]]
    elif i % 3 == 1:
        parts = SCHEMES[rng.choice(sorted(SCHEMES))]
    else:
        names = rng.sample(COMPONENT_NAMES, rng.randint(1, 3))
        parts = [(name, rng.choice(COMPONENT_RATES), rng.random() < 0.4) for name in names]
    return (net, [tuple(p) for p in parts])


def _components_text(parts):
    return joined(("%s %s%%%s" % (name, rate, " on tax" if compound else "")) for name, rate, compound in parts)


def _compound_row(lib, inp):
    net, parts = inp
    components = [lib.compound.component(name, rate, compound) for name, rate, compound in parts]
    results = lib.compound.compound_tax(net, components)
    return [major(net, "EUR"), _components_text(parts), joined("%s %s" % (r.name, major(r.tax, "EUR")) for r in results),
            major(sum(r.tax for r in results), "EUR")]


def _compound_call(inp):
    net, parts = inp
    return "compound_tax(%d, [%s])" % (net, ", ".join("component(%r, %r, %r)" % p for p in parts))


def _schemes_static(lib, rng, seed):
    return [[name, joined("%s %s%%%s" % (c.name, text(c.rate), " on tax" if c.compound else "") for c in lib.compound.SCHEMES[name])]
            for name in sorted(lib.compound.SCHEMES)]


def _scheme_total_gen(rng, i, seed):
    return (rng.choice(sorted(SCHEMES)), digits_amount(rng, 2, 8))


def _scheme_total_row(lib, inp):
    name, net = inp
    total = lib.compound.total_compound_tax(net, lib.compound.scheme(name))
    return [name, major(net, "EUR"), major(total, "EUR"), major(net + total, "EUR"), text(lib.calc.effective_rate(net, total))]


def chapter_19():
    return Chapter("19", "compound-tax", "Tax: compound tax", (
        "Some jurisdictions levy several taxes on one supply, and some of those taxes are levied on "
        "the others as well as on the net amount."), [
        Section("tc_components", "Components", (
            "A compound tax is a list of components, each with a name, a rate and a flag saying "
            "whether it is levied on tax. The components are worked out in the order listed, and "
            "each tax is rounded half-up to the minor unit as in [[s:te_rule]].")),
        Section("tc_rule", "Tax on tax", (
            "A component that is not levied on tax has the net amount as its base. A component that "
            "is levied on tax has as its base the net amount plus every tax worked out before it in "
            "the list, whether those taxes were themselves levied on tax or not. The total tax is "
            "the sum of the components' taxes.\n\n"
            "For a net of 100.00 with components of 5 percent, then 2 percent on tax, then 3 percent "
            "on tax, the taxes are 5.00, 2.10 (on 105.00) and 3.21 (on 107.10).\n\n"
            "[[tc_examples]] shows net amounts taxed under lists of components, with each "
            "component's tax and the total."),
            [Table("tc_examples", "Compound tax", ["Net", "Components", "Taxes", "Total tax"],
                   gen=_compound_gen, row=_compound_row,
                   note="Row {n}: {0} under {1} gives {2}.",
                   call=_compound_call,
                   imports=[("ledgerlite.tax.compound", "compound_tax"), ("ledgerlite.tax.compound", "component")],
                   test_class="CompoundTaxTest")]),
        Section("tc_schemes", "Named schemes", (
            "Some schemes are kept by name so that old documents can be re-issued. [[tc_schemes]] "
            "lists them."),
            [Table("tc_schemes", "Named schemes", ["Scheme", "Components"], static=_schemes_static)]),
        Section("tc_totals", "Totals under the named schemes", (
            "[[tc_totals]] shows the total tax under each named scheme on net amounts, with the gross "
            "and the effective rate of [[s:te_effective]]."),
            [Table("tc_totals", "Totals under the named schemes", ["Scheme", "Net", "Total tax", "Gross", "Effective rate %"],
                   gen=_scheme_total_gen, row=_scheme_total_row,
                   note="Row {n}: {1} under {0} carries {2} in tax, an effective rate of {4} percent.")]),
    ])


# --- chapter 20: document tax -----------------------------------------------------------

DOC_RATES = ["19", "7", "0", "20", "5.5", "10"]


def _doc_gen(rng, i, seed):
    rates = rng.sample(DOC_RATES, rng.randint(1, 3))
    lines = [(rng.randint(1, 99999) * rng.choice([1, 1, 1, 1, -1]), Decimal(rng.choice(rates))) for _ in range(rng.randint(2, 8))]
    return (lines,)


def _doc_row(lib, inp):
    lines = inp[0]
    per_line = lib.document.document_tax(lines, "line")
    per_doc = lib.document.document_tax(lines, "document")
    return [joined("%s@%s" % (major(n, "EUR"), text(r)) for n, r in lines),
            joined("%s: %s" % (text(t.rate), major(t.tax, "EUR")) for t in per_line),
            joined("%s: %s" % (text(t.rate), major(t.tax, "EUR")) for t in per_doc),
            major(sum(t.tax for t in per_line) - sum(t.tax for t in per_doc), "EUR")]


def chapter_20():
    return Chapter("20", "document-tax", "Tax: tax on a document", (
        "An invoice usually has several lines, at one or more rates. This chapter defines how the "
        "tax of a whole document is worked out and rounded."), [
        Section("td_group", "Grouping by rate", (
            "The lines of a document are grouped by rate. The result lists, for each rate, the sum "
            "of the nets at that rate (the base) and the tax at that rate, lowest rate first. A rate "
            "of 0 is listed like any other.")),
        Section("td_line", "Rounding per line", (
            "Under per-line rounding, the tax of each line is worked out and rounded as in "
            "[[s:te_rule]], and the tax of a rate is the sum of its lines' taxes. This is the "
            "default.")),
        Section("td_document", "Rounding per document", (
            "Under per-document rounding, the nets of each rate are added first and the tax of that "
            "sum is worked out and rounded once. The total tax of the document is the sum of the "
            "taxes of its rates in either case.\n\n"
            "[[td_examples]] shows documents as lists of net@rate, with the tax of each rate under "
            "both methods and the difference in total tax (per line less per document)."),
            [Table("td_examples", "Tax per line and per document", ["Lines", "Per line", "Per document", "Difference"],
                   gen=_doc_gen, row=_doc_row,
                   note="Row {n}: per line gives {1}, per document {2}.")]),
        Section("td_choice", "Choosing a method", (
            "A document states its method, and every amount on it follows that method. The method "
            "does not change the base of any rate, only the tax.")),
    ])


# --- chapter 21: treatment of cross-border supplies -------------------------------------


def _treat_gen(rng, i, seed):
    if i % 3 == 0:
        inside, outside = rng.choice(EU), rng.choice(NON_EU)
        supplier, customer = (inside, outside) if rng.random() < 0.5 else (outside, inside)
    else:
        supplier = rng.choice(JURISDICTIONS + EU[:6])
        customer = rng.choice(JURISDICTIONS + NON_EU[:3]) if rng.random() < 0.7 else supplier
    vat_id = ("%s%09d" % (customer, rng.randint(10 ** 8, 10 ** 9 - 1))) if rng.random() < 0.5 else None
    category = rng.choice(["standard", "standard", "standard", "reduced", "exempt"])
    return (supplier, customer, vat_id, category, rand_date(rng, date(2025, 1, 1), 730))


def _treat_row(lib, inp):
    supplier, customer, vat_id, category, on = inp
    ex = lib.exemptions
    s, c = ex.party(supplier), ex.party(customer, vat_id)
    kind = ex.treatment(s, c, category)
    try:
        rate = text(ex.supply_rate(s, c, category, on))
    except lib.taxrates.UnknownRate:
        rate = "no rate"
    return [supplier, customer, "business" if vat_id else "consumer", category, on.isoformat(), kind, rate]


def _notes_static(lib, rng, seed):
    return [[kind, lib.exemptions.invoice_note(kind) or "-"] for kind in lib.exemptions.TREATMENTS]


def _note_row(lib, inp):
    supplier, customer, vat_id, category, on = inp
    ex = lib.exemptions
    kind = ex.treatment(ex.party(supplier), ex.party(customer, vat_id), category)
    return [supplier, customer, vat_id or "-", category, kind, ex.invoice_note(kind) or "-"]


def chapter_21():
    return Chapter("21", "cross-border", "Tax: cross-border supplies", (
        "Where the supplier and the customer are in different countries, which tax applies "
        "depends on where each is and on whether the customer buys as a business. This chapter "
        "defines the treatment of a supply and the rate charged on the invoice."), [
        Section("tx_parties", "Parties", (
            "A party is a country code and, for a business, a VAT identification number. Codes are "
            "read in upper case. A customer with a VAT number buys as a business; a customer "
            "without one buys as a consumer. The EU member states are AT, BE, BG, CY, CZ, DE, DK, "
            "EE, ES, FI, FR, GR, HR, HU, IE, IT, LT, LU, LV, MT, NL, PL, PT, RO, SE, SI and SK.")),
        Section("tx_rules", "Treatment", (
            "The treatment of a supply is decided by these rules, in order; the first that applies "
            "decides.\n\n"
            "1. A supply in the exempt category is exempt.\n"
            "2. A supply where supplier and customer are in the same country is domestic.\n"
            "3. A supply where either party is outside the EU is an export: it carries no tax on "
            "the supplier's invoice.\n"
            "4. A supply between two EU countries to a business is reverse-charged: the customer "
            "accounts for the tax.\n"
            "5. Any other supply, between two EU countries to a consumer, is a distance sale.")),
        Section("tx_rate", "The rate on the invoice", (
            "A domestic supply carries the supplier's country's rate for the category on the "
            "supply date, and a distance sale the customer's country's rate. An export, a "
            "reverse-charged supply and an exempt supply carry a rate of 0. Where the country has no "
            "rate for the category, the rate cannot be found and the invoice cannot be made.\n\n"
            "[[tx_examples]] shows supplies with their treatment and rate."),
            [Table("tx_examples", "Treatment of supplies", ["Supplier", "Customer", "Buyer", "Category", "Date", "Treatment", "Rate %"],
                   gen=_treat_gen, row=_treat_row,
                   note="Row {n}: a {3} supply from {0} to a {2} in {1} is {5}.",
                   call=lambda inp: "treatment(party(%r), party(%r, %r), %r)" % (inp[0], inp[1], inp[2], inp[3]),
                   imports=[("ledgerlite.tax.exemptions", "treatment"), ("ledgerlite.tax.exemptions", "party")],
                   test_class="TreatmentTest")]),
        Section("tx_notes", "Invoice notes", (
            "Some treatments require a note on the invoice, listed in [[tx_notes]]. Domestic supplies "
            "and distance sales need none."),
            [Table("tx_notes", "Invoice notes", ["Treatment", "Note"], static=_notes_static)]),
        Section("tx_supplies", "Notes on supplies", (
            "[[tx_supplies]] shows supplies, with the customer's VAT number where there is one, and "
            "the note each invoice carries."),
            [Table("tx_supplies", "Invoice notes of supplies", ["Supplier", "Customer", "VAT number", "Category", "Treatment", "Note"],
                   gen=_treat_gen, row=_note_row,
                   note="Row {n}: a {3} supply from {0} to {1} is {4}.")]),
    ])


def chapters():
    return [chapter_01(), chapter_02(), chapter_03(), chapter_04(), chapter_05(), chapter_06(), chapter_07(),
            chapter_08(), chapter_09(), chapter_10(), chapter_11(), chapter_12(), chapter_13(), chapter_14(),
            chapter_15(), chapter_16(), chapter_17(), chapter_18(), chapter_19(), chapter_20(), chapter_21()]
