import json
import os
import tempfile
import unittest

from importers import bank_csv, invoice_csv

from hidden import files, kit


def written(text, name="file.csv"):
    folder = tempfile.mkdtemp()
    path = os.path.join(folder, name)
    with open(path, "w", encoding="utf-8", newline="") as handle:
        handle.write(text)
    return path


class IntoTheApi(unittest.TestCase):
    """What the importers make goes to the api as it is."""

    def setUp(self):
        self.api = kit.Api()

    def send(self, requests):
        replies = [self.api.app.handle(request) for request in requests]
        for request, reply in zip(requests, replies):
            self.assertNotIn("error", reply, request)
        return replies

    def due(self, number):
        reply = self.api.handle({"op": "invoice.balance", "number": number, "on": "2026-12-31"})
        return kit.minor(reply["balance"]["due"])

    def test_an_invoice_file(self):
        replies = self.send(invoice_csv.to_requests(files.INVOICES).requests)
        self.assertEqual([reply["invoice"]["number"] for reply in replies], ["INV-2026-0004", "INV-2026-0005", "INV-2026-0006"])
        self.assertEqual([self.due(number) for number in ("INV-2026-0004", "INV-2026-0006")], [11900, 150000])

    def test_a_bank_file(self):
        self.send(bank_csv.to_requests(files.PACIFIC, "pacific").requests)
        self.assertEqual((self.due("INV-2026-0001"), self.due("INV-2026-0002")), (0, 0))

    def test_the_same_bank_file_twice_counts_once(self):
        for _ in range(2):
            self.send(bank_csv.to_requests(files.NORDBANK, "nordbank").requests)
        self.assertEqual((self.due("INV-2026-0001"), self.due("INV-2026-0002")), (0, 6000))


class Rejects(unittest.TestCase):
    def test_the_rows_of_a_bank_file_that_are_not_payments(self):
        result = bank_csv.to_requests(files.NORDBANK, "nordbank")
        self.assertEqual([rejected["row"] for rejected in result.rejects], [4, 5, 6])
        self.assertEqual(len(result.requests), 2)

    def test_the_rows_of_an_invoice_file_that_cannot_be_read(self):
        result = invoice_csv.to_requests(files.INVOICES)
        self.assertEqual([rejected["row"] for rejected in result.rejects], [4])
        self.assertEqual(len(result.requests), 3)


class CommandLine(unittest.TestCase):
    def test_a_summary(self):
        status, out, err = kit.run("-m", "importers", "bank", "nordbank", written(files.NORDBANK))
        self.assertEqual((status, err), (0, ""))
        lines = out.rstrip("\n").split("\n")
        self.assertTrue(lines[0].startswith("2 payments, 1 duplicate dropped, 3 rejected"), lines[0])
        self.assertIn("INV-2026-0001", lines[1])
        self.assertRegex(lines[1], r"5,?950\.00")

    def test_the_requests_as_json(self):
        status, out, _ = kit.run("-m", "importers", "--json", "invoices", written(files.INVOICES))
        self.assertEqual(status, 0)
        requests = json.loads(out)
        self.assertEqual([request["op"] for request in requests], ["invoice.create"] * 3)
        self.assertEqual(requests, json.loads(json.dumps(invoice_csv.to_requests(files.INVOICES).requests)))

    def test_a_file_that_is_not_the_banks(self):
        status, out, err = kit.run("-m", "importers", "bank", "pacific", written(files.NOT_A_BANK_FILE))
        self.assertEqual((status, out), (1, ""))
        self.assertTrue(err.startswith("error") and len(err.rstrip("\n").split("\n")) == 1, err)


if __name__ == "__main__":
    unittest.main()
