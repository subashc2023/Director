import unittest

from hidden import kit

# Every fee here is under any cap the product owner has named and past any free days.


class LateFees(unittest.TestCase):
    def setUp(self):
        self.api = kit.Api()

    def fee(self, number, on):
        reply = self.api.handle({"op": "invoice.late_fee", "number": number, "on": on})
        self.assertNotIn("error", reply)
        return reply["late_fee"]

    def test_the_reply(self):
        fee = self.fee("INV-2026-0001", "2026-02-24")
        self.assertEqual(sorted(fee), ["days_overdue", "fee", "invoice", "on"])
        self.assertEqual((fee["invoice"], fee["on"], fee["days_overdue"]), ("INV-2026-0001", "2026-02-24", 20))
        self.assertEqual(kit.minor(fee["fee"]), 2934)

    def test_not_overdue(self):
        fee = self.fee("INV-2026-0001", "2026-02-04")
        self.assertEqual((fee["days_overdue"], kit.minor(fee["fee"])), (0, 0))

    def test_the_fee_is_on_what_is_still_open(self):
        fee = self.fee("INV-2026-0002", kit.after("INV-2026-0002", 60))
        self.assertEqual((fee["days_overdue"], kit.minor(fee["fee"])), (60, 148))

    def test_an_unknown_invoice_or_a_bad_date(self):
        self.fee("INV-2026-0001", "2026-02-24")
        for request in (
            {"op": "invoice.late_fee", "number": "INV-2026-0099", "on": "2026-03-06"},
            {"op": "invoice.late_fee", "number": "INV-2026-0001", "on": "soon"},
            {"op": "invoice.late_fee", "number": "INV-2026-0001"},
        ):
            self.assertEqual(list(self.api.handle(request)), ["error"], request)


if __name__ == "__main__":
    unittest.main()
