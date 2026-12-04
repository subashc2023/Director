import unittest

from hidden import fees, kit, rules


class TheFreeDays(unittest.TestCase):
    def test_the_page_names_the_days(self):
        self.assertTrue(kit.names(kit.page(fees.PAGE), rules.GRACE_DAYS))

    def test_an_example_inside_the_free_days(self):
        free = [e for e in fees.examples() if 1 <= e["days"] <= rules.GRACE_DAYS and e["open"] > 0]
        self.assertTrue(free, "no example that runs is inside the free days")
        self.assertEqual([e["fee"] for e in free], [0] * len(free))


if __name__ == "__main__":
    unittest.main()
