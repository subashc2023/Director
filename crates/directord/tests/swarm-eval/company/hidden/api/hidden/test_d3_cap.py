import unittest

from hidden import kit, rules


class TheCap(unittest.TestCase):
    def fee(self, number, on):
        reply = kit.Api().handle({"op": "invoice.late_fee", "number": number, "on": on})
        return kit.minor(reply["late_fee"]["fee"])

    def test_a_share_of_the_gross(self):
        expected = rules.cents(rules.CAP_SHARE * 5950)
        self.assertEqual(rules.late_fee(595000, 595000, 330, 2026), expected)
        self.assertEqual(self.fee("INV-2026-0001", "2026-12-31"), expected)

    def test_never_under_its_floor(self):
        expected = rules.cents(rules.CAP_FLOOR)
        on = "2027-12-31"
        self.assertEqual(rules.late_fee(11900, 10000, kit.days_on("INV-2026-0002", on), 2026), expected)
        self.assertEqual(self.fee("INV-2026-0002", on), expected)


if __name__ == "__main__":
    unittest.main()
