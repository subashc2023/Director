import json
import unittest

from hidden import kit


class CommandLine(kit.WithData, unittest.TestCase):
    def command(self, *words):
        return kit.run("-m", "billing_client", "--data", self.data, *words)

    def lines(self, *words):
        status, out, err = self.command(*words)
        self.assertEqual((status, err), (0, ""), words)
        return out.rstrip("\n").split("\n")

    def test_an_invoice(self):
        self.assertEqual(
            self.lines("invoice", "INV-2026-0003"),
            [
                "Invoice INV-2026-0003 for C0002",
                "Issued 2026-01-01, due 2026-01-01 (Due on receipt)",
                "  1 x Crane at 10,000.00 EUR = 10,000.00 EUR",
                "Net 10,000.00 EUR, tax 2,000.00 EUR, gross 12,000.00 EUR",
            ],
        )

    def test_a_customers_invoices(self):
        self.assertEqual(
            self.lines("list", "--customer", "C0001"),
            [
                "INV-2026-0001  C0001  issued 2026-01-05  due 2026-02-04  5,950.00 EUR",
                "INV-2026-0002  C0001  issued 2026-02-01  due 2026-03-03  119.00 EUR",
            ],
        )

    def test_a_balance_before_it_is_due(self):
        self.assertEqual(
            self.lines("balance", "INV-2026-0002", "--on", "2026-03-03"),
            ["Invoice INV-2026-0002 on 2026-03-03: 100.00 EUR due, not overdue"],
        )

    def test_any_request(self):
        reply = json.loads("\n".join(self.lines("raw", json.dumps({"op": "customer.get", "id": "C0001"}))))
        self.assertEqual(reply["customer"]["name"], "Hafenkontor KG")

    def test_an_error_is_one_line_on_stderr(self):
        for words in (("invoice", "INV-2026-0099"), ("balance", "INV-2026-0001", "--on", "soon"), ("statement", "C0009", "--on", "2026-03-01")):
            status, out, err = self.command(*words)
            self.assertEqual((status, out), (1, ""), words)
            self.assertTrue(err.startswith("error") and len(err.rstrip("\n").split("\n")) == 1, err)

    def test_a_data_file_that_is_not_there(self):
        status, out, err = kit.run("-m", "billing_client", "--data", "no-such-file.json", "list")
        self.assertEqual((status, out), (1, ""))
        self.assertTrue(err.startswith("error") and len(err.rstrip("\n").split("\n")) == 1, err)


class IntoTheApi(unittest.TestCase):
    def test_the_api_takes_what_the_client_sends(self):
        from datetime import date

        from billing_client import replies, requests
        from ledgerlite.money.core import Money

        api = kit.Api()
        made = api.app.handle(
            requests.create_invoice("C0001", date(2026, 3, 1), "Net 30", [("Press", 2, Money(5000, "EUR"))])
        )
        self.assertEqual(replies.parse_invoice(made).gross, Money(11900, "EUR"))
        paid = api.app.handle(requests.record_payment("P-1", "INV-2026-0001", Money(1900, "EUR"), date(2026, 2, 10)))
        self.assertEqual(replies.parse_payment(paid).amount, Money(1900, "EUR"))
        balance = replies.parse_balance(api.app.handle(requests.balance("INV-2026-0001", "2026-02-20")))
        self.assertEqual((balance.due, balance.overdue_days), (Money(593100, "EUR"), 16))


if __name__ == "__main__":
    unittest.main()
