"""What the tests share: the demo data, amounts both ways, and the command line in process."""

import contextlib
import io
import os
from decimal import Decimal

from billing_client import cli
from ledgerlite.money.core import Money

DEMO = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "samples", "demo.json")


def eur(text):
    return Money.from_decimal(Decimal(text), "EUR")


def money(text, currency="EUR"):
    """An amount as it is written in a request or a reply: money("12.50")."""
    #if minor
    return {"minor": int(Decimal(text) * 100), "currency": currency}
    #else
    return float(text)
    #end


def command(*args, data=DEMO):
    """(exit status, stdout, stderr) of python3 -m billing_client --data DATA ARGS."""
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            status = cli.main(["--data", data] + list(args))
        except SystemExit as stop:
            status = stop.code
    return status, out.getvalue(), err.getvalue()
