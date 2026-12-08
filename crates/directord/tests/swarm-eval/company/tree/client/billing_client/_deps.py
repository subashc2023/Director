"""Puts the project this one builds on, the api, on the import path.

The company's folder is two levels up; COMPANY_ROOT overrides it. The api puts
ledgerlite there itself.
"""

import os
import sys

COMPANY = os.environ.get("COMPANY_ROOT") or os.path.abspath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
)


def add(*parts):
    path = os.path.join(COMPANY, *parts)
    if path not in sys.path:
        sys.path.insert(0, path)


add("platform", "api")

import billing_api  # noqa: E402,F401  (which puts ledgerlite on the path)
