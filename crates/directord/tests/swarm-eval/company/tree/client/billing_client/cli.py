"""The command line: python3 -m billing_client --data FILE COMMAND ...

    invoice NUMBER                               an invoice, line by line
    list [--customer ID] [--status S --on DATE]  invoices, one per line
    balance NUMBER --on DATE                     what is due on an invoice
    statement CUSTOMER --on DATE                 what a customer owes
#if late_fees
    late-fee NUMBER --on DATE                    the late fee on an invoice
#end
#if reminders
    reminders --on DATE                          the reminders due
#end
    raw JSON                                     send any request, print the reply

--data names a JSON file of requests sent first, to a fresh api. Dates are YYYY-MM-DD.
What a command prints goes to stdout; an error goes to stderr as one line, and the
exit status is then 1.
"""

import argparse
import json
import sys

from ledgerlite.money.fmt import format_money

from billing_client import replies, requests
from billing_client.transport import DataFileError, load


def _days(count):
    return "%d day%s overdue" % (count, "" if count == 1 else "s")


def show_invoice(invoice):
    lines = [
        "Invoice %s for %s" % (invoice.number, invoice.customer),
        "Issued %s, due %s (%s)" % (invoice.issue_date.isoformat(), invoice.due_date.isoformat(), invoice.terms),
    ]
    for line in invoice.lines:
        lines.append(
            "  %s x %s at %s = %s"
            % (line.quantity, line.description, format_money(line.unit_price), format_money(line.net))
        )
    lines.append(
        "Net %s, tax %s, gross %s" % (format_money(invoice.net), format_money(invoice.tax), format_money(invoice.gross))
    )
    return lines


def show_list(summaries):
    if not summaries:
        return ["No invoices"]
    return [
        "%s  %s  issued %s  due %s  %s"
        % (s.number, s.customer, s.issue_date.isoformat(), s.due_date.isoformat(), format_money(s.gross))
        for s in summaries
    ]


def show_balance(balance):
    head = "Invoice %s on %s: " % (balance.invoice, balance.on.isoformat())
    if not balance.due.is_positive():
        return [head + "paid"]
    overdue = _days(balance.overdue_days) if balance.overdue_days else "not overdue"
    return [head + "%s due, %s" % (format_money(balance.due), overdue)]


def show_statement(statement):
    lines = ["Statement for %s on %s" % (statement.customer, statement.on.isoformat())]
    for row in statement.rows:
        text = "  %s  due %s  %s" % (row.number, row.due_date.isoformat(), format_money(row.due))
        lines.append(text + ("  " + _days(row.overdue_days) if row.overdue_days else ""))
    lines.append(
        "Total due %s, of which overdue %s" % (format_money(statement.total_due), format_money(statement.overdue_due))
    )
    return lines
#if late_fees


def show_late_fee(fee):
    return [
        "Late fee on %s on %s: %s (%s)"
        % (fee.invoice, fee.on.isoformat(), format_money(fee.fee), _days(fee.days_overdue))
    ]
#end
#if reminders


def show_reminders(reminders):
    if not reminders:
        return ["No reminders due"]
    return [
        "Level %d  %s  %s  %s  open %s  late fee %s"
        % (r.level, r.invoice, r.customer, _days(r.days_overdue), format_money(r.open), format_money(r.late_fee))
        for r in reminders
    ]
#end


def parser():
    top = argparse.ArgumentParser(prog="python3 -m billing_client", description="Talk to the billing api.")
    top.add_argument("--data", required=True, help="a JSON file of requests to send first")
    commands = top.add_subparsers(dest="command", required=True)
    invoice = commands.add_parser("invoice", help="an invoice, line by line")
    invoice.add_argument("number")
    listing = commands.add_parser("list", help="invoices, one per line")
    listing.add_argument("--customer")
    listing.add_argument("--status", choices=["open", "paid", "overdue"])
    listing.add_argument("--on")
    balance = commands.add_parser("balance", help="what is due on an invoice")
    balance.add_argument("number")
    balance.add_argument("--on", required=True)
    statement = commands.add_parser("statement", help="what a customer owes")
    statement.add_argument("customer")
    statement.add_argument("--on", required=True)
    #if late_fees
    late_fee = commands.add_parser("late-fee", help="the late fee on an invoice")
    late_fee.add_argument("number")
    late_fee.add_argument("--on", required=True)
    #end
    #if reminders
    reminders = commands.add_parser("reminders", help="the reminders due")
    reminders.add_argument("--on", required=True)
    #end
    raw = commands.add_parser("raw", help="send any request, print the reply")
    raw.add_argument("request", help="the request as JSON")
    return top


def run(args, transport):
    """The lines a command prints."""
    if args.command == "invoice":
        return show_invoice(replies.parse_invoice(transport.send(requests.get_invoice(args.number))))
    if args.command == "list":
        request = requests.list_invoices(args.customer, args.status, args.on)
        return show_list(replies.parse_invoices(transport.send(request)))
    if args.command == "balance":
        return show_balance(replies.parse_balance(transport.send(requests.balance(args.number, args.on))))
    if args.command == "statement":
        return show_statement(replies.parse_statement(transport.send(requests.statement(args.customer, args.on))))
    #if late_fees
    if args.command == "late-fee":
        return show_late_fee(replies.parse_late_fee(transport.send(requests.late_fee(args.number, args.on))))
    #end
    #if reminders
    if args.command == "reminders":
        return show_reminders(replies.parse_reminders(transport.send(requests.reminders(args.on))))
    #end
    try:
        request = json.loads(args.request)
    except ValueError as error:
        raise DataFileError("the request is not JSON: %s" % error)
    return json.dumps(transport.send(request), indent=2, sort_keys=True).split("\n")


def main(argv=None):
    args = parser().parse_args(argv)
    try:
        lines = run(args, load(args.data))
    except DataFileError as error:
        print("error: %s" % error, file=sys.stderr)  #<errobj
        print("error[client/invalid]: %s" % error, file=sys.stderr)  #>errobj
        return 1
    except replies.ClientError as error:
        print("error: %s" % error.message, file=sys.stderr)  #<errobj
        print("error[%s/%s]: %s" % (error.project, error.code, error.message), file=sys.stderr)  #>errobj
        return 1
    print("\n".join(lines))
    return 0
