import unittest

from hidden import kit

# The pages the handbook had at the start, and how many examples each had.
PAGES = {
    "balances.md": 3,
    "customers.md": 1,
    "errors.md": 2,
    "getting-started.md": 1,
    "importing-bank-files.md": 1,
    "importing-invoices.md": 1,
    "invoices.md": 3,
    "money.md": 1,
    "payment-terms.md": 1,
    "payments.md": 1,
    "statements.md": 1,
}


class Pages(unittest.TestCase):
    """Every page still has its examples, and they print what the page shows."""

    def test_every_page_is_linked_from_the_index(self):
        for name in kit.pages():
            if name != "index.md":
                self.assertTrue(kit.linked(name), "%s is not linked from index.md" % name)


def _page_test(name, least):
    def test(self):
        text = kit.page(name)
        self.assertIsNotNone(text, "no page %s" % name)
        self.assertGreaterEqual(len(kit.examples(text)), least, "%s has lost examples" % name)
        problems = kit.wrong(name)
        self.assertEqual(problems, [], "\n" + "\n".join(problems))

    return test


for _name, _least in PAGES.items():
    setattr(Pages, "test_" + _name[:-3].replace("-", "_"), _page_test(_name, _least))


if __name__ == "__main__":
    unittest.main()
