"""The data files of the ledgerlite corpus: currencies, rates, tax rates, holidays, the chart
of accounts and the reports tests' journal. None of it depends on the seed, since the
visible tests read it."""

import random
from datetime import date, timedelta
from decimal import ROUND_HALF_EVEN, Decimal

CURRENCIES = """\
AED,784,2,UAE Dirham
AFN,971,2,Afghani
ALL,008,2,Lek
AMD,051,2,Armenian Dram
ANG,532,2,Netherlands Antillean Guilder
AOA,973,2,Kwanza
ARS,032,2,Argentine Peso
AUD,036,2,Australian Dollar
AWG,533,2,Aruban Florin
AZN,944,2,Azerbaijan Manat
BAM,977,2,Convertible Mark
BBD,052,2,Barbados Dollar
BDT,050,2,Taka
BGN,975,2,Bulgarian Lev
BHD,048,3,Bahraini Dinar
BIF,108,0,Burundi Franc
BMD,060,2,Bermudian Dollar
BND,096,2,Brunei Dollar
BOB,068,2,Boliviano
BRL,986,2,Brazilian Real
BSD,044,2,Bahamian Dollar
BTN,064,2,Ngultrum
BWP,072,2,Pula
BYN,933,2,Belarusian Ruble
BZD,084,2,Belize Dollar
CAD,124,2,Canadian Dollar
CDF,976,2,Congolese Franc
CHF,756,2,Swiss Franc
CLF,990,4,Unidad de Fomento
CLP,152,0,Chilean Peso
CNY,156,2,Yuan Renminbi
COP,170,2,Colombian Peso
CRC,188,2,Costa Rican Colon
CUP,192,2,Cuban Peso
CVE,132,2,Cabo Verde Escudo
CZK,203,2,Czech Koruna
DJF,262,0,Djibouti Franc
DKK,208,2,Danish Krone
DOP,214,2,Dominican Peso
DZD,012,2,Algerian Dinar
EGP,818,2,Egyptian Pound
ERN,232,2,Nakfa
ETB,230,2,Ethiopian Birr
EUR,978,2,Euro
FJD,242,2,Fiji Dollar
GBP,826,2,Pound Sterling
GEL,981,2,Lari
GHS,936,2,Ghana Cedi
GMD,270,2,Dalasi
GNF,324,0,Guinean Franc
GTQ,320,2,Quetzal
GYD,328,2,Guyana Dollar
HKD,344,2,Hong Kong Dollar
HNL,340,2,Lempira
HTG,332,2,Gourde
HUF,348,2,Forint
IDR,360,2,Rupiah
ILS,376,2,New Israeli Sheqel
INR,356,2,Indian Rupee
IQD,368,3,Iraqi Dinar
IRR,364,2,Iranian Rial
ISK,352,0,Iceland Krona
JMD,388,2,Jamaican Dollar
JOD,400,3,Jordanian Dinar
JPY,392,0,Yen
KES,404,2,Kenyan Shilling
KGS,417,2,Som
KHR,116,2,Riel
KMF,174,0,Comorian Franc
KRW,410,0,Won
KWD,414,3,Kuwaiti Dinar
KYD,136,2,Cayman Islands Dollar
KZT,398,2,Tenge
LAK,418,2,Lao Kip
LBP,422,2,Lebanese Pound
LKR,144,2,Sri Lanka Rupee
LRD,430,2,Liberian Dollar
LSL,426,2,Loti
LYD,434,3,Libyan Dinar
MAD,504,2,Moroccan Dirham
MDL,498,2,Moldovan Leu
MGA,969,2,Malagasy Ariary
MKD,807,2,Denar
MMK,104,2,Kyat
MNT,496,2,Tugrik
MOP,446,2,Pataca
MRU,929,2,Ouguiya
MUR,480,2,Mauritius Rupee
MVR,462,2,Rufiyaa
MWK,454,2,Malawi Kwacha
MXN,484,2,Mexican Peso
MYR,458,2,Malaysian Ringgit
MZN,943,2,Mozambique Metical
NAD,516,2,Namibia Dollar
NGN,566,2,Naira
NIO,558,2,Cordoba Oro
NOK,578,2,Norwegian Krone
NPR,524,2,Nepalese Rupee
NZD,554,2,New Zealand Dollar
OMR,512,3,Rial Omani
PAB,590,2,Balboa
PEN,604,2,Sol
PGK,598,2,Kina
PHP,608,2,Philippine Peso
PKR,586,2,Pakistan Rupee
PLN,985,2,Zloty
PYG,600,0,Guarani
QAR,634,2,Qatari Rial
RON,946,2,Romanian Leu
RSD,941,2,Serbian Dinar
RUB,643,2,Russian Ruble
RWF,646,0,Rwanda Franc
SAR,682,2,Saudi Riyal
SBD,090,2,Solomon Islands Dollar
SCR,690,2,Seychelles Rupee
SDG,938,2,Sudanese Pound
SEK,752,2,Swedish Krona
SGD,702,2,Singapore Dollar
SLE,925,2,Leone
SOS,706,2,Somali Shilling
SRD,968,2,Surinam Dollar
STN,930,2,Dobra
SZL,748,2,Lilangeni
THB,764,2,Baht
TJS,972,2,Somoni
TMT,934,2,Turkmenistan New Manat
TND,788,3,Tunisian Dinar
TOP,776,2,Pa'anga
TRY,949,2,Turkish Lira
TTD,780,2,Trinidad and Tobago Dollar
TWD,901,2,New Taiwan Dollar
TZS,834,2,Tanzanian Shilling
UAH,980,2,Hryvnia
UGX,800,0,Uganda Shilling
USD,840,2,US Dollar
UYI,940,0,Uruguay Peso en Unidades Indexadas
UYU,858,2,Peso Uruguayo
UYW,927,4,Unidad Previsional
UZS,860,2,Uzbekistan Sum
VES,928,2,Bolivar Soberano
VND,704,0,Dong
VUV,548,0,Vatu
WST,882,2,Tala
XAF,950,0,CFA Franc BEAC
XCD,951,2,East Caribbean Dollar
XOF,952,0,CFA Franc BCEAO
XPF,953,0,CFP Franc
YER,886,2,Yemeni Rial
ZAR,710,2,Rand
ZMW,967,2,Zambian Kwacha
ZWG,924,2,Zimbabwe Gold
"""

# Starting rate per EUR on the first publication day; five significant digits.
RATE_STARTS = [
    ("AUD", "1.6520"),
    ("BHD", "0.40870"),
    ("CAD", "1.4710"),
    ("CHF", "0.95120"),
    ("CLP", "1012.4"),
    ("CNY", "7.8120"),
    ("CZK", "25.010"),
    ("DKK", "7.4600"),
    ("GBP", "0.85710"),
    ("HKD", "8.4510"),
    ("HUF", "395.40"),
    ("INR", "90.120"),
    ("ISK", "150.20"),
    ("JPY", "160.25"),
    ("KRW", "1452.3"),
    ("KWD", "0.33312"),
    ("MXN", "19.512"),
    ("NOK", "11.640"),
    ("NZD", "1.8040"),
    ("PLN", "4.3010"),
    ("SEK", "11.312"),
    ("SGD", "1.4530"),
    ("TND", "3.3810"),
    ("USD", "1.0842"),
    ("ZAR", "20.040"),
]

FIRST_PUBLICATION = date(2026, 1, 5)
PUBLICATIONS = 52

TAX_RATES = """\
AT,standard,20,2016-01-01
AT,intermediate,13,2016-01-01
AT,reduced,10,2016-01-01
BE,standard,21,1996-01-01
BE,intermediate,12,1996-01-01
BE,reduced,6,1996-01-01
CH,standard,7.7,2018-01-01
CH,standard,8.1,2024-01-01
CH,reduced,2.5,2018-01-01
CH,reduced,2.6,2024-01-01
CH,accommodation,3.7,2018-01-01
CH,accommodation,3.8,2024-01-01
DE,standard,19,2007-01-01
DE,standard,16,2020-07-01
DE,standard,19,2021-01-01
DE,reduced,7,2007-01-01
DE,reduced,5,2020-07-01
DE,reduced,7,2021-01-01
DE,zero,0,2023-01-01
DK,standard,25,1992-01-01
ES,standard,21,2012-09-01
ES,reduced,10,2012-09-01
ES,super_reduced,4,2012-09-01
FI,standard,24,2013-01-01
FI,standard,25.5,2024-09-01
FI,intermediate,14,2013-01-01
FI,intermediate,13.5,2025-01-01
FI,reduced,10,2013-01-01
FR,standard,20,2014-01-01
FR,intermediate,10,2014-01-01
FR,reduced,5.5,2014-01-01
FR,super_reduced,2.1,2014-01-01
GB,standard,20,2011-01-04
GB,reduced,5,1997-09-01
GB,zero,0,1973-04-01
IE,standard,23,2012-01-01
IE,standard,21,2020-09-01
IE,standard,23,2021-03-01
IE,intermediate,13.5,2003-01-01
IE,reduced,9,2011-07-01
IE,super_reduced,4.8,2005-01-01
IE,zero,0,1972-11-01
IT,standard,22,2013-10-01
IT,intermediate,10,2000-01-01
IT,reduced,5,2016-01-01
IT,super_reduced,4,2000-01-01
LU,standard,17,2015-01-01
LU,standard,16,2023-01-01
LU,standard,17,2024-01-01
LU,intermediate,14,2015-01-01
LU,intermediate,13,2023-01-01
LU,intermediate,14,2024-01-01
LU,reduced,8,2015-01-01
LU,reduced,7,2023-01-01
LU,reduced,8,2024-01-01
LU,super_reduced,3,2015-01-01
NL,standard,21,2012-10-01
NL,reduced,6,2001-01-01
NL,reduced,9,2019-01-01
NO,standard,25,2005-01-01
NO,intermediate,15,2016-01-01
NO,reduced,12,2016-01-01
PL,standard,23,2011-01-01
PL,intermediate,8,2011-01-01
PL,reduced,5,2011-01-01
PT,standard,23,2011-01-01
PT,intermediate,13,2011-01-01
PT,reduced,6,2011-01-01
SE,standard,25,1990-07-01
SE,reduced,12,2012-01-01
SE,super_reduced,6,2012-01-01
"""

CHART = """\
1000,Land and buildings,asset,fixed_assets
1010,Plant and machinery,asset,fixed_assets
1020,Office equipment,asset,fixed_assets
1030,Vehicles,asset,fixed_assets
1040,Computer equipment,asset,fixed_assets
1090,Accumulated depreciation,asset,fixed_assets
1100,Inventory,asset,current_assets
1200,Trade receivables,asset,current_assets
1210,Other receivables,asset,current_assets
1220,Prepayments,asset,current_assets
1300,Bank EUR,asset,current_assets
1310,Bank USD,asset,current_assets
1320,Bank GBP,asset,current_assets
1330,Bank CHF,asset,current_assets
1340,Petty cash,asset,current_assets
1400,Input VAT,asset,current_assets
2000,Trade payables,liability,current_liabilities
2100,Accruals,liability,current_liabilities
2200,Output VAT,liability,current_liabilities
2210,VAT settlement,liability,current_liabilities
2300,Wages payable,liability,current_liabilities
2400,Corporation tax payable,liability,current_liabilities
2500,Bank loan,liability,long_term_liabilities
2600,Lease liabilities,liability,long_term_liabilities
3000,Share capital,equity,equity
3100,Retained earnings,equity,equity
4000,Sales of products,income,revenue
4010,Sales of services,income,revenue
4020,Subscriptions,income,revenue
4100,Sales to the EU,income,revenue
4110,Export sales,income,revenue
4900,Other income,income,other_income
4910,Foreign exchange gains,income,other_income
4920,Interest income,income,other_income
5000,Cost of goods sold,expense,cost_of_sales
5010,Materials,expense,cost_of_sales
5020,Freight in,expense,cost_of_sales
5100,Subcontractors,expense,cost_of_sales
6000,Salaries,expense,operating_expenses
6010,Social security,expense,operating_expenses
6100,Rent,expense,operating_expenses
6110,Utilities,expense,operating_expenses
6200,Office supplies,expense,operating_expenses
6300,Travel,expense,operating_expenses
6310,Meals and entertainment,expense,operating_expenses
6400,Marketing,expense,operating_expenses
6500,Software,expense,operating_expenses
6600,Professional fees,expense,operating_expenses
6700,Insurance,expense,operating_expenses
6800,Depreciation,expense,operating_expenses
6900,Bank charges,expense,operating_expenses
7000,Interest expense,expense,finance_costs
7010,Foreign exchange losses,expense,finance_costs
8000,Income tax,expense,tax_expense
"""


def currencies_csv():
    return "code,number,exponent,name\n" + "".join(
        '%s,%s,%s,%s\n' % (code, number, exp, '"%s"' % name if "," in name else name)
        for code, number, exp, name in (line.split(",", 3) for line in CURRENCIES.splitlines())
    )


def _significant(value, digits=5):
    places = digits - value.adjusted() - 1
    return value.quantize(Decimal(1).scaleb(-places), rounding=ROUND_HALF_EVEN)


def publication_dates():
    return [FIRST_PUBLICATION + timedelta(weeks=k) for k in range(PUBLICATIONS)]


def rates_csv():
    rng = random.Random("ledgerlite-rates-2026")
    lines = ["date,currency,rate"]
    values = {code: Decimal(start) for code, start in RATE_STARTS}
    for k, day in enumerate(publication_dates()):
        for code, _ in RATE_STARTS:
            if k:
                step = Decimal(rng.randint(-120, 120)) / 10000
                values[code] = _significant(values[code] * (1 + step))
            lines.append("%s,%s,%s" % (day.isoformat(), code, format(values[code], "f")))
    return "\n".join(lines) + "\n"


def tax_rates_csv():
    return "jurisdiction,category,rate,valid_from\n" + TAX_RATES


def chart_csv():
    return "code,name,type,section\n" + CHART


def easter(year):
    a = year % 19
    b, c = divmod(year, 100)
    d, e = divmod(b, 4)
    f = (b + 8) // 25
    g = (b - f + 1) // 3
    h = (19 * a + b - d - g + 15) % 30
    i, k = divmod(c, 4)
    l = (32 + 2 * e + 2 * i - h - k) % 7
    m = (a + 11 * h + 22 * l) // 451
    month, day = divmod(h + l - 7 * m + 114, 31)
    return date(year, month, day + 1)


def _nth_weekday(year, month, weekday, n):
    d = date(year, month, 1)
    while d.weekday() != weekday:
        d += timedelta(days=1)
    return d + timedelta(weeks=n - 1)


def _last_weekday(year, month, weekday):
    d = date(year + (month // 12), month % 12 + 1, 1) - timedelta(days=1)
    while d.weekday() != weekday:
        d -= timedelta(days=1)
    return d


def _gb(year):
    e = easter(year)
    days = []
    taken = set()

    def substitute(d, name):
        while d.weekday() >= 5 or d in taken:
            d += timedelta(days=1)
        taken.add(d)
        days.append((d, name))

    substitute(date(year, 1, 1), "New Year's Day")
    days.append((e - timedelta(days=2), "Good Friday"))
    days.append((e + timedelta(days=1), "Easter Monday"))
    days.append((_nth_weekday(year, 5, 0, 1), "Early May bank holiday"))
    days.append((_last_weekday(year, 5, 0), "Spring bank holiday"))
    days.append((_last_weekday(year, 8, 0), "Summer bank holiday"))
    substitute(date(year, 12, 25), "Christmas Day")
    substitute(date(year, 12, 26), "Boxing Day")
    return days


def _us_observed(d):
    if d.weekday() == 5:
        return d - timedelta(days=1)
    if d.weekday() == 6:
        return d + timedelta(days=1)
    return d


def _us(year):
    return [
        (_us_observed(date(year, 1, 1)), "New Year's Day"),
        (_nth_weekday(year, 1, 0, 3), "Martin Luther King Jr. Day"),
        (_nth_weekday(year, 2, 0, 3), "Washington's Birthday"),
        (_last_weekday(year, 5, 0), "Memorial Day"),
        (_us_observed(date(year, 6, 19)), "Juneteenth"),
        (_us_observed(date(year, 7, 4)), "Independence Day"),
        (_nth_weekday(year, 9, 0, 1), "Labor Day"),
        (_nth_weekday(year, 10, 0, 2), "Columbus Day"),
        (_us_observed(date(year, 11, 11)), "Veterans Day"),
        (_nth_weekday(year, 11, 3, 4), "Thanksgiving Day"),
        (_us_observed(date(year, 12, 25)), "Christmas Day"),
    ]


def _de(year):
    e = easter(year)
    return [
        (date(year, 1, 1), "Neujahr"),
        (e - timedelta(days=2), "Karfreitag"),
        (e + timedelta(days=1), "Ostermontag"),
        (date(year, 5, 1), "Tag der Arbeit"),
        (e + timedelta(days=39), "Christi Himmelfahrt"),
        (e + timedelta(days=50), "Pfingstmontag"),
        (date(year, 10, 3), "Tag der Deutschen Einheit"),
        (date(year, 12, 25), "1. Weihnachtstag"),
        (date(year, 12, 26), "2. Weihnachtstag"),
    ]


def _fr(year):
    e = easter(year)
    return [
        (date(year, 1, 1), "Jour de l'an"),
        (e + timedelta(days=1), "Lundi de Paques"),
        (date(year, 5, 1), "Fete du Travail"),
        (date(year, 5, 8), "Victoire 1945"),
        (e + timedelta(days=39), "Ascension"),
        (e + timedelta(days=50), "Lundi de Pentecote"),
        (date(year, 7, 14), "Fete nationale"),
        (date(year, 8, 15), "Assomption"),
        (date(year, 11, 1), "Toussaint"),
        (date(year, 11, 11), "Armistice 1918"),
        (date(year, 12, 25), "Noel"),
    ]


def _ch(year):
    e = easter(year)
    return [
        (date(year, 1, 1), "Neujahrstag"),
        (date(year, 1, 2), "Berchtoldstag"),
        (e - timedelta(days=2), "Karfreitag"),
        (e + timedelta(days=1), "Ostermontag"),
        (date(year, 5, 1), "Tag der Arbeit"),
        (e + timedelta(days=39), "Auffahrt"),
        (e + timedelta(days=50), "Pfingstmontag"),
        (date(year, 8, 1), "Bundesfeier"),
        (date(year, 12, 25), "Weihnachtstag"),
        (date(year, 12, 26), "Stephanstag"),
    ]


def _se(year):
    e = easter(year)
    midsummer_eve = date(year, 6, 19)
    while midsummer_eve.weekday() != 4:
        midsummer_eve += timedelta(days=1)
    return [
        (date(year, 1, 1), "Nyarsdagen"),
        (date(year, 1, 6), "Trettondedag jul"),
        (e - timedelta(days=2), "Langfredagen"),
        (e + timedelta(days=1), "Annandag pask"),
        (date(year, 5, 1), "Forsta maj"),
        (e + timedelta(days=39), "Kristi himmelfardsdag"),
        (date(year, 6, 6), "Sveriges nationaldag"),
        (midsummer_eve, "Midsommarafton"),
        (date(year, 12, 24), "Julafton"),
        (date(year, 12, 25), "Juldagen"),
        (date(year, 12, 26), "Annandag jul"),
        (date(year, 12, 31), "Nyarsafton"),
    ]


HOLIDAY_RULES = {"CH": _ch, "DE": _de, "FR": _fr, "GB": _gb, "SE": _se, "US": _us}
HOLIDAY_YEARS = range(2024, 2031)


def holiday_list():
    out = []
    for region in sorted(HOLIDAY_RULES):
        for year in HOLIDAY_YEARS:
            for d, name in sorted(HOLIDAY_RULES[region](year)):
                out.append((region, d, name))
    return out


def holidays_csv():
    return "region,date,name\n" + "".join("%s,%s,%s\n" % (r, d.isoformat(), n) for r, d, n in holiday_list())


# The reports tests' journal: the first quarter of 2026 of a small trading company.
_CUSTOMERS = ["Alder & Co", "Birchwood Ltd", "Cedar Foods", "Dunmore GmbH", "Elm Street Cafe", "Fernhill BV"]
_SUPPLIERS = ["Granite Supplies", "Harbour Freight", "Ironbark Software", "Juniper Office"]


def journal_rows(rng):
    """(date, reference, account, amount in cents, tax code, partner) rows of a first quarter."""
    rows = []

    def entry(day, ref, postings):
        for account, amount, tax_code, partner in postings:
            rows.append((day, ref, account, amount, tax_code, partner))

    entry(date(2026, 1, 1), "OPEN-2026", [
        ("1300", 8450000, "", ""),
        ("1200", 1236000, "", ""),
        ("1100", 2210000, "", ""),
        ("1020", 1840000, "", ""),
        ("2000", -985000, "", ""),
        ("2500", -6000000, "", ""),
        ("3000", -2500000, "", ""),
        ("3100", -4251000, "", ""),
    ])
    sale_no = 0
    purchase_no = 0
    day = date(2026, 1, 2)
    while day <= date(2026, 3, 31):
        if day.weekday() < 5:
            for _ in range(rng.choice([1, 1, 2, 2, 3])):
                sale_no += 1
                customer = rng.choice(_CUSTOMERS)
                kind = rng.choice(["S", "S", "S", "S", "ES", "X"])
                net = rng.randint(5000, 600000)
                account = {"S": rng.choice(["4000", "4010", "4020"]), "ES": "4100", "X": "4110"}[kind]
                ref = "INV-2026-%04d" % sale_no
                if kind == "S":
                    vat = (net * 19 + 50) // 100
                    entry(day, ref, [("1200", net + vat, "", customer), (account, -net, "S", customer), ("2200", -vat, "SV", customer)])
                else:
                    entry(day, ref, [("1200", net, "", customer), (account, -net, kind, customer)])
            if rng.random() < 0.6:
                purchase_no += 1
                supplier = rng.choice(_SUPPLIERS)
                kind = rng.choice(["P", "P", "P", "EP"])
                net = rng.randint(5000, 400000)
                account = rng.choice(["5000", "5010", "5020", "6200", "6300", "6400", "6500", "6600"])
                ref = "BILL-2026-%04d" % purchase_no
                vat = (net * 19 + 50) // 100
                if kind == "P":
                    entry(day, ref, [(account, net, "P", supplier), ("1400", vat, "PV", supplier), ("2000", -(net + vat), "", supplier)])
                else:
                    entry(day, ref, [(account, net, "EP", supplier), ("1400", vat, "AI", supplier), ("2200", -vat, "AV", supplier), ("2000", -net, "", supplier)])
            if rng.random() < 0.5:
                amount = rng.randint(200000, 1500000)
                entry(day, "RCPT-%s" % day.strftime("%m%d"), [("1300", amount, "", ""), ("1200", -amount, "", "")])
        if day.day == 25:
            entry(day, "PAY-%s" % day.strftime("%Y-%m"), [("6000", 1820000, "", ""), ("6010", 382200, "", ""), ("1300", -2202200, "", "")])
        if day.day == 1 and day.month > 1 or day == date(2026, 1, 2):
            entry(day, "RENT-%s" % day.strftime("%Y-%m"), [("6100", 640000, "P", "Northgate Estates"), ("1400", 121600, "PV", "Northgate Estates"), ("1300", -761600, "", "")])
        if day.day == 28:
            entry(day, "BANK-%s" % day.strftime("%Y-%m"), [("6900", 4350, "", ""), ("1300", -4350, "", "")])
        day += timedelta(days=1)
    entry(date(2026, 3, 31), "DEPR-2026-Q1", [("6800", 153300, "", ""), ("1090", -153300, "", "")])
    entry(date(2026, 3, 31), "INT-2026-Q1", [("7000", 52500, "", ""), ("1300", -52500, "", "")])
    return rows


def journal_csv():
    lines = ["date,reference,account,debit,credit,currency,tax_code,partner"]
    for day, ref, account, amount, tax_code, partner in journal_rows(random.Random("ledgerlite-journal-2026q1")):
        debit = format(Decimal(amount).scaleb(-2), "f") if amount > 0 else ""
        credit = format(Decimal(-amount).scaleb(-2), "f") if amount < 0 else ""
        row = [day.isoformat(), ref, account, debit, credit, "EUR", tax_code, partner]
        lines.append(",".join(_csv_cell(cell) for cell in row))
    return "\n".join(lines) + "\n"


def _csv_cell(text):
    if any(ch in text for ch in ',"\n'):
        return '"%s"' % text.replace('"', '""')
    return text


def data_files():
    """Repository path -> content of every generated data file."""
    return {
        "ledgerlite/currency/data/currencies.csv": currencies_csv(),
        "ledgerlite/currency/data/rates.csv": rates_csv(),
        "ledgerlite/tax/data/rates.csv": tax_rates_csv(),
        "ledgerlite/calendar/data/holidays.csv": holidays_csv(),
        "ledgerlite/reports/data/chart.csv": chart_csv(),
        "tests/reports/fixtures/journal_2026q1.csv": journal_csv(),
    }
