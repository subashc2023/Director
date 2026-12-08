import unittest
from datetime import date

from importers import bank_csv
from ledgerlite.money.core import Money
from tests.helpers import money, rejected, sample


class ReadTest(unittest.TestCase):
    def test_pacific_rows(self):
        entries, rejects = bank_csv.read(sample("pacific.csv"), "pacific")
        self.assertEqual(rejects, [])
        self.assertEqual(
            entries[0],
            bank_csv.Entry(1, date(2026, 2, 3), Money(11900, "EUR"), "Invoice INV-2026-0001", "Nordwind GmbH"),
        )
        self.assertEqual(entries[3].amount, Money(-800, "EUR"))

    def test_a_row_that_cannot_be_read_is_rejected(self):
        text = "Date,Amount,Currency,Memo,Payer\nsoon,119.00,EUR,INV-2026-0001,Nordwind GmbH\n02/03/2026,lots,EUR,INV-2026-0001,Nordwind GmbH\n"
        entries, rejects = bank_csv.read(text, "pacific")
        self.assertEqual(entries, [])
        self.assertEqual(rejects, [rejected(1, "not a date: 'soon'"), rejected(2, "not an amount: 'lots'")])

    def test_a_file_from_another_bank(self):
        with self.assertRaises(bank_csv.BankFileError):
            bank_csv.read(sample("pacific.csv"), "nordbank")
        with self.assertRaises(bank_csv.BankFileError):
            bank_csv.read(sample("pacific.csv"), "sparbank")


class ToRequestsTest(unittest.TestCase):
    def test_pacific_sample(self):
        result = bank_csv.to_requests(sample("pacific.csv"), "pacific")
        self.assertEqual(
            [(r["op"], r["invoice"], r["amount"], r["date"]) for r in result.requests],
            [
                ("payment.record", "INV-2026-0001", money("119.00"), "2026-02-03"),
                ("payment.record", "INV-2026-0002", money("40.00"), "2026-02-14"),
                ("payment.record", "INV-2026-0002", money("19.50"), "2026-02-20"),
            ],
        )
        self.assertEqual(result.rejects, [rejected(4, "not a payment to us: the amount is not more than zero")])
        self.assertEqual(result.notes, [])

    def test_nordbank_sample(self):
        result = bank_csv.to_requests(sample("nordbank.csv"), "nordbank")
        self.assertEqual(
            [(r["invoice"], r["amount"], r["date"]) for r in result.requests],
            [("INV-2026-0001", money("119.00"), "2026-02-03"), ("INV-2026-0002", money("59.50"), "2026-02-14")],
        )
        self.assertEqual(
            result.rejects,
            [
                rejected(4, "not a payment to us: the amount is not more than zero"),
                rejected(5, "no invoice number in the reference"),
            ],
        )
        self.assertEqual(result.notes, ["1 duplicate dropped"])

    def test_ids_are_the_same_for_the_same_line_and_differ_otherwise(self):
        first = bank_csv.to_requests(sample("pacific.csv"), "pacific").requests
        again = bank_csv.to_requests(sample("pacific.csv"), "pacific").requests
        self.assertEqual([r["id"] for r in first], [r["id"] for r in again])
        self.assertEqual(len({r["id"] for r in first}), 3)

    def test_the_invoice_number_in_a_reference(self):
        self.assertEqual(bank_csv.invoice_number("Rechnung inv-2026-0001, danke"), "INV-2026-0001")
        self.assertIsNone(bank_csv.invoice_number("Danke fuer die schnelle Lieferung"))


if __name__ == "__main__":
    unittest.main()
