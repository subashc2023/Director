import unittest

from importers import bank_csv, invoice_csv
from importers.report import summary
from tests.helpers import sample


class SummaryTest(unittest.TestCase):
    def test_a_bank_file(self):
        text = summary(bank_csv.to_requests(sample("pacific.csv"), "pacific"), "payment")
        self.assertEqual(
            text.split("\n"),
            [
                "3 payments, 1 rejected",
                "  2026-02-03  INV-2026-0001  119.00",  #<minor
                "  2026-02-14  INV-2026-0002  40.00",  #<minor
                "  2026-02-20  INV-2026-0002  19.50",  #<minor
                "  2026-02-03  INV-2026-0001  119.00 EUR",  #>minor
                "  2026-02-14  INV-2026-0002  40.00 EUR",  #>minor
                "  2026-02-20  INV-2026-0002  19.50 EUR",  #>minor
                "Rejected:",
                "  row 4: not a payment to us: the amount is not more than zero",  #<errobj
                "  row 4: [importers/invalid] not a payment to us: the amount is not more than zero",  #>errobj
            ],
        )

    def test_an_invoice_file(self):
        text = "customer,currency,issue_date,terms,description,quantity,unit_price,category\nC0001,EUR,2026-01-15,Net 30,Widget,2,50.00,standard\n"
        self.assertEqual(
            summary(invoice_csv.to_requests(text), "invoice").split("\n"),
            ["1 invoice", "  2026-01-15  C0001  Net 30  1 line"],
        )


if __name__ == "__main__":
    unittest.main()
