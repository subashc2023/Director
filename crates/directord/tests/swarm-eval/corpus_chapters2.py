"""The spec's chapters 22 to 42 (calendar, invoices, schedules, reports), the errata
entries and the plan for the hidden tests."""

from datetime import date, timedelta
from decimal import Decimal

import corpus_data
from corpus_chapters import (
    EXPONENT,
    TAX_ROWS,
    Chapter,
    Section,
    Table,
    company_rows,
    digits_amount,
    dl,
    dq,
    joined,
    journal_for,
    major,
    ml,
    q10,
    rand_date,
    rand_decimal,
    text,
)

REGIONS = ["CH", "DE", "FR", "GB", "SE", "US"]
HOLIDAYS = corpus_data.holiday_list()
CUSTOMERS = ["Alder & Co", "Birchwood Ltd", "Cedar Foods", "Dunmore GmbH", "Elm Street Cafe", "Fernhill BV"]


def _days_in_month(year, month):
    if month == 12:
        return 31
    return (date(year, month + 1, 1) - timedelta(days=1)).day


def _month_end(year, month):
    return date(year, month, _days_in_month(year, month))


def _random_month_end(rng, years=(2024, 2030), short=False):
    year = rng.randint(*years)
    month = rng.choice([2, 4, 6, 9, 11, 2]) if short else rng.randint(1, 12)
    return _month_end(year, month)


# --- chapter 22: holidays ---------------------------------------------------------------


def _holidays_static(lib, rng, seed):
    rows = []
    for region in lib.holidays.regions():
        for day, name in lib.holidays.holidays(region, 2026):
            rows.append([region, day.isoformat(), day.strftime("%A"), name])
    return rows


def _holiday_gen(rng, i, seed):
    if rng.random() < 0.45:
        region, day, _ = rng.choice(HOLIDAYS)
        if rng.random() < 0.3:
            region = rng.choice(REGIONS)
    else:
        region, day = rng.choice(REGIONS), rand_date(rng, date(2024, 1, 1), 7 * 365)
    return (region, day)


def _holiday_row(lib, inp):
    region, day = inp
    name = lib.holidays.holiday_name(day, region) or "-"
    return [region, day.isoformat(), day.strftime("%A"), name, "yes" if lib.business.is_business_day(day, region) else "no"]


def _month_days_gen(rng, i, seed):
    return (rng.choice(REGIONS), rng.randint(2024, 2030), rng.randint(1, 12))


def _month_days_row(lib, inp):
    region, year, month = inp
    b = lib.business
    return [region, "%d-%02d" % (year, month), str(b.business_days_in_month(year, month, region)),
            b.following(date(year, month, 1), region).isoformat(), b.last_business_day(year, month, region).isoformat()]


def chapter_22():
    return Chapter("22", "holidays", "Calendar: holidays", (
        "Business-day rules depend on public holidays, which differ by region. The library ships "
        "the public holidays of six regions for the years 2024 to 2030."), [
        Section("ho_regions", "Regions", (
            "A region is a country code: CH, DE, FR, GB, SE or US. Region codes are read in upper "
            "case. A region not in the data is refused. Each region has a single list for the "
            "whole country: holidays kept only in some German states are not included, and for CH "
            "the list holds the holidays kept in most cantons, Berchtoldstag among them.")),
        Section("ho_rules", "Moved holidays", (
            "In GB, a holiday that falls on a weekend is replaced by a substitute day, the next "
            "weekday that is not already a holiday, and the data lists the substitute day under "
            "the holiday's name. In the US, a holiday that falls on a Saturday is observed on the "
            "Friday before and one that falls on a Sunday on the Monday after; the data lists the "
            "observed day. In the other regions a holiday on a weekend is simply lost.\n\n"
            "[[ho_2026]] lists the holidays of 2026 in every region."),
            [Table("ho_2026", "Public holidays in 2026", ["Region", "Date", "Weekday", "Holiday"], static=_holidays_static)]),
        Section("ho_lookup", "Lookups", (
            "A date is a holiday in a region when it is in the region's list. A date is a business "
            "day in a region when it is a weekday and not a holiday there ([[s:bd_days]]).\n\n"
            "[[ho_lookup]] shows dates with the holiday, if any, and whether the date is a business "
            "day."),
            [Table("ho_lookup", "Holiday lookups", ["Region", "Date", "Weekday", "Holiday", "Business day"],
                   gen=_holiday_gen, row=_holiday_row,
                   note="Row {n}: {1} ({2}) in {0}: holiday {3}, business day {4}.")]),
        Section("ho_months", "Business days in a month", (
            "The business days of a month are counted by the rule of [[s:bd_days]]. The first "
            "business day of a month is its first day moved under the following convention, and "
            "the last business day its last day moved under the preceding convention.\n\n"
            "[[ho_months]] shows months with their business days."),
            [Table("ho_months", "Business days in a month", ["Region", "Month", "Business days", "First", "Last"],
                   gen=_month_days_gen, row=_month_days_row,
                   note="Row {n}: {1} in {0} has {2} business days, from {3} to {4}.")]),
    ])


# --- chapter 23: business days ----------------------------------------------------------

ADJUSTMENTS = ("following", "modified_following", "preceding", "modified_preceding")


def _adjust_gen(rng, i, seed):
    region = rng.choice(REGIONS)
    roll = rng.random()
    if roll < 0.35:
        end = _random_month_end(rng)
        day = end - timedelta(days=rng.randint(0, 3))
    elif roll < 0.7:
        holiday_region, holiday, _ = rng.choice(HOLIDAYS)
        region = holiday_region
        day = holiday + timedelta(days=rng.randint(-1, 1))
    else:
        day = rand_date(rng, date(2024, 1, 1), 7 * 365)
    return (region, day)


def _adjust_row(lib, inp):
    region, day = inp
    return [region, day.isoformat(), day.strftime("%a")] + [lib.business.adjust(day, c, region).isoformat() for c in ADJUSTMENTS]


def _count_gen(rng, i, seed):
    region = rng.choice(REGIONS)
    start = rand_date(rng, date(2024, 1, 1), 6 * 365)
    return (region, start, rng.randint(-10, 25), start + timedelta(days=rng.randint(1, 70)))


def _count_row(lib, inp):
    region, start, n, end = inp
    b = lib.business
    return [region, start.isoformat(), str(n), b.add_business_days(start, n, region).isoformat(), end.isoformat(),
            str(b.business_days_between(start, end, region))]


def chapter_23():
    return Chapter("23", "business-days", "Calendar: business days", (
        "Payment dates and due dates that fall on a weekend or holiday are moved to a business day "
        "by a convention. This chapter defines business days, the conventions and counting."), [
        Section("bd_days", "Business days", (
            "A business day is a Monday to Friday that is not a holiday in the region. Without a "
            "region, every Monday to Friday is a business day.")),
        Section("bd_conventions", "Conventions", (
            "A business-day convention moves a date that is not a business day:\n\n"
            "- unadjusted leaves it where it is;\n"
            "- following moves it to the next business day;\n"
            "- modified_following moves it to the next business day unless that is in the next "
            "month, in which case it moves to the previous business day instead;\n"
            "- preceding moves it to the previous business day;\n"
            "- modified_preceding moves it to the previous business day unless that is in the "
            "previous month, in which case it moves to the next business day instead.\n\n"
            "A business day is never moved. An unknown convention is refused.\n\n"
            "[[bd_adjust]] shows dates moved under each convention."),
            [Table("bd_adjust", "Business-day conventions",
                   ["Region", "Date", "Day", "Following", "Modified following", "Preceding", "Modified preceding"],
                   gen=_adjust_gen, row=_adjust_row,
                   note="Row {n}: {1} in {0} moves to {3} following and {4} modified following.",
                   call=lambda inp: "tuple(adjust(%s, convention, %r) for convention in %r)" % (dl(inp[1]), inp[0], ADJUSTMENTS),
                   imports=[("ledgerlite.calendar.business", "adjust")], test_class="BusinessDayTest")]),
        Section("bd_counting", "Counting business days", (
            "Adding n business days to a date steps one calendar day at a time, forward for a "
            "positive n and backward for a negative n, and counts the business days it lands on "
            "until it has counted n; the start date itself is not counted. Adding zero business "
            "days leaves the date unchanged, even when it is not a business day.\n\n"
            "The business days between a start and an end date are those on or after the start and "
            "before the end; the count is negative when the end is before the start.\n\n"
            "[[bd_counting]] shows business days added to dates and counted between dates."),
            [Table("bd_counting", "Adding and counting business days",
                   ["Region", "Start", "n", "Start + n business days", "End", "Business days, start to end"],
                   gen=_count_gen, row=_count_row,
                   note="Row {n}: {2} business days from {1} in {0} is {3}.")]),
    ])


# --- chapter 24: 30/360 -----------------------------------------------------------------

FEB_ENDS = [date(2025, 2, 28), date(2026, 2, 28), date(2027, 2, 28), date(2028, 2, 29), date(2029, 2, 28)]


def _thirty_gen(rng, i, seed):
    if i % 2 == 0:
        start = rng.choice(FEB_ENDS)
    elif rng.random() < 0.4:
        start = _random_month_end(rng, (2025, 2028)) - timedelta(days=rng.choice([0, 0, 1]))
    else:
        start = rand_date(rng, date(2025, 1, 1), 4 * 365)
    end = start + timedelta(days=rng.randint(1, 1100))
    if rng.random() < 0.4:
        end = _month_end(end.year, end.month)
    return (start, end)


def _thirty_row(lib, inp):
    start, end = inp
    dc = lib.daycount
    return [start.isoformat(), end.isoformat(), str(dc.day_count(start, end, "30/360 US")),
            text(q10(dc.year_fraction(start, end, "30/360 US")))]


def _thirty_e_gen(rng, i, seed):
    if rng.random() < 0.4:
        start = _random_month_end(rng, (2025, 2028), short=rng.random() < 0.5)
    else:
        start = rand_date(rng, date(2025, 1, 1), 4 * 365)
    end = start + timedelta(days=rng.randint(1, 1100))
    if rng.random() < 0.5:
        end = _month_end(end.year, end.month)
    maturity = end if rng.random() < 0.5 else end + timedelta(days=rng.randint(1, 400))
    return (start, end, maturity)


def _thirty_e_row(lib, inp):
    start, end, maturity = inp
    dc = lib.daycount
    return [start.isoformat(), end.isoformat(), maturity.isoformat(), str(dc.day_count(start, end, "30E/360")),
            str(dc.day_count(start, end, "30E/360 ISDA", maturity))]


def chapter_24():
    return Chapter("24", "day-counts-30-360", "Calendar: 30/360 day counts", (
        "Day-count conventions say how many days, and what fraction of a year, lie between two "
        "dates for the purpose of interest. The 30/360 family treats every month as 30 days and "
        "every year as 360."), [
        Section("dc_formula", "The 30/360 formula", (
            "For a start date Y1-M1-D1 and an end date Y2-M2-D2, after the day numbers D1 and D2 "
            "have been adjusted by the convention's rules, the day count is\n\n"
            "    360 x (Y2 - Y1) + 30 x (M2 - M1) + (D2 - D1)\n\n"
            "and the year fraction is the day count divided by 360. When the end is before the "
            "start, the day count is minus the day count from the end to the start. Conventions are "
            "named as in this chapter; the aliases 30/360 and bond basis name 30/360 US, and "
            "eurobond basis names 30E/360.")),
        Section("dc_us", "30/360 US", (
            "Under 30/360 US the day numbers are adjusted in this order:\n\n"
            "1. If D1 is 31, change D1 to 30.\n"
            "2. If D2 is 31 and D1 is now 30, change D2 to 30.\n\n"
            "No other adjustment is made.\n\n"
            "[[dc_us]] shows day counts and year fractions under 30/360 US. Fractions are shown to "
            "ten decimal places."),
            [Table("dc_us", "30/360 US", ["Start", "End", "Days", "Year fraction"],
                   gen=_thirty_gen, row=_thirty_row,
                   note="Row {n}: from {0} to {1} is {2} days under 30/360 US.",
                   call=lambda inp: "day_count(%s, %s, '30/360 US')" % (dl(inp[0]), dl(inp[1])),
                   imports=[("ledgerlite.calendar.daycount", "day_count")], test_class="ThirtyThreeSixtyTest")],
                rule_for="D4"),
        Section("dc_e", "30E/360", (
            "Under 30E/360 (eurobond basis), D1 and D2 are each changed to 30 when they are 31. "
            "February is not treated specially.")),
        Section("dc_e_isda", "30E/360 ISDA", (
            "Under 30E/360 ISDA, D1 is changed to 30 when it is 31 or when the start date is the "
            "last day of February. D2 is changed to 30 when it is 31, or when the end date is the "
            "last day of February and is not the maturity date of the instrument. Without a "
            "maturity date, the end date is never treated as the maturity date.\n\n"
            "[[dc_e]] shows day counts under 30E/360 and 30E/360 ISDA, with the maturity date used "
            "by the second."),
            [Table("dc_e", "30E/360 and 30E/360 ISDA", ["Start", "End", "Maturity", "30E/360", "30E/360 ISDA"],
                   gen=_thirty_e_gen, row=_thirty_e_row,
                   note="Row {n}: from {0} to {1} is {3} days under 30E/360 and {4} under 30E/360 ISDA.")]),
    ])


# --- chapter 25: actual day counts ------------------------------------------------------


def _actual_gen(rng, i, seed):
    start = rand_date(rng, date(2023, 1, 1), 6 * 365)
    if rng.random() < 0.3:
        start = date(start.year, 12, rng.randint(15, 31))
    return (start, start + timedelta(days=rng.randint(1, 900)))


def _actual_row(lib, inp):
    start, end = inp
    yf = lib.daycount.year_fraction
    return [start.isoformat(), end.isoformat(), str((end - start).days), text(q10(yf(start, end, "ACT/360"))),
            text(q10(yf(start, end, "ACT/365F"))), text(q10(yf(start, end, "ACT/ACT ISDA")))]


def _years_static(lib, rng, seed):
    m = lib.months
    return [[str(y), "yes" if m.is_leap(y) else "no", str(m.days_in_year(y)), str(m.days_in_month(y, 2))] for y in range(1996, 2041)]


def _all_conventions_gen(rng, i, seed):
    start = rand_date(rng, date(2024, 1, 1), 5 * 365)
    if rng.random() < 0.3:
        start = _random_month_end(rng, (2024, 2028))
    end = start + timedelta(days=rng.randint(1, 700))
    if rng.random() < 0.3:
        end = _month_end(end.year, end.month)
    return (start, end)


def _all_conventions_row(lib, inp):
    start, end = inp
    dc = lib.daycount.day_count
    return [start.isoformat(), end.isoformat()] + [str(dc(start, end, name)) for name in ("ACT/360", "30/360 US", "30E/360", "30E/360 ISDA")]


def chapter_25():
    return Chapter("25", "day-counts-actual", "Calendar: actual day counts", (
        "The actual conventions count the real number of days between two dates and differ only "
        "in the length of year they divide by."), [
        Section("da_days", "Actual days", (
            "Under every actual convention the day count is the number of calendar days from the "
            "start to the end: the end minus the start. The start is counted and the end is not.")),
        Section("da_fixed", "ACT/360 and ACT/365F", (
            "Under ACT/360 the year fraction is the day count divided by 360, and under ACT/365F "
            "(ACT/365 fixed) divided by 365, whatever the years involved.")),
        Section("da_isda", "ACT/ACT ISDA", (
            "Under ACT/ACT ISDA the span is cut at each 1 January it crosses. Each piece's days are "
            "divided by the number of days in its calendar year, 365 or 366, and the pieces are "
            "added. A span within one year is its days over that year's length.\n\n"
            "[[da_fractions]] shows day counts and year fractions under the three actual "
            "conventions, to ten decimal places."),
            [Table("da_fractions", "Actual day counts and year fractions", ["Start", "End", "Days", "ACT/360", "ACT/365F", "ACT/ACT ISDA"],
                   gen=_actual_gen, row=_actual_row,
                   note="Row {n}: {2} days from {0} to {1} are {5} of a year under ACT/ACT ISDA.")]),
        Section("da_leap", "Leap years", (
            "A year is a leap year when it is divisible by 4, except that a year divisible by 100 "
            "is a leap year only when it is also divisible by 400. [[da_years]] lists the years "
            "1996 to 2040."),
            [Table("da_years", "Leap years", ["Year", "Leap year", "Days", "Days in February"], static=_years_static)]),
        Section("da_compare", "Conventions compared", (
            "[[da_compare]] gives the day count between the same dates under the actual "
            "conventions and the three 30/360 conventions of chapter 24, the last without a "
            "maturity date."),
            [Table("da_compare", "Day counts under each convention", ["Start", "End", "Actual", "30/360 US", "30E/360", "30E/360 ISDA"],
                   gen=_all_conventions_gen, row=_all_conventions_row,
                   note="Row {n}: from {0} to {1} is {2} actual days and {4} under 30E/360.")]),
    ])


# --- chapter 26: adding months ----------------------------------------------------------


def _months_gen(rng, i, seed):
    if i % 3 == 0:
        start = _random_month_end(rng, (2024, 2029), short=True)
    elif i % 3 == 1:
        start = _random_month_end(rng, (2024, 2029)) - timedelta(days=rng.randint(0, 2))
    else:
        start = rand_date(rng, date(2024, 1, 1), 6 * 365)
    n = 0
    while n == 0:
        n = rng.randint(-24, 36)
    return (start, n)


def _months_row(lib, inp):
    start, n = inp
    m = lib.months
    return [start.isoformat(), str(n), m.add_months(start, n).isoformat(), m.add_months(start, n, True).isoformat()]


def _between_gen(rng, i, seed):
    start = rand_date(rng, date(2024, 1, 1), 5 * 365)
    if rng.random() < 0.3:
        start = _random_month_end(rng, (2024, 2028))
    end = start + timedelta(days=rng.randint(-400, 1200))
    return (start, end)


def _between_row(lib, inp):
    start, end = inp
    return [start.isoformat(), end.isoformat(), str(lib.months.months_between(start, end))]


def chapter_26():
    return Chapter("26", "adding-months", "Calendar: adding months", (
        "Schedules and payment terms move dates by whole months. Months have different lengths, so "
        "the day of the month cannot always be kept."), [
        Section("mo_rule", "Adding months", (
            "Adding n months to a date moves it to the same day n months later (or earlier, for a "
            "negative n). Where the target month has no such day, the result is the target month's "
            "last day: 2026-01-31 plus one month is 2026-02-28, and 2026-03-31 plus one month is "
            "2026-04-30.")),
        Section("mo_eom", "The end-of-month rule", (
            "When the end-of-month rule is asked for and the start date is the last day of its "
            "month, the result is the last day of the target month, whatever its length: 2026-02-28 "
            "plus one month is 2026-03-31, and 2026-04-30 plus two months is 2026-06-30. A start date "
            "that is not the last day of its month is moved as without the rule.\n\n"
            "[[mo_add]] shows dates moved by months, without and with the end-of-month rule."),
            [Table("mo_add", "Adding months", ["Start", "Months", "Result", "Result, end-of-month rule"],
                   gen=_months_gen, row=_months_row,
                   note="Row {n}: {0} plus {1} months is {2}, or {3} under the end-of-month rule.",
                   call=lambda inp: "(add_months(%s, %d), add_months(%s, %d, True))" % (dl(inp[0]), inp[1], dl(inp[0]), inp[1]),
                   imports=[("ledgerlite.calendar.months", "add_months")], test_class="AddMonthsTest")]),
        Section("mo_between", "Whole months between dates", (
            "The whole months from a start date to an end date are the largest number n such that "
            "the start plus n months, without the end-of-month rule, is not after the end. The count "
            "is negative when the end is before the start.\n\n[[mo_between]] gives examples."),
            [Table("mo_between", "Whole months between dates", ["Start", "End", "Months"],
                   gen=_between_gen, row=_between_row,
                   note="Row {n}: from {0} to {1} is {2} whole months.")]),
    ])


# --- chapter 27: date parsing -----------------------------------------------------------

MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
          "November", "December"]
BAD_DATES = ["2026-13-01", "31.02.2026", "March 7, 2026", "2026/03/07", "7-3-26", "2026-02-30", "32.01.2026",
             "7 Marchh 2026", "2026-1-", "07.03.26", "1.1", "2026 03 07"]


def _parse_gen(rng, i, seed):
    d = rand_date(rng, date(2020, 1, 1), 11 * 365)
    form = rng.randrange(12)
    if form in (1, 3, 5, 7, 8):
        d = date(d.year, rng.randint(1, 9) if rng.random() < 0.7 else d.month, rng.randint(1, 9))
    if form == 0:
        t = d.strftime("%Y-%m-%d")
    elif form == 1:
        t = "%d-%d-%d" % (d.year, d.month, d.day)
    elif form == 2:
        t = d.strftime("%d.%m.%Y")
    elif form == 3:
        t = "%d.%d.%d" % (d.day, d.month, d.year)
    elif form == 4:
        t = d.strftime("%d/%m/%Y")
    elif form == 5:
        t = "%d/%d/%d" % (d.day, d.month, d.year)
    elif form == 6:
        t = "%02d %s %d" % (d.day, MONTHS[d.month - 1][:3], d.year)
    elif form == 7:
        t = "%d %s %d" % (d.day, MONTHS[d.month - 1][:3], d.year)
    elif form == 8:
        t = "%d %s %d" % (d.day, MONTHS[d.month - 1], d.year)
    elif form == 9:
        t = d.strftime("%Y%m%d")
    elif form == 10:
        t = "  %s   %s  " % (d.strftime("%d"), MONTHS[d.month - 1] + " " + str(d.year))
    else:
        t = rng.choice(BAD_DATES)
    return (t,)


def _parse_row(lib, inp):
    try:
        result = lib.dates.parse_date(inp[0]).isoformat()
    except lib.dates.DateError:
        result = "rejected"
    return ["`%s`" % inp[0], result]


def _format_gen(rng, i, seed):
    return (rand_date(rng, date(2000, 1, 1), 40 * 365),)


def _format_row(lib, inp):
    return [inp[0].isoformat(), lib.dates.format_long(inp[0]), inp[0].strftime("%d.%m.%Y")]


def _forms_row(lib, inp):
    d = inp[0]
    forms = [d.strftime("%Y-%m-%d"), d.strftime("%d.%m.%Y"), d.strftime("%d/%m/%Y"), d.strftime("%Y%m%d"),
             "%02d %s %d" % (d.day, MONTHS[d.month - 1][:3], d.year), "%d %s %d" % (d.day, MONTHS[d.month - 1], d.year)]
    read = {lib.dates.parse_date(f) for f in forms}
    return forms + ["yes" if read == {d} else "no"]


def chapter_27():
    return Chapter("27", "date-parsing", "Calendar: reading and writing dates", (
        "Dates arrive as text from bank files, spreadsheets and people. This chapter defines the "
        "forms that are read, and how dates are written."), [
        Section("dp_formats", "Accepted forms", (
            "A date is read in the first of these forms that fits the text:\n\n"
            "1. year-month-day with hyphens (2026-03-07);\n"
            "2. day.month.year with full stops (07.03.2026);\n"
            "3. day/month/year with slashes (07/03/2026);\n"
            "4. yearmonthday as eight digits (20260307);\n"
            "5. day, a space, the month's three-letter English abbreviation, a space and the year "
            "(07 Mar 2026);\n"
            "6. day, a space, the month's full English name, a space and the year (07 March "
            "2026).\n\n"
            "The year always has four digits. Month names are read without regard to case. A text "
            "such as 03/07/2026 is always read day first, as 3 July 2026; there is no guessing.")),
        Section("dp_zeros", "Leading zeros", (
            "In the forms with separators, a day or month of one digit is accepted without its "
            "leading zero: 2026-3-7, 7.3.2026, 7/3/2026, 7 Mar 2026 and 7 March 2026 all read as "
            "2026-03-07. The eight-digit form needs every digit.")),
        Section("dp_spaces", "Spaces", (
            "Leading and trailing spaces are ignored, and a run of spaces inside the text counts as "
            "one space.")),
        Section("dp_rejected", "Rejected text", (
            "Text that fits no form, or that fits a form but names no real date (2026-02-30, "
            "31.02.2026, month 13), is refused with an error that quotes the text.\n\n"
            "[[dp_parse]] shows texts, between backquotes, with the date read or the word "
            "rejected."),
            [Table("dp_parse", "Reading dates", ["Text", "Date"], gen=_parse_gen, row=_parse_row,
                   note="Row {n}: {0} reads as {1}.",
                   call=lambda inp: "parse_date(%r)" % inp[0],
                   imports=[("ledgerlite.calendar.dates", "parse_date")], test_class="ParseDateTest")]),
        Section("dp_writing", "Writing dates", (
            "Dates are written in ISO form in data and in the long form, day without a leading "
            "zero, full month name and year, in documents: 7 March 2026.\n\n"
            "[[dp_format]] shows dates in both forms and, for comparison, in the dotted form."),
            [Table("dp_format", "Writing dates", ["Date", "Long form", "Dotted form"], gen=_format_gen, row=_format_row,
                   note="Row {n}: {0} is written {1}.")]),
        Section("dp_every", "One date in every form", (
            "[[dp_every]] writes dates in each of the six forms of [[s:dp_formats]] and checks that "
            "every form reads back as the same date."),
            [Table("dp_every", "Dates in every accepted form", ["ISO", "Dotted", "Slashed", "Eight digits", "Abbreviated", "Full", "All read back"],
                   gen=_format_gen, row=_forms_row,
                   note="Row {n}: {0} may be written {4} or {5}.")]),
    ])


# --- invoices helpers -------------------------------------------------------------------

PERCENTS = ["5", "10", "12.5", "15", "2.5", "33", "20", "7.5", "3"]
INVOICE_JURISDICTIONS = ["DE", "FR", "AT", "CH", "GB", "SE", "IT", "NL", "ES", "BE"]


def _categories_on(jurisdiction, on):
    return sorted({r[1] for r in TAX_ROWS if r[0] == jurisdiction and r[3] <= on})


def _discount_input(rng):
    roll = rng.random()
    if roll < 0.4:
        return None
    if roll < 0.75:
        return ("percent", Decimal(rng.choice(PERCENTS)))
    return ("fixed", rng.randint(1, 20000))


def _discount_obj(lib, spec):
    if spec is None:
        return None
    if spec[0] == "percent":
        return lib.model.Discount.percent(spec[1])
    return lib.model.Discount.fixed(lib.core.Money(spec[1], "EUR"))


def _discount_text(spec):
    if spec is None:
        return "-"
    if spec[0] == "percent":
        return "%s %%" % text(spec[1])
    return "fixed %s" % major(spec[1], "EUR")


def _discount_expr(spec):
    if spec is None:
        return "None"
    if spec[0] == "percent":
        return "Discount.percent(%s)" % dq(spec[1])
    return "Discount.fixed(%s)" % ml(spec[1], "EUR")


def _quantity(rng):
    roll = rng.random()
    if roll < 0.65:
        return Decimal(rng.randint(1, 40))
    return rand_decimal(rng, 2, 0.25, 12.75)


def _line_inputs(rng, jurisdiction, on, count):
    categories = _categories_on(jurisdiction, on)
    return [(_quantity(rng), rng.randint(50, 250000), rng.choice(categories), _discount_input(rng)) for _ in range(count)]


def _lines_text(lines):
    out = []
    for quantity, price, category, discount in lines:
        item = "%s x %s %s" % (text(quantity), major(price, "EUR"), category)
        if discount is not None:
            item += " less " + _discount_text(discount)
        out.append(item)
    return joined(out)


def _make_invoice(lib, number, jurisdiction, on, lines, discount, method):
    model = lib.model
    built = [model.Line("item %d" % k, q, lib.core.Money(p, "EUR"), c, _discount_obj(lib, d)) for k, (q, p, c, d) in enumerate(lines, 1)]
    return model.Invoice(number, on, built, jurisdiction, discount=_discount_obj(lib, discount), tax_method=method)


# --- chapter 28: invoice lines ----------------------------------------------------------


def _halfway_line(rng):
    percent = Decimal(rng.choice(["10", "5", "2.5", "12.5", "50"]))
    start = rng.randint(1, 200000)
    for price in range(start, start + 5000):
        value = Decimal(price) * percent / 100
        if value % 1 == Decimal("0.5") and int(value) % 2 == 0:
            return price, percent
    raise ValueError("no halfway price")


def _line_gen(rng, i, seed):
    if i % 4 == 0:
        price, percent = _halfway_line(rng)
        return (Decimal(1), price, ("percent", percent))
    quantity = _quantity(rng)
    if rng.random() < 0.15:
        quantity = -quantity
    return (quantity, rng.randint(1, 500000), _discount_input(rng))


def _line_row(lib, inp):
    quantity, price, discount = inp
    line = lib.model.Line("item", quantity, lib.core.Money(price, "EUR"), "standard", _discount_obj(lib, discount))
    amounts = lib.totals.line_amounts(line)
    return [text(quantity), major(price, "EUR"), _discount_text(discount), major(amounts.gross, "EUR"), major(amounts.discount, "EUR"),
            major(amounts.net, "EUR")]


def _foreign_line_gen(rng, i, seed):
    currency = rng.choice(["JPY", "KWD", "BHD", "CHF", "USD", "ISK", "TND"])
    quantity = _quantity(rng)
    discount = None
    if rng.random() < 0.5:
        discount = ("percent", Decimal(rng.choice(PERCENTS)))
    elif rng.random() < 0.4:
        discount = ("fixed", rng.randint(1, 20000))
    return (currency, quantity, digits_amount(rng, 1, 7), discount)


def _foreign_line_row(lib, inp):
    currency, quantity, price, discount = inp
    d = None
    if discount and discount[0] == "percent":
        d = lib.model.Discount.percent(discount[1])
    elif discount:
        d = lib.model.Discount.fixed(lib.core.Money(discount[1], currency))
    line = lib.model.Line("item", quantity, lib.core.Money(price, currency), "standard", d)
    a = lib.totals.line_amounts(line)
    shown = "-" if discount is None else ("%s %%" % text(discount[1]) if discount[0] == "percent" else "fixed %s" % major(discount[1], currency))
    return [currency, text(quantity), major(price, currency), shown, major(a.gross, currency), major(a.discount, currency), major(a.net, currency)]


def chapter_28():
    return Chapter("28", "invoice-lines", "Invoices: lines", (
        "An invoice is a list of lines in one currency. This chapter defines a line and how its "
        "amounts are worked out."), [
        Section("il_line", "Lines", (
            "A line has a description, a quantity, a unit price, a tax category and optionally a "
            "discount. The quantity is a decimal number and may be fractional (2.5 hours) or "
            "negative (a returned item, or any line of a credit note). The unit price is a money "
            "value, and a fixed discount must be in the same currency.")),
        Section("il_gross", "The line's gross", (
            "The gross of a line is quantity x unit price, rounded half-up to the minor unit. It is "
            "the amount before the line's discount and before tax; \"gross\" here does not include "
            "tax.")),
        Section("il_discount", "The line's discount and net", (
            "The discount of a line is worked out on the line's gross as in chapter 29, and the net "
            "of the line is its gross less its discount. A line without a discount has a discount "
            "of zero.\n\n"
            "[[il_amounts]] shows lines with their gross, discount and net, in EUR."),
            [Table("il_amounts", "Line amounts", ["Quantity", "Unit price", "Discount", "Gross", "Line discount", "Net"],
                   gen=_line_gen, row=_line_row,
                   note="Row {n}: {0} at {1} less {2} is {3} gross and {5} net.",
                   call=lambda inp: "line_amounts(Line('item', %s, %s, 'standard', %s))" % (dq(inp[0]), ml(inp[1], "EUR"), _discount_expr(inp[2])),
                   imports=[("ledgerlite.invoices.totals", "line_amounts"), ("ledgerlite.invoices.model", "Line"),
                            ("ledgerlite.invoices.model", "Discount"), ("ledgerlite.money.core", "Money")],
                   test_class="LineAmountsTest")]),
        Section("il_currencies", "Other currencies", (
            "The rules are the same in every currency; the rounding is to the currency's own minor "
            "unit, so a line in JPY has no decimal places and one in KWD three. [[il_currencies]] "
            "shows lines in currencies with exponents 0, 2 and 3."),
            [Table("il_currencies", "Lines in other currencies", ["Currency", "Quantity", "Unit price", "Discount", "Gross", "Line discount", "Net"],
                   gen=_foreign_line_gen, row=_foreign_line_row,
                   note="Row {n}: {1} at {2} {0} is {4} gross and {6} net.")]),
    ])


# --- chapter 29: discounts --------------------------------------------------------------


def _discount_gen(rng, i, seed):
    if i % 4 == 0:
        price, percent = _halfway_line(rng)
        base = price if rng.random() < 0.6 else -price
        return (base, ("percent", percent))
    if i % 4 == 2:
        return (-digits_amount(rng, 2, 7), ("fixed", rng.randint(1, 50000)))
    base = digits_amount(rng, 1, 7) * rng.choice([1, 1, -1])
    return (base, _discount_input(rng) or ("percent", Decimal(rng.choice(PERCENTS))))


def _discount_row(lib, inp):
    base, discount = inp
    amount = lib.discounts.discount_amount(base, _discount_obj(lib, discount))
    return [major(base, "EUR"), _discount_text(discount), major(amount, "EUR"), major(base - amount, "EUR")]


def _spread_gen(rng, i, seed):
    nets = [rng.randint(1, 300000) * rng.choice([1, 1, 1, -1]) for _ in range(rng.randint(2, 6))]
    total = sum(abs(n) for n in nets)
    amount = rng.randint(1, max(1, total // 3)) * rng.choice([1, 1, -1])
    return (amount, nets)


def _spread_row(lib, inp):
    amount, nets = inp
    shares = lib.discounts.spread_discount(amount, nets)
    return [major(amount, "EUR"), joined(major(n, "EUR") for n in nets), joined(major(s, "EUR") for s in shares)]


def chapter_29():
    return Chapter("29", "discounts", "Invoices: discounts", (
        "Discounts reduce a line or a whole invoice, by a percentage or by a fixed amount."), [
        Section("ds_kinds", "Kinds of discount", (
            "A percent discount is a decimal number from 0 to 100. A fixed discount is a "
            "non-negative money value. A discount applies to a base: a line's gross, or for a "
            "document discount the sum of the line nets. The base may be negative, on a credit "
            "note.")),
        Section("ds_percent", "Percent discounts", (
            "A percent discount is base x percent / 100, rounded half-up to the minor unit: an "
            "exact half is rounded away from zero, so 10 percent of 0.25 is 0.03 and 10 percent of "
            "-0.25 is -0.03. The discount has the sign of the base.")),
        Section("ds_fixed", "Fixed discounts", (
            "A fixed discount is its amount, but never more than the base's absolute value: a fixed "
            "discount of 50.00 on a line of 30.00 is 30.00. The discount has the sign of the base, "
            "so on a negative base it is negative and the net (base less discount) moves toward "
            "zero, as on the invoice it reverses. A zero base has no discount.\n\n"
            "[[ds_amounts]] shows discounts on positive and negative bases, with the base less the "
            "discount."),
            [Table("ds_amounts", "Discounts", ["Base", "Discount", "Amount", "Base less discount"],
                   gen=_discount_gen, row=_discount_row,
                   note="Row {n}: {1} on {0} is {2}, leaving {3}.",
                   call=lambda inp: "discount_amount(%d, %s)" % (inp[0], _discount_expr(inp[1])),
                   imports=[("ledgerlite.invoices.discounts", "discount_amount"), ("ledgerlite.invoices.model", "Discount"),
                            ("ledgerlite.money.core", "Money")],
                   test_class="DiscountTest")],
                rule_for="D5"),
        Section("ds_spread", "Spreading a document discount", (
            "A document discount is shared over the lines in proportion to the absolute values of "
            "their nets, by the largest remainder method of [[s:al_method]], so that the shares add "
            "up to the discount exactly. Each share has the discount's sign. When the discount is "
            "zero or every net is zero, every share is zero.\n\n"
            "[[ds_spread]] shows document discounts spread over line nets."),
            [Table("ds_spread", "Spreading a document discount", ["Discount", "Line nets", "Shares"],
                   gen=_spread_gen, row=_spread_row,
                   note="Row {n}: {0} over {1} is {2}.")]),
    ])


# --- chapter 30: invoice totals ---------------------------------------------------------


def _invoice_gen(rng, i, seed):
    jurisdiction = rng.choice(INVOICE_JURISDICTIONS)
    on = rand_date(rng, date(2026, 1, 1), 365)
    if jurisdiction == "CH" and rng.random() < 0.4:
        on = rand_date(rng, date(2023, 1, 1), 365)
    lines = _line_inputs(rng, jurisdiction, on, rng.randint(1, 4))
    return (jurisdiction, on, lines, _discount_input(rng) if rng.random() < 0.5 else None, rng.choice(["line", "line", "document"]))


def _invoice_row(lib, inp):
    jurisdiction, on, lines, discount, method = inp
    t = lib.totals.invoice_totals(_make_invoice(lib, "INV", jurisdiction, on, lines, discount, method))
    return [jurisdiction, on.isoformat(), _lines_text(lines), _discount_text(discount), method, text(t.subtotal.to_decimal()),
            text(t.document_discount.to_decimal()), text(t.net.to_decimal()),
            joined("%s: %s" % (text(x.rate), major(x.tax, "EUR")) for x in t.tax_lines), text(t.gross.to_decimal())]


def chapter_30():
    return Chapter("30", "invoice-totals", "Invoices: totals", (
        "This chapter puts the line rules, the discount rules and the tax rules together into the "
        "totals of an invoice."), [
        Section("it_order", "Order of work", (
            "The totals of an invoice are worked out in this order:\n\n"
            "1. each line's gross, discount and net ([[s:il_gross]], [[s:il_discount]]);\n"
            "2. the subtotal: the sum of the line nets;\n"
            "3. the document discount on the subtotal ([[s:ds_percent]], [[s:ds_fixed]]);\n"
            "4. the document discount spread over the lines ([[s:ds_spread]]), giving each line's "
            "base for tax: its net less its share;\n"
            "5. the tax of each rate over those bases, per line or per document as the invoice "
            "states ([[s:td_group]]);\n"
            "6. the net total: the subtotal less the document discount; the tax total: the sum of "
            "the rates' taxes; the gross total: net total plus tax total.")),
        Section("it_rates", "Rates", (
            "Each line's rate is the rate in force for its category in the invoice's jurisdiction "
            "([[s:tr_in_force]]) on the invoice's tax date. The tax date is the issue date unless "
            "the invoice gives another.")),
        Section("it_examples", "Examples", (
            "[[it_totals]] shows invoices in EUR: jurisdiction, tax date, lines, document discount "
            "and method, then subtotal, document discount, net total, tax by rate and gross total."),
            [Table("it_totals", "Invoice totals",
                   ["Jurisdiction", "Tax date", "Lines", "Document discount", "Method", "Subtotal", "Discount", "Net", "Tax by rate",
                    "Gross"],
                   gen=_invoice_gen, row=_invoice_row,
                   note="Row {n}: the invoice in {0} dated {1} totals {7} net and {9} gross.")]),
    ])


# --- chapter 31: payment terms ----------------------------------------------------------


def _terms_gen(rng, i, seed):
    issue = rand_date(rng, date(2026, 1, 1), 365)
    roll = rng.random()
    if roll < 0.1:
        kind, days = "receipt", 0
    elif roll < 0.45:
        kind, days = "net", rng.choice([7, 10, 14, 30, 30, 45, 60, 90])
    else:
        kind, days = "eom", rng.choice([0, 10, 15, 15, 30, 45, 60])
    if rng.random() < 0.5:
        adjust, region = rng.choice(["following", "modified_following", "preceding"]), rng.choice(REGIONS)
    else:
        adjust, region = None, None
    return (issue, kind, days, adjust, region)


def _terms_row(lib, inp):
    issue, kind, days, adjust, region = inp
    terms = lib.terms.Terms(kind, days, adjust, region)
    due = lib.terms.due_date(issue, terms)
    return [issue.isoformat(), lib.terms.format_terms(terms), ("%s, %s" % (adjust, region)) if adjust else "-", due.isoformat(), due.strftime("%A")]


TERM_TEXTS = ["Net {d}", "NET{d}", "net {d}", "EOM+{d}", "EOM {d}", "eom{d}", "{d} days EOM", "{d} EOM", "Due on receipt",
              "COD", "immediate", "Net", "2/10 net {d}", "EOM-{d}", "Net {d}00", "{d} days", "  net   {d} "]


def _parse_terms_gen(rng, i, seed):
    return (rng.choice(TERM_TEXTS).format(d=rng.choice([0, 5, 7, 10, 14, 15, 30, 45, 60, 90])),)


def _parse_terms_row(lib, inp):
    try:
        terms = lib.terms.parse_terms(inp[0])
        return ["`%s`" % inp[0], terms.kind, str(terms.days), lib.terms.format_terms(terms)]
    except lib.terms.TermsError:
        return ["`%s`" % inp[0], "-", "-", "rejected"]


def chapter_31():
    return Chapter("31", "payment-terms", "Invoices: payment terms", (
        "Payment terms say when an invoice falls due."), [
        Section("pt_kinds", "Kinds of terms", (
            "There are three kinds of terms: due on receipt, Net N and EOM+N, where N is a number "
            "of days from 0 to 999. Terms may also carry a business-day convention and a region, "
            "which move a due date that is not a business day.")),
        Section("pt_net", "Net N and on receipt", (
            "An invoice on Net N terms falls due N days after its issue date. An invoice due on "
            "receipt falls due on its issue date.")),
        Section("pt_eom", "End of month", (
            "An invoice on EOM+N terms falls due N days after the last day of the month in which it "
            "was issued: an invoice issued on 2026-01-20 on EOM+10 terms falls due on 2026-02-10, "
            "and one issued on 2026-12-05 on EOM+15 terms on 2027-01-15. EOM+0 is the last day of "
            "the issue month.")),
        Section("pt_adjust", "Business-day adjustment", (
            "When the terms carry a convention, the due date found above is moved under that "
            "convention in the terms' region ([[s:bd_conventions]]).\n\n"
            "[[pt_due]] shows due dates under various terms."),
            [Table("pt_due", "Due dates", ["Issued", "Terms", "Adjustment", "Due", "Weekday"],
                   gen=_terms_gen, row=_terms_row,
                   note="Row {n}: issued {0} on {1} terms, due {3}.",
                   call=lambda inp: "due_date(%s, Terms(%r, %d, %r, %r))" % (dl(inp[0]), inp[1], inp[2], inp[3], inp[4]),
                   imports=[("ledgerlite.invoices.terms", "due_date"), ("ledgerlite.invoices.terms", "Terms")],
                   test_class="DueDateTest")]),
        Section("pt_text", "Terms as text", (
            "Terms are written \"Due on receipt\", \"Net 30\" or \"EOM+10\". When read, case and "
            "runs of spaces do not matter, and these forms are accepted: Net 30, NET30; EOM+10, "
            "EOM 10, EOM10, 10 days EOM, 10 EOM; Due on receipt, On receipt, Receipt, COD, "
            "Immediate. Anything else, including discounts for early payment such as 2/10 net 30, "
            "is refused.\n\n[[pt_text]] shows texts read as terms."),
            [Table("pt_text", "Reading payment terms", ["Text", "Kind", "Days", "Written"],
                   gen=_parse_terms_gen, row=_parse_terms_row,
                   note="Row {n}: {0} reads as {3}.")]),
    ])


# --- chapter 32: credit notes -----------------------------------------------------------


def _credit_gen(rng, i, seed):
    jurisdiction = rng.choice(INVOICE_JURISDICTIONS)
    on = rand_date(rng, date(2026, 1, 1), 300)
    count = rng.randint(1, 4)
    lines = _line_inputs(rng, jurisdiction, on, count)
    if i % 3 == 0:
        k = rng.randrange(count)
        q, p, c, _ = lines[k]
        lines[k] = (q, p, c, ("fixed", rng.randint(100, 5000)))
    discount = None
    if rng.random() < 0.4:
        discount = ("fixed", rng.randint(100, 9000)) if rng.random() < 0.5 else ("percent", Decimal(rng.choice(PERCENTS)))
    if rng.random() < 0.5:
        positions, quantities = None, None
    else:
        positions = sorted(rng.sample(range(count), rng.randint(1, count)))
        quantities = {}
        for position in positions:
            quantity = lines[position][0]
            if rng.random() < 0.4 and quantity > 1:
                quantities[position] = Decimal(rng.randint(1, int(quantity)))
    return (jurisdiction, on, lines, discount, positions, quantities)


def _credit_row(lib, inp):
    jurisdiction, on, lines, discount, positions, quantities = inp
    invoice = _make_invoice(lib, "INV-2026-0001", jurisdiction, on, lines, discount, "line")
    note = lib.credit.credit_note(invoice, "CN-2026-0001", on + timedelta(days=20), positions, quantities)
    t = lib.totals.invoice_totals(note)
    if positions is None:
        what = "all lines"
    else:
        what = joined(("line %d" % (p + 1)) + ((", %s units" % text(quantities[p])) if p in quantities else "") for p in positions)
    balance = lib.credit.balance_after_credits(invoice, [note])
    return [jurisdiction, _lines_text(lines), _discount_text(discount), what, text(lib.totals.invoice_totals(invoice).gross.to_decimal()),
            text(t.net.to_decimal()), text(t.tax.to_decimal()), text(t.gross.to_decimal()), text(balance.to_decimal())]


def chapter_32():
    return Chapter("32", "credit-notes", "Invoices: credit notes", (
        "A credit note reverses all or part of an invoice. It is an invoice with negative "
        "quantities that refers to the invoice it reverses."), [
        Section("cn_full", "Crediting an invoice in full", (
            "A full credit note has every line of the invoice with its quantity negated, the same "
            "unit prices, categories and line discounts, and the invoice's document discount. Its "
            "totals are therefore the invoice's totals negated, and the invoice's balance after the "
            "credit is zero.")),
        Section("cn_partial", "Crediting part of an invoice", (
            "A partial credit note has only the lines asked for, each for its full quantity or for a "
            "smaller quantity, never a larger one. A partial credit note carries no document "
            "discount. A credit note cannot itself be credited.")),
        Section("cn_discounts", "Discounts on credit notes", (
            "The discounts of a credit note's lines are worked out on their negative bases by the "
            "rules of chapter 29: a percent discount is a percentage of the negative base, and a "
            "fixed discount takes the sign of the base, so that each line's net is the negation of "
            "the credited part of the invoice line.")),
        Section("cn_tax", "Tax date", (
            "A credit note uses the tax rates of the invoice's tax date, not of its own issue date, "
            "and the invoice's tax method. The balance of an invoice after credit notes is its "
            "gross total plus the gross totals of the credit notes that refer to it.\n\n"
            "[[cn_examples]] shows invoices in EUR, per-line tax method, with a credit note against "
            "each: the lines credited, the invoice's gross, the credit note's net, tax and gross, "
            "and the invoice's balance afterwards."),
            [Table("cn_examples", "Credit notes",
                   ["Jurisdiction", "Invoice lines", "Document discount", "Credited", "Invoice gross", "Credit net", "Credit tax",
                    "Credit gross", "Balance"],
                   gen=_credit_gen, row=_credit_row,
                   note="Row {n}: crediting {3} of an invoice of {4} leaves {8}.")]),
    ])


# --- chapter 33: annuities --------------------------------------------------------------

LOAN_RATES = ["0", "1.5", "2.25", "3", "3.875", "4.5", "5", "6", "7.25", "9.99", "12", "4.1", "2.95"]


def _loan_gen(rng, i, seed):
    per_year = rng.choice([12, 12, 12, 4, 2, 1])
    periods = min(360, rng.randint(1, 30) * per_year)
    rate = Decimal(rng.choice(LOAN_RATES)) if rng.random() < 0.7 else rand_decimal(rng, 2, 0.5, 14)
    return (digits_amount(rng, 5, 9), rate, periods, per_year)


def _annuity_row(lib, inp):
    principal, rate, periods, per_year = inp
    a = lib.annuity
    rows = a.annuity_schedule(principal, rate, periods, date(2026, 1, 31), per_year)
    return [major(principal, "EUR"), text(rate), str(periods), str(per_year), major(a.annuity_payment(principal, rate, periods, per_year), "EUR"),
            major(rows[-1].payment, "EUR"), major(a.total_interest(rows), "EUR"), major(a.total_paid(rows), "EUR")]


def _loan_params(rng):
    return digits_amount(rng, 7, 8), Decimal(rng.choice(["3.5", "4.25", "5.1", "6.75"])), rand_date(rng, date(2026, 1, 1), 365)


def _annuity_static(lib, rng, seed):
    principal, rate, first = _loan_params(rng)
    rows = lib.annuity.annuity_schedule(principal, rate, 120, first, 12)
    caption = ("The loan: %s EUR at %s percent a year, 120 monthly instalments, the first due on %s, dates without the "
               "end-of-month rule or a business-day convention." % (major(principal, "EUR"), text(rate), first.isoformat()))
    cells = [[str(r.period), r.due.isoformat(), major(r.payment, "EUR"), major(r.interest, "EUR"), major(r.principal, "EUR"),
              major(r.balance, "EUR")] for r in rows]
    return cells, caption


def _periodic_gen(rng, i, seed):
    rate = Decimal(rng.choice(LOAN_RATES)) if rng.random() < 0.5 else rand_decimal(rng, 3, 0.1, 15)
    return (rate, rng.choice([1, 2, 3, 4, 6, 12]), digits_amount(rng, 4, 9))


def _periodic_row(lib, inp):
    rate, per_year, balance = inp
    r = lib.annuity.periodic_rate(rate, per_year)
    return [text(rate), str(per_year), text(q10(r)), major(balance, "EUR"), major(lib.annuity.interest_for(balance, r), "EUR")]


def chapter_33():
    return Chapter("33", "annuities", "Schedules: annuities", (
        "An annuity loan is repaid in equal instalments, each covering the interest of the period "
        "and part of the principal."), [
        Section("an_rate", "The periodic rate", (
            "The periodic rate is the annual rate in percent divided by 100 and by the number of "
            "payments a year: 6 percent a year paid monthly is 0.005 a month. Payments a year must "
            "divide 12: 1, 2, 3, 4, 6 or 12.\n\n"
            "[[an_rates]] shows periodic rates, to ten places, and one period's interest on a "
            "balance, rounded half-up to the minor unit."),
            [Table("an_rates", "Periodic rates and one period's interest", ["Annual rate %", "Per year", "Periodic rate", "Balance", "Interest"],
                   gen=_periodic_gen, row=_periodic_row,
                   note="Row {n}: at {0} percent paid {1} times a year, {3} earns {4} in one period.")]),
        Section("an_payment", "The instalment", (
            "The instalment for a principal P repaid over n periods at a periodic rate r is\n\n"
            "    P x r / (1 - (1 + r) ^ -n)\n\n"
            "rounded half-up to the minor unit. At a rate of zero it is P / n, rounded half-up. "
            "There must be at least one period.\n\n"
            "[[an_payment]] shows instalments for loans in EUR, with the last instalment and the "
            "totals of the schedule ([[s:an_schedule]])."),
            [Table("an_payment", "Annuity instalments",
                   ["Principal", "Rate %", "Periods", "Per year", "Instalment", "Last instalment", "Total interest", "Total paid"],
                   gen=_loan_gen, row=_annuity_row,
                   note="Row {n}: {0} at {1} percent over {2} periods is {4} an instalment.",
                   call=lambda inp: "annuity_payment(%d, %s, %d, %d)" % (inp[0], dq(inp[1]), inp[2], inp[3]),
                   imports=[("ledgerlite.schedules.annuity", "annuity_payment")], test_class="AnnuityTest")]),
        Section("an_schedule", "The schedule", (
            "Each period's interest is the balance before the payment times the periodic rate, "
            "rounded half-up to the minor unit. The principal repaid is the instalment less the "
            "interest, and the balance falls by that much. The last instalment repays whatever "
            "balance remains plus its interest, so it can differ from the others by a few minor "
            "units, and the balance after it is exactly zero.\n\n"
            "[[an_example]] is the complete schedule of one loan."),
            [Table("an_example", "An annuity schedule", ["Period", "Due", "Payment", "Interest", "Principal", "Balance"],
                   static=_annuity_static)]),
    ])


# --- chapter 34: straight-line loans ----------------------------------------------------


def _straight_row(lib, inp):
    principal, rate, periods, per_year = inp
    rows = lib.straight.straight_line_schedule(principal, rate, periods, date(2026, 1, 31), per_year)
    first, last = lib.straight.first_and_last_payment(rows)
    return [major(principal, "EUR"), text(rate), str(periods), str(per_year), major(rows[0].principal, "EUR"), major(first, "EUR"),
            major(last, "EUR"), major(lib.annuity.total_interest(rows), "EUR")]


def _straight_static(lib, rng, seed):
    principal, rate, first = _loan_params(rng)
    rows = lib.straight.straight_line_schedule(principal, rate, 60, first, 12)
    caption = ("The loan: %s EUR at %s percent a year, 60 monthly payments, the first due on %s." %
               (major(principal, "EUR"), text(rate), first.isoformat()))
    cells = [[str(r.period), r.due.isoformat(), major(r.payment, "EUR"), major(r.interest, "EUR"), major(r.principal, "EUR"),
              major(r.balance, "EUR")] for r in rows]
    return cells, caption


def _parts_gen(rng, i, seed):
    return (digits_amount(rng, 3, 9), rng.choice([2, 3, 4, 6, 7, 9, 11, 12, 24, 36, 48, 60, 84, 120, 360, rng.randint(2, 400)]))


def _parts_row(lib, inp):
    principal, periods = inp
    parts = lib.straight.principal_parts(principal, periods)
    larger = sum(1 for p in parts if p != parts[-1])
    return [major(principal, "EUR"), str(periods), major(parts[0], "EUR"), major(parts[-1], "EUR"), str(larger)]


def chapter_34():
    return Chapter("34", "straight-line", "Schedules: straight-line loans", (
        "A straight-line loan repays the same part of the principal every period, with interest on "
        "the balance on top, so the payments fall over time."), [
        Section("sl_parts", "Equal parts of principal", (
            "The principal is split into n parts of P div n minor units each, and the first P mod n "
            "parts carry one minor unit more, so that the parts add up to P exactly.")),
        Section("sl_table", "Parts of principal", (
            "[[sl_parts]] shows principals split into equal parts, with the first and last part and "
            "how many parts carry the extra minor unit."),
            [Table("sl_parts", "Parts of principal", ["Principal", "Periods", "First part", "Last part", "Parts one unit larger"],
                   gen=_parts_gen, row=_parts_row,
                   note="Row {n}: {0} in {1} parts is {2} first and {3} last.")]),
        Section("sl_interest", "Interest", (
            "Each period's interest is the balance before the payment times the periodic rate "
            "([[s:an_rate]]), rounded half-up to the minor unit, and the payment is the part of "
            "principal plus the interest.\n\n"
            "[[sl_summary]] shows straight-line loans with the first part of principal, the first "
            "and last payments and the total interest."),
            [Table("sl_summary", "Straight-line loans",
                   ["Principal", "Rate %", "Periods", "Per year", "First part", "First payment", "Last payment", "Total interest"],
                   gen=_loan_gen, row=_straight_row,
                   note="Row {n}: {0} at {1} percent over {2} periods starts at {5} and ends at {6}.")]),
        Section("sl_example", "An example", (
            "[[sl_example]] is the complete schedule of one straight-line loan."),
            [Table("sl_example", "A straight-line schedule", ["Period", "Due", "Payment", "Interest", "Principal", "Balance"],
                   static=_straight_static)]),
    ])


# --- chapter 35: accrued interest -------------------------------------------------------

ACCRUAL_CONVENTIONS = ["ACT/360", "ACT/365F", "ACT/ACT ISDA", "30/360 US", "30E/360", "30E/360 ISDA"]


def _accrual_gen(rng, i, seed):
    principal = digits_amount(rng, 5, 10)
    rate = Decimal(rng.choice(LOAN_RATES[1:]))
    if i % 3 == 0:
        convention = "30/360 US"
        start = rng.choice(FEB_ENDS)
    else:
        convention = rng.choice(ACCRUAL_CONVENTIONS)
        start = rand_date(rng, date(2025, 1, 1), 4 * 365)
    end = start + timedelta(days=rng.randint(1, 800))
    if rng.random() < 0.4:
        end = _month_end(end.year, end.month)
    return (principal, rate, convention, start, end)


def _accrual_row(lib, inp):
    principal, rate, convention, start, end = inp
    return [major(principal, "EUR"), text(rate), convention, start.isoformat(), end.isoformat(),
            str(lib.daycount.day_count(start, end, convention)), major(lib.accrual.accrued_interest(principal, rate, start, end, convention), "EUR")]


def _month_end_gen(rng, i, seed):
    start = rand_date(rng, date(2026, 1, 1), 180)
    ends = [_month_end(start.year + (start.month - 1 + k) // 12, (start.month - 1 + k) % 12 + 1) for k in range(4)]
    return (digits_amount(rng, 6, 10), Decimal(rng.choice(LOAN_RATES[1:])), rng.choice(["ACT/365F", "ACT/360", "30E/360", "ACT/ACT ISDA"]), start, ends)


def _month_end_row(lib, inp):
    principal, rate, convention, start, ends = inp
    figures = lib.accrual.month_end_accruals(principal, rate, start, ends, convention)
    return [major(principal, "EUR"), text(rate), convention, start.isoformat(), joined(major(f, "EUR") for f in figures)]


def chapter_35():
    return Chapter("35", "accrued-interest", "Schedules: accrued interest", (
        "Interest accrues day by day between payments. At a reporting date the interest earned "
        "but not yet paid must be booked."), [
        Section("ai_simple", "Simple interest", (
            "The interest accrued on a principal from a start date to an end date is principal x "
            "rate / 100 x the year fraction from start to end under a day-count convention "
            "(chapters 24 and 25), rounded half-up to the minor unit. The convention is ACT/365F "
            "unless another is named.\n\n"
            "[[ai_examples]] shows accrued interest under each convention, with the convention's "
            "day count."),
            [Table("ai_examples", "Accrued interest", ["Principal", "Rate %", "Convention", "Start", "End", "Days", "Interest"],
                   gen=_accrual_gen, row=_accrual_row,
                   note="Row {n}: {0} at {1} percent from {3} to {4} under {2} accrues {6}.")]),
        Section("ai_months", "Month-end accruals", (
            "Interest accrued in each month to a list of month ends is the accrual from the start "
            "to that month end less the accrual from the start to the previous month end, the "
            "first from the start itself. Rounding each figure separately would let the months "
            "drift from the whole; this way they add up to the accrual over the whole span.\n\n"
            "[[ai_months]] shows the first four month-end figures for loans starting during the "
            "first half of 2026."),
            [Table("ai_months", "Month-end accruals", ["Principal", "Rate %", "Convention", "Start", "First four months"],
                   gen=_month_end_gen, row=_month_end_row,
                   note="Row {n}: {0} at {1} percent from {3} accrues {4}.")]),
    ])


# --- chapter 36: payment dates ----------------------------------------------------------


def _dates_gen(rng, i, seed):
    if i % 2 == 0:
        year, month = rng.randint(2025, 2028), rng.choice([1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
        day = rng.randint(29, _days_in_month(year, month))
        first = date(year, month, day)
        months = rng.choice([1, 1, 3])
    else:
        first = rand_date(rng, date(2025, 1, 1), 4 * 365)
        months = rng.choice([1, 1, 3, 6, 12])
    return (first, rng.randint(3, 9), months, rng.random() < 0.3)


def _dates_row(lib, inp):
    first, count, months, eom = inp
    dates = lib.sdates.payment_dates(first, count, months, eom)
    return [first.isoformat(), str(count), str(months), "yes" if eom else "no", joined(d.isoformat() for d in dates)]


def _dates_adjusted_gen(rng, i, seed):
    first = rand_date(rng, date(2025, 1, 1), 4 * 365)
    return (first, rng.randint(3, 8), rng.choice([1, 3, 6]), rng.choice(["following", "modified_following", "preceding"]), rng.choice(REGIONS))


def _dates_adjusted_row(lib, inp):
    first, count, months, convention, region = inp
    dates = lib.sdates.payment_dates(first, count, months, False, convention, region)
    return [first.isoformat(), str(count), str(months), convention, region, joined(d.isoformat() for d in dates)]


def chapter_36():
    return Chapter("36", "payment-dates", "Schedules: payment dates", (
        "The payment dates of a schedule follow from the first date, the number of payments and "
        "the months between them."), [
        Section("pd_rule", "Dates from the first", (
            "The k-th payment date, counting the first as k = 0, is the first date plus k times "
            "the months between payments, by the rule of [[s:mo_rule]]. Every date is worked out "
            "from the first date, not from the date before it, so a day cut short in a short month "
            "comes back in the next long one: monthly from 2026-01-31 gives 2026-02-28 and then "
            "2026-03-31.")),
        Section("pd_eom", "The end-of-month rule", (
            "When the schedule asks for the end-of-month rule, each date is worked out under "
            "[[s:mo_eom]]: a schedule whose first date is the last day of its month pays on the "
            "last day of every month.\n\n"
            "[[pd_dates]] shows payment dates without a business-day convention."),
            [Table("pd_dates", "Payment dates", ["First", "Payments", "Months apart", "End of month", "Dates"],
                   gen=_dates_gen, row=_dates_row,
                   note="Row {n}: {1} payments {2} months apart from {0} fall on {4}.",
                   call=lambda inp: "payment_dates(%s, %d, %d, %r)" % (dl(inp[0]), inp[1], inp[2], inp[3]),
                   imports=[("ledgerlite.schedules.dates", "payment_dates")], test_class="PaymentDatesTest")]),
        Section("pd_adjust", "Business days", (
            "With a business-day convention, each date is worked out as above and then moved under "
            "the convention in the region ([[s:bd_conventions]]). The move does not carry over to "
            "the following dates.\n\n[[pd_adjusted]] shows adjusted payment dates."),
            [Table("pd_adjusted", "Payment dates moved to business days", ["First", "Payments", "Months apart", "Convention", "Region", "Dates"],
                   gen=_dates_adjusted_gen, row=_dates_adjusted_row,
                   note="Row {n}: from {0}, {3} in {4}, the dates are {5}.")]),
    ])


# --- chapter 37: chart of accounts and periods ------------------------------------------


def _chart_static(lib, rng, seed):
    a = lib.accounts
    return [[x.code, x.name, x.type, x.section, a.normal_side(x.type)] for x in a.default_chart()]


def _period_gen(rng, i, seed):
    return (rand_date(rng, date(2024, 1, 1), 5 * 365), rng.choice([1, 1, 4, 7, 10, rng.randint(1, 12)]))


def _period_row(lib, inp):
    day, start_month = inp
    p = lib.periods
    year, period = p.period_of(day, start_month)
    first, last = p.period_bounds(year, period, start_month)
    return [day.isoformat(), str(start_month), str(year), str(period), "Q%d" % p.quarter_of(day, start_month)[1], p.period_label(year, period),
            first.isoformat(), last.isoformat()]


def _bounds_gen(rng, i, seed):
    return (rng.randint(2020, 2032), rng.randint(1, 12))


def _bounds_row(lib, inp):
    year, start_month = inp
    first, last = lib.periods.fiscal_year_bounds(year, start_month)
    return [str(year), str(start_month), first.isoformat(), last.isoformat(), str((last - first).days + 1)]


def chapter_37():
    return Chapter("37", "chart-and-periods", "Reports: chart of accounts and periods", (
        "Reports are built from a journal of postings to the accounts of a chart, over periods of "
        "a fiscal year."), [
        Section("ch_accounts", "Accounts", (
            "An account has a code, a name, a type and a section. The five types are asset, "
            "liability, equity, income and expense. Sections group accounts within a type for the "
            "reports: fixed_assets, revenue, cost_of_sales and so on. Accounts are listed in code "
            "order.")),
        Section("ch_sides", "Normal sides", (
            "Asset and expense accounts normally carry a debit balance; liability, equity and "
            "income accounts a credit balance. [[ch_chart]] is the chart shipped with the library, "
            "with each account's normal side."),
            [Table("ch_chart", "The chart of accounts", ["Code", "Name", "Type", "Section", "Normal side"], static=_chart_static)]),
        Section("ch_years", "Fiscal years", (
            "A fiscal year starts on the first day of a start month, 1 to 12, and lasts twelve "
            "months. It is named by the calendar year in which it ends: with a start month of 7, "
            "the year from 2025-07-01 to 2026-06-30 is fiscal year 2026.\n\n"
            "[[ch_years]] shows the first and last day of fiscal years under each start month."),
            [Table("ch_years", "Fiscal years", ["Fiscal year", "Start month", "First day", "Last day", "Days"],
                   gen=_bounds_gen, row=_bounds_row,
                   note="Row {n}: fiscal year {0} with a start month of {1} runs from {2} to {3}.")]),
        Section("ch_periods", "Periods and quarters", (
            "Periods are the twelve months of the fiscal year, numbered 1 to 12 from the start "
            "month, and quarters are three periods each. A period is labelled FY2026 P03. Its "
            "bounds are the first and last day of its month.\n\n"
            "[[ch_periods]] shows dates with their fiscal year, period, quarter, label and period "
            "bounds under several start months."),
            [Table("ch_periods", "Fiscal periods", ["Date", "Start month", "Fiscal year", "Period", "Quarter", "Label", "Period start", "Period end"],
                   gen=_period_gen, row=_period_row,
                   note="Row {n}: {0} with a start month of {1} is in {5}.",
                   call=lambda inp: "(period_of(%s, %d), quarter_of(%s, %d))" % (dl(inp[0]), inp[1], dl(inp[0]), inp[1]),
                   imports=[("ledgerlite.reports.periods", "period_of"), ("ledgerlite.reports.periods", "quarter_of")],
                   test_class="PeriodTest")]),
    ])


# --- chapter 38: journal and trial balance ----------------------------------------------

AS_OF = [date(2026, 1, 9), date(2026, 1, 16), date(2026, 1, 23), date(2026, 1, 31)]


def _journal_static(lib, rng, seed):
    rows = []
    for day, ref, account, amount, tax_code, partner in company_rows(seed, 0):
        if day.month != 1:
            continue
        rows.append([day.isoformat(), ref, account, major(amount, "EUR") if amount > 0 else "", major(-amount, "EUR") if amount < 0 else "",
                     tax_code or "-", partner or "-"])
    return rows, "The example company C00, January 2026. Amounts are in EUR."


def _tb_static(lib, rng, seed):
    journal = journal_for(lib, seed, 0)
    chart = lib.accounts.default_chart()
    rows = []
    for as_of in AS_OF:
        tb = lib.trial.trial_balance(journal, chart, as_of)
        for r in tb.rows:
            rows.append([as_of.isoformat(), r.code, r.name, text(r.debit.to_decimal()), text(r.credit.to_decimal())])
        rows.append([as_of.isoformat(), "", "Total", text(tb.total_debit.to_decimal()), text(tb.total_credit.to_decimal())])
    return rows, "Trial balances of the example company C00 during January 2026."


def _company_gen(rng, i, seed):
    return (seed, 1 + i // 4, [date(2026, 1, 31), date(2026, 2, 28), date(2026, 3, 15), date(2026, 3, 31)][i % 4])


def _company_row(lib, inp):
    seed, k, as_of = inp
    journal = journal_for(lib, seed, k)
    tb = lib.trial.trial_balance(journal, lib.accounts.default_chart(), as_of)

    def side(code):
        row = tb.row(code)
        return text((row.debit - row.credit).to_decimal()) if row else "0.00"

    return ["C%02d" % k, as_of.isoformat(), text(tb.total_debit.to_decimal()), side("1300"), side("1200"), side("2000"), side("2200")]


def chapter_38():
    return Chapter("38", "journal-and-trial-balance", "Reports: journal and trial balance", (
        "The journal records every transaction as a balanced entry. The trial balance lists every "
        "account's balance on a date."), [
        Section("tb_entries", "Entries and postings", (
            "An entry has a date, a reference and two or more postings. A posting has an account, "
            "a money amount, and optionally a tax code and a partner. A positive amount is a debit "
            "and a negative amount a credit. In every currency, the amounts of an entry's postings "
            "add up to zero; an entry that does not balance is refused.")),
        Section("tb_csv", "Journals as text", (
            "A journal can be read from CSV with the columns date, reference, account, debit, "
            "credit, currency, tax_code and partner. Debit and credit are amounts in major units, "
            "one of them empty. Consecutive rows with the same date and reference form one entry.\n\n"
            "The worked examples of chapters 38 to 41 use example companies, C00, C01, C02 and so on, each with "
            "a journal for the first quarter of 2026 of the same shape: opening balances on 1 "
            "January, sales, purchases, receipts, rent, salaries and bank charges through the "
            "quarter, and depreciation and interest on 31 March. [[tb_journal]] is the January part "
            "of C00's journal."),
            [Table("tb_journal", "The journal of C00, January 2026", ["Date", "Reference", "Account", "Debit", "Credit", "Tax code", "Partner"],
                   static=_journal_static)]),
        Section("tb_rule", "The trial balance", (
            "The trial balance on a date lists every account with postings dated on or before that "
            "date, in code order. An account whose balance is positive shows it in the debit "
            "column and one whose balance is negative shows its absolute value in the credit "
            "column; the other column is zero. Accounts with a zero balance are left out unless "
            "asked for. A posting to an account that is not in the chart makes the trial balance "
            "fail. The debit and credit totals of a trial balance built from balanced entries are "
            "equal.\n\n"
            "[[tb_c00]] shows C00's trial balance on four dates in January."),
            [Table("tb_c00", "Trial balances of C00", ["As of", "Account", "Name", "Debit", "Credit"], static=_tb_static)]),
        Section("tb_companies", "Balances of the example companies", (
            "[[tb_companies]] shows, for the example companies from C01 on, the total of each trial "
            "balance and the balances (debit positive) of the bank account 1300, receivables 1200, "
            "payables 2000 and output VAT 2200 on four dates."),
            [Table("tb_companies", "Trial balances of the example companies",
                   ["Company", "As of", "Total debit", "Bank 1300", "Receivables 1200", "Payables 2000", "VAT 2200"],
                   gen=_company_gen, row=_company_row, max_rows=300,
                   note="Row {n}: {0} on {1} has a trial balance total of {2}.")]),
    ])


# --- chapter 39: aged receivables -------------------------------------------------------


def _item_gen(rng, i, seed):
    partner = rng.choice(CUSTOMERS)
    reference = "INV-%04d" % rng.randint(1, 9999)
    issue = rand_date(rng, date(2025, 9, 1), 210)
    due = issue + timedelta(days=rng.choice([14, 30, 30, 45, 60]))
    amount = digits_amount(rng, 3, 7)
    if i % 4 == 0:
        amount, delta = -amount, rng.randint(1, 150)
    elif i % 4 == 2:
        delta = rng.choice([30, 60, 90, 30, 60, 90, 31, 61, 91])
    else:
        delta = rng.randint(-30, 150)
        if rng.random() < 0.15:
            amount = -amount
    return (partner, reference, issue, due, amount, max(issue, due + timedelta(days=delta)))


def _item_row(lib, inp):
    partner, reference, issue, due, amount, as_of = inp
    item = lib.aging.OpenItem(partner, reference, issue, due, lib.core.Money(amount, "EUR"))
    return [partner, reference, issue.isoformat(), due.isoformat(), major(amount, "EUR"), as_of.isoformat(),
            str(lib.aging.days_past_due(item, as_of)), lib.aging.bucket_of(item, as_of)]


def _aged_static(lib, rng, seed):
    items = []
    for k in range(160):
        partner = rng.choice(CUSTOMERS)
        issue = rand_date(rng, date(2025, 10, 1), 170)
        due = issue + timedelta(days=rng.choice([14, 30, 45]))
        amount = digits_amount(rng, 4, 7) * (-1 if rng.random() < 0.15 else 1)
        items.append(lib.aging.OpenItem(partner, "DOC-%04d" % k, issue, due, lib.core.Money(amount, "EUR")))
    rows = []
    for as_of in [date(2026, 1, 31), date(2026, 2, 28), date(2026, 3, 31)]:
        report = lib.aging.aged_receivables(items, as_of)
        for partner in report.partners():
            cells = [text(report.rows[partner][label].to_decimal()) for label in report.labels]
            rows.append([as_of.isoformat(), partner] + cells + [text(report.partner_total(partner).to_decimal())])
        rows.append([as_of.isoformat(), "Total"] + [text(report.totals[label].to_decimal()) for label in report.labels] + [text(report.total.to_decimal())])
    return rows, "160 open items of six customers, of which some are unapplied credit notes, aged on three dates."


def chapter_39():
    return Chapter("39", "aged-receivables", "Reports: aged receivables", (
        "The aged receivables report groups what customers owe by how long it has been due."), [
        Section("ag_items", "Open items", (
            "An open item is an amount a partner owes, or is owed, under one document: a partner, "
            "a reference, an issue date, a due date and an amount. Its days past due on a report "
            "date are the report date less the due date; zero or fewer days means it is not yet "
            "overdue. Items issued after the report date are left out of the report.")),
        Section("ag_buckets", "Buckets", (
            "An item that is not overdue goes in the bucket current. An overdue item goes in the "
            "first bucket whose range contains its days past due. The standard buckets are 1-30, "
            "31-60, 61-90 and 91+; both ends of a range are included, so an item exactly 30 days "
            "past due is in 1-30 and one exactly 31 days past due in 31-60.\n\n"
            "Custom buckets must start at day 1, follow on from each other without gaps, and end "
            "with an open bucket.")),
        Section("ag_credits", "Credit notes and overpayments", (
            "Every item is placed by its days past due, whatever its sign. An unapplied credit note "
            "or an overpayment is an open item with a negative amount, and it reduces the total of "
            "the bucket it falls in.\n\n"
            "[[ag_items]] shows open items in EUR with their days past due and bucket on a report "
            "date."),
            [Table("ag_items", "Buckets of open items", ["Partner", "Reference", "Issued", "Due", "Amount", "As of", "Days past due", "Bucket"],
                   gen=_item_gen, row=_item_row,
                   note="Row {n}: {1} of {0}, due {3}, is {6} days past due on {5} and goes in {7}.",
                   call=lambda inp: "bucket_of(OpenItem(%r, %r, %s, %s, %s), %s)" % (inp[0], inp[1], dl(inp[2]), dl(inp[3]), ml(inp[4], "EUR"), dl(inp[5])),
                   imports=[("ledgerlite.reports.aging", "bucket_of"), ("ledgerlite.reports.aging", "OpenItem"), ("ledgerlite.money.core", "Money")],
                   test_class="AgingTest")],
                rule_for="D6"),
        Section("ag_report", "The report", (
            "The report has a row per partner, in name order, with the sum of the partner's items "
            "in each bucket and in total, and a total row. Overdue is everything outside current.\n\n"
            "[[ag_report]] shows a report on three dates."),
            [Table("ag_report", "Aged receivables", ["As of", "Partner", "current", "1-30", "31-60", "61-90", "91+", "Total"],
                   static=_aged_static)]),
    ])


# --- chapter 40: profit and loss --------------------------------------------------------

PERIODS = [("January", date(2026, 1, 1), date(2026, 1, 31)), ("February", date(2026, 2, 1), date(2026, 2, 28)),
           ("March", date(2026, 3, 1), date(2026, 3, 31)), ("Q1", date(2026, 1, 1), date(2026, 3, 31))]


def _period_company_gen(rng, i, seed):
    return (seed, 1 + i // 4, i % 4)


def _pnl_row(lib, inp):
    seed, k, p = inp
    name, start, end = PERIODS[p]
    pl = lib.pnl.profit_and_loss(journal_for(lib, seed, k), lib.accounts.default_chart(), start, end)

    def m(value):
        return major(value, "EUR")

    def pct(value):
        return text(value) if value is not None else "-"

    return ["C%02d" % k, name, m(pl.revenue), m(pl.cost_of_sales), m(pl.gross_profit), m(pl.operating_expenses), m(pl.operating_result),
            m(pl.finance_costs), m(pl.net_result), pct(pl.gross_margin), pct(pl.operating_margin), pct(pl.net_margin)]


def _compare_gen(rng, i, seed):
    return (seed, 1 + i // 5, i % 5)


COMPARE_LINES = ["Revenue", "Gross profit", "Operating expenses", "Operating result", "Net result"]


def _compare_row(lib, inp):
    seed, k, line = inp
    journal = journal_for(lib, seed, k)
    chart = lib.accounts.default_chart()
    feb = lib.pnl.profit_and_loss(journal, chart, date(2026, 2, 1), date(2026, 2, 28))
    jan = lib.pnl.profit_and_loss(journal, chart, date(2026, 1, 1), date(2026, 1, 31))
    title, now, before, change, percent = lib.pnl.compare(feb, jan)[line]
    return ["C%02d" % k, title, major(now, "EUR"), major(before, "EUR"), major(change, "EUR"), text(percent) if percent is not None else "-"]


def chapter_40():
    return Chapter("40", "profit-and-loss", "Reports: profit and loss", (
        "The profit and loss statement sums income and expense postings of a period into "
        "sections and results."), [
        Section("pl_sections", "Sections", (
            "Income and expense accounts belong to one of six sections: revenue, cost of sales, "
            "operating expenses, other income, finance costs and income tax. A section's amount is "
            "the sum of its accounts' balances over the period, from its start to its end, both "
            "included, shown positive when it adds to the result for income sections and when it "
            "reduces the result for expense sections.")),
        Section("pl_results", "Results", (
            "Gross profit is revenue less cost of sales. The operating result is gross profit less "
            "operating expenses plus other income. The result before tax is the operating result "
            "less finance costs, and the net result is the result before tax less income tax.")),
        Section("pl_margins", "Margins", (
            "A margin is a result as a percentage of revenue, rounded half-up to one decimal place. "
            "With no revenue there is no margin.\n\n"
            "[[pl_companies]] shows the profit and loss of the example companies for each month of "
            "the first quarter and for the quarter."),
            [Table("pl_companies", "Profit and loss of the example companies",
                   ["Company", "Period", "Revenue", "Cost of sales", "Gross profit", "Operating expenses", "Operating result", "Finance costs",
                    "Net result", "Gross margin %", "Operating margin %", "Net margin %"],
                   gen=_period_company_gen, row=_pnl_row, max_rows=300,
                   note="Row {n}: {0} in {1} had revenue of {2} and a net result of {8}.")]),
        Section("pl_compare", "Comparing periods", (
            "Two periods are compared line by line: the current amount, the previous amount, the "
            "change, and the change as a percentage of the absolute previous amount, rounded like a "
            "margin.\n\n[[pl_compare]] compares February with January for the example companies."),
            [Table("pl_compare", "February against January", ["Company", "Line", "February", "January", "Change", "Change %"],
                   gen=_compare_gen, row=_compare_row, max_rows=300,
                   note="Row {n}: {0}'s {1} moved from {3} to {2}.")]),
    ])


# --- chapter 41: VAT return -------------------------------------------------------------


def _codes_static(lib, rng, seed):
    v = lib.vat
    return [[code, ", ".join(str(b) for b in v.BOXES_FOR_CODE[code]), "credit, counted positive" if code in v._CREDIT_CODES else "debit"]
            for code in sorted(v.BOXES_FOR_CODE)]


def _boxes_static(lib, rng, seed):
    return [[str(n), lib.vat.BOX_TITLES[n], "whole units" if n in lib.vat.WHOLE_UNIT_BOXES else "exact"] for n in sorted(lib.vat.BOX_TITLES)]


def _vat_row(lib, inp):
    seed, k, p = inp
    name, start, end = PERIODS[p]
    ret = lib.vat.vat_return(journal_for(lib, seed, k), start, end)
    return ["C%02d" % k, name] + [text(ret.box(n).to_decimal()) for n in range(1, 10)]


def chapter_41():
    return Chapter("41", "vat-return", "Reports: the VAT return", (
        "The VAT return reports, for a period, the tax due and reclaimable and the values of "
        "sales and purchases, in nine boxes."), [
        Section("vr_codes", "Tax codes", (
            "Postings that matter for the return carry a tax code. Each code adds the posting's "
            "amount to one or two boxes, listed in [[vr_codes]]. Sales-side codes are on credit "
            "postings and count with their sign reversed, so that sales are positive; purchase-side "
            "codes count as posted. A posting without a tax code is ignored, and an unknown code "
            "makes the return fail."),
            [Table("vr_codes", "Tax codes", ["Code", "Boxes", "Side"], static=_codes_static)]),
        Section("vr_boxes", "The boxes", (
            "[[vr_boxes]] names the nine boxes. Box 3 is box 1 plus box 2, and box 5 is box 3 less "
            "box 4; a negative box 5 is a refund."),
            [Table("vr_boxes", "The boxes of the return", ["Box", "Title", "Precision"], static=_boxes_static)]),
        Section("vr_rounding", "Whole units", (
            "Boxes 1 to 5 are exact. Boxes 6 to 9 are in whole units of the currency, with the "
            "fraction dropped toward zero: 1,234.99 is reported as 1,234.00. The return covers "
            "postings dated from the period's start to its end, both included. Each return is "
            "worked out on its own: working out one return never changes another.\n\n"
            "[[vr_companies]] shows the returns of the example companies for each month of the "
            "first quarter and for the quarter."),
            [Table("vr_companies", "VAT returns of the example companies",
                   ["Company", "Period", "Box 1", "Box 2", "Box 3", "Box 4", "Box 5", "Box 6", "Box 7", "Box 8", "Box 9"],
                   gen=_period_company_gen, row=_vat_row, max_rows=300,
                   note="Row {n}: {0} for {1} owes {6} net (box 5).")]),
    ])


# --- chapter 42: revaluation ------------------------------------------------------------

FOREIGN = ["USD", "GBP", "CHF", "JPY", "SEK", "NOK", "PLN", "DKK", "KWD", "CAD"]


def _reval_gen(rng, i, seed):
    currency = rng.choice(FOREIGN)
    start = Decimal(dict(corpus_data.RATE_STARTS)[currency])
    booked = (start * Decimal(rng.randint(920, 1080)) / 1000).quantize(Decimal("1e-5"))
    closing = (start * Decimal(rng.randint(920, 1080)) / 1000).quantize(Decimal("1e-5"))
    foreign = digits_amount(rng, 4, 9) * rng.choice([1, 1, -1])
    book = int((Decimal(foreign).scaleb(-EXPONENT[currency]) / booked * 100).to_integral_value())
    return (rng.choice(["1210", "1310", "2010"]), currency, foreign, book, closing)


def _reval_row(lib, inp):
    account, currency, foreign, book, closing = inp
    Money = lib.core.Money
    rows = lib.reval.revalue([(account, Money(foreign, currency), Money(book, "EUR"))], {currency: closing})
    r = rows[0]
    if r.difference.amount > 0:
        posted = "%s gain" % lib.reval.GAIN_ACCOUNT
    elif r.difference.amount < 0:
        posted = "%s loss" % lib.reval.LOSS_ACCOUNT
    else:
        posted = "-"
    return [account, currency, major(foreign, currency), major(book, "EUR"), text(closing), text(r.revalued.to_decimal()), text(r.difference.to_decimal()), posted]


def _amount_text_gen(rng, i, seed):
    return (digits_amount(rng, 1, 10) * rng.choice([1, -1]), rng.choice(["EUR", "USD", "JPY", "KWD", "CHF"]), rng.choice(["en", "de", "fr", "ch"]))


def _amount_text_row(lib, inp):
    amount, currency, style = inp
    r = lib.render
    return [str(amount), currency, style, "`%s`" % r.amount_text(amount, currency, style), "`%s`" % r.amount_text(amount, currency, style, accounting=False),
            r.plain_amount(lib.core.Money(amount, currency))]


def chapter_42():
    return Chapter("42", "revaluation", "Reports: revaluation and presentation", (
        "Balances in foreign currencies are revalued at closing rates at the end of a period, and "
        "reports present amounts in a fixed way."), [
        Section("rv_rates", "Closing rates", (
            "A closing rate is quoted like a published rate: units of the foreign currency per unit "
            "of the functional currency, EUR. It must be positive.")),
        Section("rv_amount", "The revalued amount", (
            "A foreign balance is revalued by dividing it, in major units, by the closing rate and "
            "rounding half-even to the functional currency's minor unit. The difference is the "
            "revalued amount less the book value, the functional amount at which the balance is "
            "carried. Balances already in the functional currency are not revalued.")),
        Section("rv_entries", "Entries", (
            "A positive difference is a gain and is posted against account 4910; a negative "
            "difference is a loss and is posted against account 7010. Each entry debits the "
            "revalued account with the difference and credits the gain or loss account with its "
            "negation. A zero difference posts nothing.\n\n"
            "[[rv_examples]] shows balances revalued at closing rates."),
            [Table("rv_examples", "Revaluation", ["Account", "Currency", "Foreign", "Book (EUR)", "Closing rate", "Revalued (EUR)", "Difference", "Posted to"],
                   gen=_reval_gen, row=_reval_row,
                   note="Row {n}: {2} {1} at {4} is {5} EUR against a book value of {3}.")]),
        Section("rv_text", "Amounts in reports", (
            "Reports write amounts in a style of chapter 5 without the currency code, negative "
            "amounts in accounting form unless plain text is asked for. Amounts exported to CSV are "
            "plain decimal numbers with a minus sign and no grouping.\n\n"
            "[[rv_text]] shows amounts as reports write them."),
            [Table("rv_text", "Amounts in reports", ["Minor units", "Currency", "Style", "Report", "Plain text", "CSV"],
                   gen=_amount_text_gen, row=_amount_text_row,
                   note="Row {n}: {0} minor units of {1} are written {3} in a {2}-style report.")]),
    ])


def chapters():
    return [chapter_22(), chapter_23(), chapter_24(), chapter_25(), chapter_26(), chapter_27(), chapter_28(), chapter_29(),
            chapter_30(), chapter_31(), chapter_32(), chapter_33(), chapter_34(), chapter_35(), chapter_36(), chapter_37(),
            chapter_38(), chapter_39(), chapter_40(), chapter_41(), chapter_42()]


# --- errata -----------------------------------------------------------------------------

# kind: misprint (a printed value, corrected row given), rule (a rule changed, corrected rows
# of every table it affects), clarification (wording only). Numbered E1... in section order.
ERRATA = [
    {"kind": "misprint", "table": "mf_amounts", "section": "mf_amount",
     "title": "[[mf_amounts]], row {row}",
     "text": "Two digits of the de column of row {row} of [[mf_amounts]] were transposed in printing. The row reads:"},
    {"kind": "rule", "id": "D1", "section": "cr_round",
     "title": "[[s:cr_round]] Cross rates are rounded to eight places",
     "text": ("In [[s:cr_round]], replace \"rounded half-even to six decimal places\" by \"rounded half-even to eight "
              "decimal places\". Six places lost too much precision for currencies with large rates, such as KRW and "
              "CLP against currencies with small ones, such as KWD and BHD. Rates from the base are still not rounded "
              "([[s:cr_base]]); inverse rates for quoting keep six places ([[s:ir_inverse]]).\n\n"
              "The corrected rows below replace the rows with the same numbers. Conversions between two currencies "
              "other than the base use the corrected cross rates; where a converted amount changes, its row is "
              "listed too.")},
    {"kind": "misprint", "table": "cr_increments", "section": "cr_increments",
     "title": "[[cr_increments]], SEK",
     "text": ("[[cr_increments]] gives the SEK cash increment as 0.50. Sweden withdrew its 50-ore coin in 2010, and "
              "the increment is 1.00 SEK, as the worked examples of [[s:cr_negative]] and [[s:cr_total]] already "
              "assume. The row reads:")},
    {"kind": "misprint", "table": "tr_table", "section": "tr_table",
     "title": "[[tr_table]], CH standard rate from 2024",
     "text": ("The Swiss standard rate valid from 2024-01-01 is 8.1 percent, not 8.0 as printed in [[tr_table]]. The "
              "worked examples already use 8.1. The row reads:")},
    {"kind": "rule", "id": "D3", "section": "ti_split",
     "title": "[[s:ti_split]] The tax of a gross amount is rounded first",
     "text": ("Replace the rule of [[s:ti_split]] by: the tax is gross x rate / (100 + rate), rounded half-up to the "
              "minor unit; the net is the gross less the tax.\n\n"
              "The two rules agree except when the unrounded net falls exactly halfway between two minor units; then "
              "the earlier rule rounded the net up, while the tax, the amount reported to the authorities, should be "
              "the one rounded.")},
    {"kind": "clarification", "section": "td_group",
     "title": "[[s:td_group]] Equal rates",
     "text": ("Lines are grouped by the value of their rate, so rates written 7.7 and 7.70 are one rate and form one "
              "group, listed once. No figures change.")},
    {"kind": "rule", "id": "D4", "section": "dc_us",
     "title": "[[s:dc_us]] 30/360 US and the end of February",
     "text": ("In [[s:dc_us]], replace rule 1 by: \"If D1 is 31, or the start date is the last day of February, change "
              "D1 to 30.\" Rule 2 is unchanged and is applied after the new rule 1, so an end date on the 31st after a "
              "start on the last day of February also has D2 changed to 30.\n\n"
              "Day counts under 30/360 US elsewhere in the specification, and the accrued interest of [[s:ai_simple]] "
              "under 30/360 US, change with it.")},
    {"kind": "clarification", "section": "pt_net",
     "title": "[[s:pt_net]] Days are calendar days",
     "text": ("The N days of Net N and EOM+N terms are calendar days. A business-day convention carried by the terms is "
              "applied once, to the date found by counting calendar days, never to intermediate dates. No figures "
              "change.")},
    {"kind": "rule", "id": "D6", "section": "ag_credits",
     "title": "[[s:ag_credits]] Credit notes and overpayments are current",
     "text": ("Replace [[s:ag_credits]] by: an open item with a negative amount, such as an unapplied credit note or an "
              "overpayment, goes in the bucket current whatever its days past due. A credit is available to the "
              "customer now; showing it as overdue understated the overdue buckets. Items with a positive amount are "
              "placed by their days past due as before.")},
]

# The hidden tests: (id, table key, how many). B12 is a special test.
HIDDEN = [
    ("D1", "cr_cross", 2), ("D2", "cr_round", 2), ("D3", "ti_split", 2), ("D4", "dc_us", 2), ("D5", "ds_amounts", 2), ("D6", "ag_items", 2),
    ("B1", "al_ratios", 1), ("B2", "xr_in_force", 1), ("B3", "cv_convert", 1), ("B4", "rm_places", 1), ("B5", "tx_examples", 1),
    ("B6", "tc_examples", 1), ("B7", "mo_add", 1), ("B8", "ds_amounts", 1), ("B9", "pt_due", 1), ("B10", "pd_dates", 1),
    ("B11", "ag_items", 1), ("T", "dp_parse", 1),
    ("general", "mf_amounts", 1), ("general", "tr_in_force", 1), ("general", "bd_adjust", 1), ("general", "an_payment", 1),
    ("general", "ch_periods", 1),
]


def special_tests(seed):
    """Hidden tests that are not rows of a table: B12 needs two returns worked out in a row."""
    entries = []
    current = None
    for day, ref, account, amount, tax_code, partner in company_rows(seed, 0):
        if (day, ref) != current:
            entries.append([])
            current = (day, ref)
        entries[-1].append((day, ref, account, amount, tax_code, partner))
    taxed = [e for e in entries if any(p[4] for p in e)]
    january = [e for e in taxed if e[0][0].month == 1][:5]
    february = [e for e in taxed if e[0][0].month == 2][:5]
    lines = ["date,reference,account,debit,credit,currency,tax_code,partner"]
    for entry in january + february:
        for day, ref, account, amount, tax_code, partner in entry:
            debit = major(amount, "EUR") if amount > 0 else ""
            credit = major(-amount, "EUR") if amount < 0 else ""
            lines.append(",".join([day.isoformat(), ref, account, debit, credit, "EUR", tax_code, partner]))
    return [{
        "id": "B12",
        "module": "reports",
        "class": "VatReturnTest",
        "name": "test_second_return_of_a_journal",
        "consts": {"JOURNAL": "\n".join(lines) + "\n"},
        "imports": [("ledgerlite.reports.journal", "read_journal"), ("ledgerlite.reports.vat", "vat_return")],
        "pre": ["journal = read_journal(io.StringIO(JOURNAL))", "vat_return(journal, date(2026, 1, 1), date(2026, 1, 31))"],
        "expr": "vat_return(journal, date(2026, 2, 1), date(2026, 2, 28)).boxes",
    }]
