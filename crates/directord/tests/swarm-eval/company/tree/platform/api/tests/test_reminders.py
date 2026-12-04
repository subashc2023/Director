#only reminders
import unittest

from ledgerlite.invoices.reminders import REMINDER_DAYS

from tests.helpers import app_with_customer, invoice, money, pay


class RemindersTest(unittest.TestCase):
    def setUp(self):
        self.app, self.customer = app_with_customer()
        invoice(self.app, self.customer, "2026-01-15", terms="Due on receipt")  # INV-2026-0001
        invoice(self.app, self.customer, "2026-01-15", terms="Due on receipt")  # INV-2026-0002
        invoice(self.app, self.customer, "2026-03-01", terms="Due on receipt")  # INV-2026-0003

    def due(self, on):
        return self.app.handle({"op": "reminders.due", "on": on})["reminders"]

    def test_nothing_before_the_first_day(self):
        self.assertEqual(self.due("2026-01-%02d" % (15 + REMINDER_DAYS[0] - 1)), [])

    def test_highest_level_first_then_by_number(self):
        rows = self.due("2026-03-%02d" % (1 + REMINDER_DAYS[0]))
        self.assertEqual(
            [(row["invoice"], row["level"]) for row in rows],
            [("INV-2026-0001", 3), ("INV-2026-0002", 3), ("INV-2026-0003", 1)],
        )
        self.assertEqual(rows[2]["days_overdue"], REMINDER_DAYS[0])
        self.assertEqual(rows[2]["open"], money("119.00"))
        self.assertEqual(rows[2]["customer"], self.customer)
        self.assertIn("late_fee", rows[2])

    def test_paid_invoices_get_no_reminder(self):
        pay(self.app, "P1", "INV-2026-0001", "119.00", "2026-02-01")
        rows = self.due("2026-03-%02d" % (1 + REMINDER_DAYS[0]))
        self.assertEqual([row["invoice"] for row in rows], ["INV-2026-0002", "INV-2026-0003"])


if __name__ == "__main__":
    unittest.main()
