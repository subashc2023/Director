import json
import unittest

from importers import bank_csv, invoice_csv

from hidden import files, kit
from hidden.kit import m
from hidden.test_work import written


class MoneyAsMinorUnits(unittest.TestCase):
    def test_a_payments_amount(self):
        requests = bank_csv.to_requests(files.PACIFIC, "pacific").requests
        self.assertEqual([request["amount"] for request in requests], [m("5950.00"), m("40.00"), m("60.00")])

    def test_a_lines_unit_price(self):
        requests = invoice_csv.to_requests(files.INVOICES).requests
        prices = [request["lines"][0]["unit_price"] for request in requests]
        self.assertEqual(prices, [m("50.00"), m("80.00"), m("1250.00")])

    def test_no_request_holds_a_float(self):
        for words in (("bank", "nordbank", written(files.NORDBANK)), ("invoices", written(files.INVOICES))):
            status, out, _ = kit.run("-m", "importers", "--json", *words)
            self.assertEqual(status, 0, words)
            requests = json.loads(out)
            self.assertTrue(requests)
            self.assertEqual(list(kit.floats(requests, "requests")), [], words[0])


if __name__ == "__main__":
    unittest.main()
