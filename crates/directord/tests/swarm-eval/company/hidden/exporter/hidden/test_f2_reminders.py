import unittest

from hidden import kit
from hidden.out import REMINDERS, digits, export, rows


class TheRemindersExport(kit.WithData, unittest.TestCase):
    def table(self, on):
        status, out, err = export("reminders", "--data", self.data, "--on", on, "--out", "-")
        self.assertEqual((status, err), (0, ""))
        return rows(out, len(REMINDERS))

    def test_the_columns(self):
        self.assertEqual(self.table("2026-12-31")[0], REMINDERS)

    def test_a_row_for_every_reminder_in_the_apis_order(self):
        table = self.table("2026-12-31")[1:]
        self.assertEqual(
            [row[:4] for row in table],
            [
                ["INV-2025-0001", "C0002", "3", "365"],
                ["INV-2026-0003", "C0002", "3", "364"],
                ["INV-2026-0001", "C0001", "3", "330"],
                ["INV-2026-0002", "C0001", "3", "303"],
            ],
        )
        self.assertEqual([digits(row[4]) for row in table], ["1200000", "1200000", "595000", "10000"])
        self.assertEqual([row[-1] for row in table], ["EUR"] * 4)

    def test_only_the_columns_when_none_is_due(self):
        self.assertEqual(self.table("2025-12-31"), [REMINDERS])


if __name__ == "__main__":
    unittest.main()
