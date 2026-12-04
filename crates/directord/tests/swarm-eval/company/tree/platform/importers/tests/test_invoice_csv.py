import unittest

from importers import invoice_csv
from tests.helpers import money, rejected, sample

HEADER = "customer,currency,issue_date,terms,description,quantity,unit_price,category\n"


class ReadTest(unittest.TestCase):
    def test_sample(self):
        result = invoice_csv.to_requests(sample("invoices.csv"))
        self.assertEqual(
            result.requests,
            [
                {
                    "op": "invoice.create",
                    "customer": "C0001",
                    "issue_date": "2026-01-15",
                    "terms": "Net 30",
                    "lines": [
                        {"description": "Widget", "quantity": 2, "unit_price": money("50.00"), "category": "standard"}
                    ],
                },
                {
                    "op": "invoice.create",
                    "customer": "C0001",
                    "issue_date": "2026-02-01",
                    "terms": "Net 30",
                    "lines": [
                        {
                            "description": "Consulting hours",
                            "quantity": "1.5",
                            "unit_price": money("80.00"),
                            "category": "standard",
                        },
                        {"description": "Handbook", "quantity": 3, "unit_price": money("10.00"), "category": "reduced"},
                    ],
                },
                {
                    "op": "invoice.create",
                    "customer": "C0001",
                    "issue_date": "2026-02-10",
                    "terms": "EOM+10",
                    "lines": [
                        {"description": "Machine", "quantity": 1, "unit_price": money("1250.00"), "category": "standard"}
                    ],
                },
            ],
        )
        self.assertEqual(result.rejects, [rejected(5, "not a date written YYYY-MM-DD: '10 Feb 2026'")])

    def test_fractional_quantities(self):
        text = HEADER + "C0001,EUR,2026-02-01,Net 30,Hours,1.5,80.00,standard\nC0001,EUR,2026-02-01,Net 30,Days,0.25,600.00,standard\n"
        lines = invoice_csv.to_requests(text).requests[0]["lines"]
        self.assertEqual([line["quantity"] for line in lines], ["1.5", "0.25"])

    def test_a_bad_row_leaves_the_rest_of_its_invoice(self):
        text = HEADER + "C0001,EUR,2026-02-01,Net 30,Hours,many,80.00,standard\nC0001,EUR,2026-02-01,Net 30,Handbook,3,10.00,reduced\n"
        result = invoice_csv.to_requests(text)
        self.assertEqual([line["description"] for line in result.requests[0]["lines"]], ["Handbook"])
        self.assertEqual(result.rejects, [rejected(1, "not a quantity: 'many'")])

    def test_a_file_without_the_columns(self):
        with self.assertRaises(invoice_csv.InvoiceFileError):
            invoice_csv.to_requests("customer,issue_date\nC0001,2026-02-01\n")


if __name__ == "__main__":
    unittest.main()
