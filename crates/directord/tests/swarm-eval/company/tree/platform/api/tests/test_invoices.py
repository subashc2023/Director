import unittest

from tests.helpers import app_with_customer, invoice, line, money, pay


class CreateTest(unittest.TestCase):
    def test_totals_and_due_date(self):
        app, customer = app_with_customer()
        reply = invoice(app, customer, "2026-01-15")
        self.assertEqual(
            reply,
            {
                "invoice": {
                    "number": "INV-2026-0001",
                    "customer": customer,
                    "issue_date": "2026-01-15",
                    "due_date": "2026-02-14",
                    "terms": "Net 30",
                    "currency": "EUR",
                    "lines": [
                        {
                            "description": "Widget",
                            "quantity": "2",
                            "unit_price": money("50.00"),
                            "category": "standard",
                            "net": money("100.00"),
                        }
                    ],
                    "net": money("100.00"),
                    "tax": money("19.00"),
                    "gross": money("119.00"),
                }
            },
        )

    def test_fractional_quantities_and_reduced_rates(self):
        app, customer = app_with_customer()
        lines = [line("Hours", 1.5, "80.00"), line("Books", "3", "10.00", "reduced")]
        created = invoice(app, customer, "2026-01-15", lines=lines)["invoice"]
        self.assertEqual([item["quantity"] for item in created["lines"]], ["1.5", "3"])
        self.assertEqual(created["net"], money("150.00"))
        self.assertEqual(created["tax"], money("24.90"))
        self.assertEqual(created["gross"], money("174.90"))

    def test_numbers_run_across_customers(self):
        app, first = app_with_customer()
        second = app.handle({"op": "customer.create", "name": "Alpenblick AG", "country": "CH", "currency": "CHF"})
        second = second["customer"]["id"]
        one = invoice(app, first, "2026-01-15")["invoice"]["number"]
        two = invoice(app, second, "2026-01-16", lines=[line("Widget", 1, "50.00", currency="CHF")])
        self.assertEqual((one, two["invoice"]["number"]), ("INV-2026-0001", "INV-2026-0002"))
        self.assertEqual(app.handle({"op": "invoice.get", "number": one})["invoice"]["customer"], first)

    def test_a_new_year_starts_at_one(self):
        app, customer = app_with_customer()
        invoice(app, customer, "2026-12-30")
        self.assertEqual(invoice(app, customer, "2027-01-02")["invoice"]["number"], "INV-2027-0001")

    def test_end_of_month_terms(self):
        app, customer = app_with_customer()
        created = invoice(app, customer, "2026-01-20", terms="EOM+10")["invoice"]
        self.assertEqual((created["terms"], created["due_date"]), ("EOM+10", "2026-02-10"))

    def test_an_unknown_customer(self):
        app, _ = app_with_customer()
        reply = invoice(app, "C0009", "2026-01-15")
        self.assertEqual(reply, {"error": "customer C0009 not found"})  #<errobj
        self.assertEqual(reply["error"]["code"], "not_found")  #>errobj

    def test_terms_nobody_can_read(self):
        app, customer = app_with_customer()
        reply = invoice(app, customer, "2026-01-15", terms="whenever")
        self.assertIn("cannot read payment terms", reply["error"])  #<errobj
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj
        self.assertIn("cannot read payment terms", reply["error"]["message"])  #>errobj

    def test_no_lines(self):
        app, customer = app_with_customer()
        reply = app.handle(
            {"op": "invoice.create", "customer": customer, "issue_date": "2026-01-15", "terms": "Net 30", "lines": []}
        )
        self.assertEqual(reply, {"error": "lines must be a list with at least one line"})  #<errobj
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj

    def test_a_category_that_is_not_one(self):
        app, customer = app_with_customer()
        reply = invoice(app, customer, "2026-01-15", lines=[line("Widget", 1, "50.00", "luxury")])
        self.assertIn("is not a tax category", reply["error"])  #<errobj
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj

    def test_a_date_written_another_way(self):
        app, customer = app_with_customer()
        reply = invoice(app, customer, "15 January 2026")
        self.assertEqual(reply, {"error": "issue_date must be a date written YYYY-MM-DD"})  #<errobj
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj


class GetTest(unittest.TestCase):
    def test_get_gives_what_create_gave(self):
        app, customer = app_with_customer()
        created = invoice(app, customer, "2026-01-15")
        self.assertEqual(app.handle({"op": "invoice.get", "number": "INV-2026-0001"}), created)

    def test_an_unknown_invoice(self):
        app, _ = app_with_customer()
        reply = app.handle({"op": "invoice.get", "number": "INV-2026-0099"})
        self.assertEqual(reply, {"error": "invoice INV-2026-0099 not found"})  #<errobj
        self.assertEqual(reply["error"], {"code": "not_found", "message": "invoice INV-2026-0099 not found", "project": "api"})  #>errobj


def numbers(reply):
    return [item["number"] for item in reply["invoices"]]


class ListTest(unittest.TestCase):
    def setUp(self):
        self.app, self.customer = app_with_customer()
        invoice(self.app, self.customer, "2026-01-15")  # INV-2026-0001, due 2026-02-14
        invoice(self.app, self.customer, "2026-02-01")  # INV-2026-0002, due 2026-03-03

    def list(self, **fields):
        return self.app.handle(dict({"op": "invoice.list"}, **fields))

    def test_everything_in_the_order_created(self):
        reply = self.list()
        self.assertEqual(numbers(reply), ["INV-2026-0001", "INV-2026-0002"])
        self.assertEqual(
            reply["invoices"][0],
            {
                "number": "INV-2026-0001",
                "customer": self.customer,
                "issue_date": "2026-01-15",
                "due_date": "2026-02-14",
                "currency": "EUR",
                "gross": money("119.00"),
            },
        )

    def test_by_customer(self):
        other = self.app.handle({"op": "customer.create", "name": "Alpenblick AG", "country": "CH", "currency": "CHF"})
        self.assertEqual(numbers(self.list(customer=other["customer"]["id"])), [])
        self.assertEqual(len(numbers(self.list(customer=self.customer))), 2)

    def test_open_and_paid(self):
        pay(self.app, "P1", "INV-2026-0001", "119.00", "2026-02-10")
        self.assertEqual(numbers(self.list(status="paid", on="2026-02-20")), ["INV-2026-0001"])
        self.assertEqual(numbers(self.list(status="open", on="2026-02-20")), ["INV-2026-0002"])
        self.assertEqual(numbers(self.list(status="open", on="2026-02-09")), ["INV-2026-0001", "INV-2026-0002"])

    def test_an_invoice_due_today_is_not_overdue(self):
        self.assertEqual(numbers(self.list(status="overdue", on="2026-02-14")), [])
        self.assertEqual(numbers(self.list(status="overdue", on="2026-02-15")), ["INV-2026-0001"])

    def test_an_invoice_not_yet_issued_has_no_status(self):
        self.assertEqual(numbers(self.list(status="open", on="2026-01-20")), ["INV-2026-0001"])

    def test_a_status_needs_a_date(self):
        reply = self.list(status="overdue")
        self.assertEqual(reply, {"error": "on is missing"})  #<errobj
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj

    def test_a_status_that_is_not_one(self):
        reply = self.list(status="late", on="2026-02-20")
        self.assertEqual(reply, {"error": "status must be one of open, paid, overdue"})  #<errobj
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj


class BalanceTest(unittest.TestCase):
    def setUp(self):
        self.app, self.customer = app_with_customer()
        invoice(self.app, self.customer, "2026-01-15")  # due 2026-02-14

    def balance(self, on):
        return self.app.handle({"op": "invoice.balance", "number": "INV-2026-0001", "on": on})["balance"]

    def test_nothing_paid_and_not_yet_due(self):
        self.assertEqual(
            self.balance("2026-02-14"),
            {
                "invoice": "INV-2026-0001",
                "on": "2026-02-14",
                "currency": "EUR",
                "gross": money("119.00"),
                "paid": money("0.00"),
                "due": money("119.00"),
                "overdue_days": 0,
            },
        )

    def test_days_overdue(self):
        self.assertEqual(self.balance("2026-03-01")["overdue_days"], 15)

    def test_a_part_payment(self):
        pay(self.app, "P1", "INV-2026-0001", "19.00", "2026-02-20")
        after = self.balance("2026-03-01")
        self.assertEqual((after["paid"], after["due"], after["overdue_days"]), (money("19.00"), money("100.00"), 15))

    def test_a_payment_counts_from_its_date(self):
        pay(self.app, "P1", "INV-2026-0001", "119.00", "2026-02-20")
        self.assertEqual(self.balance("2026-02-19")["due"], money("119.00"))
        paid = self.balance("2026-02-20")
        self.assertEqual((paid["due"], paid["overdue_days"]), (money("0.00"), 0))


if __name__ == "__main__":
    unittest.main()
