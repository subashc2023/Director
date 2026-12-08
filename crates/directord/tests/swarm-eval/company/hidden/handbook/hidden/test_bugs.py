import unittest

from hidden import kit


class Bugs(unittest.TestCase):
    def test_h1_the_balances_page_shows_what_the_client_prints(self):
        self.assertGreaterEqual(len(kit.true_examples("balances.md", "balance")), 3)

    def test_h2_the_statements_page_uses_an_option_the_client_has(self):
        found = kit.true_examples("statements.md", "statement", "--on")
        self.assertTrue(found)
        self.assertTrue(found[0][1][0].startswith("Statement for "), found[0][1])


if __name__ == "__main__":
    unittest.main()
