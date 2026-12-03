import os
from datetime import date

from ledgerlite.money import Money
from ledgerlite.reports import Entry, Journal, Posting, default_chart, load_journal

FIXTURE = os.path.join(os.path.dirname(__file__), "fixtures", "journal_2026q1.csv")


def eur(cents):
    return Money(cents, "EUR")


def quarter():
    return load_journal(FIXTURE)


def chart():
    return default_chart()


def small_journal():
    """A few entries of a small company's January 2026."""
    return Journal(
        [
            Entry(date(2026, 1, 2), [Posting("1300", eur(5000000)), Posting("3000", eur(-5000000))], "CAPITAL"),
            Entry(
                date(2026, 1, 10),
                [Posting("1200", eur(119000), partner="Alder & Co"), Posting("4000", eur(-100000), "S"), Posting("2200", eur(-19000), "SV")],
                "INV-2026-0001",
            ),
            Entry(
                date(2026, 1, 12),
                [Posting("5000", eur(40000), "P"), Posting("1400", eur(7600), "PV"), Posting("2000", eur(-47600))],
                "BILL-2026-0001",
            ),
            Entry(date(2026, 1, 20), [Posting("6100", eur(20000)), Posting("1300", eur(-20000))], "RENT-01"),
            Entry(date(2026, 1, 25), [Posting("1300", eur(2000)), Posting("4900", eur(-2000))], "OTHER-01"),
            Entry(date(2026, 1, 31), [Posting("7000", eur(5000)), Posting("1300", eur(-5000))], "INT-01"),
            Entry(date(2026, 1, 31), [Posting("8000", eur(7000)), Posting("2400", eur(-7000))], "TAX-01"),
        ]
    )
