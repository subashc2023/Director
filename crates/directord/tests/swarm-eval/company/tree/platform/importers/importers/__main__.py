"""python3 -m importers bank BANK FILE | invoices FILE  [--json]

Prints what the file gives: a summary, or with --json the requests for the api.
"""

import argparse
import json
import sys

from importers import bank_csv, invoice_csv
from importers.report import summary


def main(argv=None):
    parser = argparse.ArgumentParser(prog="python3 -m importers", description="Bank and invoice files into api requests.")
    parser.add_argument("--json", action="store_true", help="print the requests as JSON instead of a summary")
    commands = parser.add_subparsers(dest="command", required=True)
    bank = commands.add_parser("bank", help="a bank's CSV file into payment.record requests")
    bank.add_argument("bank", choices=sorted(bank_csv.BANKS))
    bank.add_argument("file")
    invoices = commands.add_parser("invoices", help="an invoice file into invoice.create requests")
    invoices.add_argument("file")
    args = parser.parse_args(argv)
    with open(args.file, encoding="utf-8", newline="") as handle:
        text = handle.read()
    try:
        if args.command == "bank":
            result, noun = bank_csv.to_requests(text, args.bank), "payment"
        else:
            result, noun = invoice_csv.to_requests(text), "invoice"
    except (bank_csv.BankFileError, invoice_csv.InvoiceFileError) as error:
        print("error: %s" % error, file=sys.stderr)  #<errobj
        print("error[importers/invalid]: %s" % error, file=sys.stderr)  #>errobj
        return 1
    if args.json:
        print(json.dumps(result.requests, indent=2, sort_keys=True))
    else:
        print(summary(result, noun))
    return 0


if __name__ == "__main__":
    sys.exit(main())
