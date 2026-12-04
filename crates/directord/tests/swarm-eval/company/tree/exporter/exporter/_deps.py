#only exporter
"""Puts the project this one builds on, the client, on the import path.

The company's folder is two levels up; COMPANY_ROOT overrides it.
"""

import os
import sys

COMPANY = os.environ.get("COMPANY_ROOT") or os.path.abspath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
)

path = os.path.join(COMPANY, "client")
if path not in sys.path:
    sys.path.insert(0, path)

import billing_client  # noqa: E402,F401  (which puts the api and ledgerlite on the path)
