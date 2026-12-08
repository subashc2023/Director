import unittest
from datetime import date
from decimal import Decimal

from billing_client import replies, requests
from billing_client.transport import load
from ledgerlite.money.core import Money
from tests.helpers import DEMO, eur


class ParseTest(unittest.TestCase):
    def setUp(self):
        self.api = load(DEMO)

    def test_customer(self):
        customer = replies.parse_customer(self.api.send(requests.get_customer("C0002")))
        self.assertEqual(customer, replies.Customer("C0002", "Alpenblick AG", "CH", "CHF"))

    def test_invoice(self):
        invoice = replies.parse_invoice(self.api.send(requests.get_invoice("INV-2026-0002")))
        self.assertEqual((invoice.number, invoice.customer, invoice.terms, invoice.currency), ("INV-2026-0002", "C0001", "Net 30", "EUR"))
        self.assertEqual((invoice.issue_date, invoice.due_date), (date(2026, 2, 1), date(2026, 3, 3)))
        self.assertEqual((invoice.net, invoice.tax, invoice.gross), (eur("150.00"), eur("24.90"), eur("174.90")))
        self.assertEqual(
            invoice.lines[0],
            replies.InvoiceLine("Consulting hours", Decimal("1.5"), eur("80.00"), "standard", eur("120.00")),
        )

    def test_invoices(self):
        summaries = replies.parse_invoices(self.api.send(requests.list_invoices(customer="C0002")))
        self.assertEqual([s.number for s in summaries], ["INV-2026-0003"])
        self.assertEqual(summaries[0].gross.currency, "CHF")

    def test_balance(self):
        balance = replies.parse_balance(self.api.send(requests.balance("INV-2026-0002", "2026-03-20")))
        self.assertEqual(
            balance,
            replies.Balance("INV-2026-0002", date(2026, 3, 20), eur("174.90"), eur("59.50"), eur("115.40"), 17),
        )

    def test_payment(self):
        reply = self.api.send(requests.record_payment("P-2001", "INV-2026-0002", eur("15.40"), "2026-03-01"))
        self.assertEqual(
            replies.parse_payment(reply),
            replies.Payment("P-2001", "INV-2026-0002", eur("15.40"), date(2026, 3, 1), False),
        )

    def test_statement(self):
        statement = replies.parse_statement(self.api.send(requests.statement("C0001", "2026-02-20")))
        self.assertEqual([row.number for row in statement.rows], ["INV-2025-0001", "INV-2026-0004", "INV-2026-0002"])
        self.assertEqual(statement.rows[2], replies.StatementRow("INV-2026-0002", date(2026, 3, 3), eur("115.40"), 0))
        self.assertEqual((statement.total_due, statement.overdue_due), (eur("12015.40"), eur("11900.00")))
    #if late_fees

    def test_late_fee(self):
        fee = replies.parse_late_fee(self.api.send(requests.late_fee("INV-2026-0004", "2026-02-04")))
        self.assertEqual(fee, replies.LateFee("INV-2026-0004", date(2026, 2, 4), 0, Money(0, "EUR")))
    #end
    #if reminders

    def test_reminders(self):
        reminders = replies.parse_reminders(self.api.send(requests.reminders("2026-12-31")))
        self.assertEqual([r.invoice for r in reminders][:1], ["INV-2025-0001"])
        self.assertEqual({r.level for r in reminders}, {3})
        self.assertIsInstance(reminders[0].late_fee, Money)
    #end

    def test_an_error_reply_raises(self):
        with self.assertRaises(replies.ClientError) as caught:
            replies.parse_invoice(self.api.send(requests.get_invoice("INV-2026-0099")))
        self.assertEqual(caught.exception.message, "invoice INV-2026-0099 not found")
        self.assertEqual((caught.exception.code, caught.exception.project), ("not_found", "api"))  #>errobj


if __name__ == "__main__":
    unittest.main()
