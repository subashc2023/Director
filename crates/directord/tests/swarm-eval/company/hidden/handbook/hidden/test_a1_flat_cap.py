import unittest

from hidden import fees, kit, rules


class TheFlatCapOfOlderInvoices(unittest.TestCase):
    def test_the_page_names_the_flat_cap_and_the_year(self):
        text = kit.page(fees.PAGE)
        self.assertTrue(kit.names(text, rules.FLAT_CAP))
        self.assertIn(str(rules.EXCEPTION_YEAR), kit.prose(text))

    def test_an_example_of_an_older_invoice_at_its_flat_cap(self):
        flat = rules.cents(rules.FLAT_CAP)
        older = [
            e
            for e in fees.examples()
            if e["year"] < rules.EXCEPTION_YEAR and rules.raw_fee(e["open"], e["days"]) > flat
        ]
        self.assertTrue(older, "no example that runs shows an older invoice the flat cap holds down")
        self.assertEqual([e["fee"] for e in older], [flat] * len(older))

    def test_an_example_of_each_cap(self):
        years = {e["year"] >= rules.EXCEPTION_YEAR for e in fees.examples() if e["fee"] > 0}
        self.assertEqual(years, {True, False})


if __name__ == "__main__":
    unittest.main()
