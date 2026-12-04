"""What the tests share: the samples, and amounts as the api takes them."""

import os
from decimal import Decimal

SAMPLES = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "samples")


def sample(name):
    with open(os.path.join(SAMPLES, name), encoding="utf-8", newline="") as handle:
        return handle.read()


def money(text, currency="EUR"):
    """An amount as it is written in a request: money("12.50")."""
    #if minor
    return {"minor": int(Decimal(text) * 100), "currency": currency}
    #else
    return float(text)
    #end


def rejected(row, message):
    """A reject as the importers write it."""
    return {"row": row, "reason": message}  #<errobj
    return {"row": row, "error": {"code": "invalid", "message": message, "project": "importers"}}  #>errobj
