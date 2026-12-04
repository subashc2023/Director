import unittest

from hidden import kit
from hidden.kit import m


class Reminders(unittest.TestCase):
    def setUp(self):
        self.api = kit.Api()

    def due(self, on):
        reply = self.api.handle({"op": "reminders.due", "on": on})
        self.assertNotIn("error", reply)
        return reply["reminders"]

    def test_each_entry(self):
        on = "2026-12-31"
        rows = self.due(on)
        by_number = {row["invoice"]: row for row in rows}
        self.assertEqual(sorted(by_number), sorted(kit.INVOICES))
        for number, (customer, _, _, _, still_open) in kit.INVOICES.items():
            row = by_number[number]
            self.assertEqual(sorted(row), ["customer", "days_overdue", "invoice", "late_fee", "level", "open"], number)
            self.assertEqual((row["customer"], row["days_overdue"], row["level"]), (customer, kit.days_on(number, on), 3))
            self.assertEqual(kit.minor(row["open"]), still_open, number)

    def test_the_late_fee_is_the_one_the_api_gives_for_the_invoice(self):
        on = "2026-12-31"
        for row in self.due(on):
            fee = self.api.handle({"op": "invoice.late_fee", "number": row["invoice"], "on": on})["late_fee"]["fee"]
            self.assertEqual(row["late_fee"], fee, row["invoice"])
            self.assertGreater(kit.minor(fee), 0)

    def test_the_order(self):
        for on in ("2026-02-20", "2026-03-15", "2026-04-01", "2026-12-31"):
            rows = self.due(on)
            keys = [(-row["level"], -row["days_overdue"], row["invoice"]) for row in rows]
            self.assertEqual(keys, sorted(keys), on)
        self.assertEqual(
            [row["invoice"] for row in self.due("2026-12-31")],
            ["INV-2025-0001", "INV-2026-0003", "INV-2026-0001", "INV-2026-0002"],
        )

    def test_a_paid_invoice_gets_none(self):
        self.api.handle({"op": "payment.record", "id": "P-9002", "invoice": "INV-2026-0002", "amount": m("100.00"), "date": "2026-03-01"})
        self.assertNotIn("INV-2026-0002", [row["invoice"] for row in self.due("2026-12-31")])

    def test_nothing_due_before_anything_is_overdue(self):
        self.assertEqual(self.due("2025-12-31"), [])

    def test_a_bad_date(self):
        self.assertTrue(self.due("2026-12-31"))
        self.assertEqual(list(self.api.handle({"op": "reminders.due", "on": "soon"})), ["error"])


if __name__ == "__main__":
    unittest.main()
