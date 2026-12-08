"""Puts the project this one builds on, ledgerlite, on the import path.

The company's folder is three levels up; COMPANY_ROOT overrides it.
"""

import os
import sys

COMPANY = os.environ.get("COMPANY_ROOT") or os.path.abspath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..")
)


def add(*parts):
    path = os.path.join(COMPANY, *parts)
    if path not in sys.path:
        sys.path.insert(0, path)


add("ledgerlite")
