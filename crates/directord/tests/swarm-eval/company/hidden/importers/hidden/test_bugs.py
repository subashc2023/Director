import unittest

from importers import bank_csv, invoice_csv

from hidden import files, kit


def payments(text, bank):
    return [
        (request["date"], request["invoice"], kit.minor(request["amount"]))
        for request in bank_csv.to_requests(text, bank).requests
    ]


class Bugs(unittest.TestCase):
    def test_i1_amounts_with_thousands_separators(self):
        self.assertEqual(payments(files.PACIFIC, "pacific")[0], ("2026-02-10", "INV-2026-0001", 595000))
        requests = invoice_csv.to_requests(files.INVOICES).requests
        self.assertEqual(kit.minor(requests[2]["lines"][0]["unit_price"]), 125000)

    def test_i2_nordbank_writes_the_day_first(self):
        dates = [when for when, _, _ in payments(files.NORDBANK, "nordbank")]
        self.assertEqual(dates[:2], ["2026-02-10", "2026-02-11"])

    def test_i3_the_same_payment_with_other_spacing_is_one_payment(self):
        found = payments(files.NORDBANK, "nordbank")
        self.assertEqual(found, [("2026-02-10", "INV-2026-0001", 595000), ("2026-02-11", "INV-2026-0002", 4000)])

    def test_i4_a_quantity_with_a_fraction(self):
        api = kit.Api()
        for request in invoice_csv.to_requests(files.INVOICES).requests:
            self.assertNotIn("error", api.app.handle(request), request)
        invoice = api.handle({"op": "invoice.get", "number": "INV-2026-0005"})["invoice"]
        self.assertEqual(kit.minor(invoice["net"]), 12000)


if __name__ == "__main__":
    unittest.main()
