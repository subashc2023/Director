"""The chart of accounts."""

import csv
import os
from collections import namedtuple

_DATA_FILE = os.path.join(os.path.dirname(__file__), "data", "chart.csv")

ASSET = "asset"
LIABILITY = "liability"
EQUITY = "equity"
INCOME = "income"
EXPENSE = "expense"
TYPES = (ASSET, LIABILITY, EQUITY, INCOME, EXPENSE)

DEBIT = "debit"
CREDIT = "credit"

BALANCE_SHEET_TYPES = (ASSET, LIABILITY, EQUITY)
PROFIT_AND_LOSS_TYPES = (INCOME, EXPENSE)

Account = namedtuple("Account", "code name type section")


class UnknownAccount(KeyError):
    def __str__(self):
        return "no account %r in the chart" % (self.args[0],)


def normal_side(account_type):
    """The side on which an account of this type normally carries its balance."""
    if account_type not in TYPES:
        raise ValueError("unknown account type %r" % (account_type,))
    return DEBIT if account_type in (ASSET, EXPENSE) else CREDIT


class Chart:
    """A set of accounts, looked up by code and listed in code order."""

    def __init__(self, accounts):
        self._accounts = {}
        for account in accounts:
            if account.type not in TYPES:
                raise ValueError("account %s has unknown type %r" % (account.code, account.type))
            if account.code in self._accounts:
                raise ValueError("account %s appears twice" % account.code)
            self._accounts[account.code] = account

    @classmethod
    def load(cls, path=None):
        with open(path or _DATA_FILE, newline="", encoding="utf-8") as handle:
            return cls(
                Account(row["code"].strip(), row["name"].strip(), row["type"].strip(), row["section"].strip())
                for row in csv.DictReader(handle)
            )

    def __contains__(self, code):
        return code in self._accounts

    def __iter__(self):
        return iter(self._accounts[code] for code in sorted(self._accounts))

    def __len__(self):
        return len(self._accounts)

    def get(self, code):
        try:
            return self._accounts[code]
        except KeyError:
            raise UnknownAccount(code)

    def of_type(self, account_type):
        return [account for account in self if account.type == account_type]

    def in_section(self, section):
        return [account for account in self if account.section == section]

    def sections(self, account_type=None):
        seen = []
        for account in self:
            if (account_type is None or account.type == account_type) and account.section not in seen:
                seen.append(account.section)
        return seen


_default = None


def default_chart():
    global _default
    if _default is None:
        _default = Chart.load()
    return _default
