"""Exchange-rate tables: rates per unit of a base currency, published on dates."""

import bisect
import csv
import os
from datetime import date
from decimal import Decimal

from ledgerlite.currency.table import get as get_currency

BASE = "EUR"

_DATA_FILE = os.path.join(os.path.dirname(__file__), "data", "rates.csv")


class MissingRate(LookupError):
    """Raised when no rate is published for a currency on or before a date."""


class RateTable:
    """Rates quoted as units of a currency per one unit of the base currency.

    A rate holds from its publication date until the next publication for the same
    currency.
    """

    def __init__(self, base=BASE):
        self.base = get_currency(base).code
        self._dates = {}
        self._rates = {}

    def add(self, currency, on, rate):
        currency = get_currency(currency).code
        if currency == self.base:
            raise ValueError("the base currency %s has no rate" % self.base)
        rate = Decimal(str(rate))
        if rate <= 0:
            raise ValueError("a rate must be positive, got %s" % rate)
        dates = self._dates.setdefault(currency, [])
        rates = self._rates.setdefault(currency, [])
        i = bisect.bisect_left(dates, on)
        if i < len(dates) and dates[i] == on:
            rates[i] = rate
        else:
            dates.insert(i, on)
            rates.insert(i, rate)

    def currencies(self):
        """The currencies with at least one rate, sorted."""
        return sorted(self._dates)

    def publications(self, currency):
        """The dates on which a currency's rate was published, oldest first."""
        return list(self._dates.get(currency.upper(), ()))

    def __len__(self):
        return sum(len(dates) for dates in self._dates.values())

    def _position(self, currency, on):
        dates = self._dates.get(currency)
        if not dates:
            raise MissingRate("no rates for %s" % currency)
        i = bisect.bisect_left(dates, on) - 1  #<B2
        i = bisect.bisect_right(dates, on) - 1  #>B2
        if i < 0:
            raise MissingRate("no %s rate on or before %s" % (currency, on.isoformat()))
        return i

    def rate_on(self, currency, on):
        """The rate in force for a currency on a date."""
        currency = currency.upper()
        if currency == self.base:
            return Decimal(1)
        i = self._position(currency, on)
        return self._rates[currency][i]

    def effective_date(self, currency, on):
        """The publication date of the rate in force on a date."""
        currency = currency.upper()
        if currency == self.base:
            return on
        i = self._position(currency, on)
        return self._dates[currency][i]

    def latest(self, currency):
        """The last published (date, rate) for a currency."""
        currency = currency.upper()
        if not self._dates.get(currency):
            raise MissingRate("no rates for %s" % currency)
        return self._dates[currency][-1], self._rates[currency][-1]

    @classmethod
    def load(cls, path=None, base=BASE):
        """Read a CSV of date,currency,rate rows."""
        table = cls(base)
        with open(path or _DATA_FILE, newline="", encoding="utf-8") as handle:
            for row in csv.DictReader(handle):
                table.add(row["currency"], date.fromisoformat(row["date"]), row["rate"])
        return table


_default = None


def default_rates():
    """The rates shipped with ledgerlite, loaded once."""
    global _default
    if _default is None:
        _default = RateTable.load()
    return _default
