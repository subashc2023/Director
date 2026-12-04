#only exporter
"""python3 -m exporter invoices --data FILE --out FILE
python3 -m exporter reminders --data FILE --on DATE --out FILE

--data is a JSON file of requests sent first to a fresh api, as the client's is.
--out - prints the file instead of writing it.
"""

import argparse
import sys

from billing_client import replies, requests
from billing_client.transport import DataFileError, load

from exporter.csvout import amount, day, table

INVOICES = ["number", "customer", "issue_date", "due_date", "net", "tax", "gross", "currency"]
REMINDERS = ["invoice", "customer", "level", "days_overdue", "open", "late_fee", "currency"]


def invoices(api):
    rows = []
    for summary in replies.parse_invoices(api.send(requests.list_invoices())):
        invoice = replies.parse_invoice(api.send(requests.get_invoice(summary.number)))
        rows.append(
            [
                invoice.number,
                invoice.customer,
                day(invoice.issue_date),
                day(invoice.due_date),
                amount(invoice.net),
                amount(invoice.tax),
                amount(invoice.gross),
                invoice.currency,
            ]
        )
    return table(INVOICES, rows)


def reminders(api, on):
    rows = [
        [r.invoice, r.customer, r.level, r.days_overdue, amount(r.open), amount(r.late_fee), r.open.currency]
        for r in replies.parse_reminders(api.send(requests.reminders(on)))
    ]
    return table(REMINDERS, rows)


def main(argv=None):
    parser = argparse.ArgumentParser(prog="python3 -m exporter", description="CSV exports of the billing data.")
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("invoices", "reminders"):
        command = commands.add_parser(name)
        command.add_argument("--data", required=True, help="a JSON file of requests to send first")
        command.add_argument("--out", required=True, help="the file to write, or - to print it")
        if name == "reminders":
            command.add_argument("--on", required=True, help="the date, YYYY-MM-DD")
    args = parser.parse_args(argv)
    try:
        api = load(args.data)
        text = invoices(api) if args.command == "invoices" else reminders(api, args.on)
        if args.out == "-":
            sys.stdout.write(text)
        else:
            with open(args.out, "w", encoding="utf-8", newline="") as handle:
                handle.write(text)
    except replies.ClientError as error:
        print("error[%s/%s]: %s" % (error.project, error.code, error.message), file=sys.stderr)
        return 1
    except (DataFileError, OSError) as error:
        print("error[exporter/invalid]: %s" % error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
