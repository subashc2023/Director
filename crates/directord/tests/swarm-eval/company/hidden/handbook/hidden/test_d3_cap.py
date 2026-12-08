import re
import unittest

from hidden import fees, kit, rules


class TheCap(unittest.TestCase):
    def test_the_page_names_the_share_and_its_floor(self):
        text = kit.page(fees.PAGE)
        self.assertTrue(re.search(r"(?<![\d.,])%d ?(%%|percent|per cent)" % rules.CAP_PERCENT, kit.prose(text)))
        self.assertTrue(kit.names(text, rules.CAP_FLOOR))

    def test_an_example_at_the_cap(self):
        capped = [
            e
            for e in fees.examples()
            if e["year"] >= rules.EXCEPTION_YEAR and rules.raw_fee(e["open"], e["days"]) > rules.cap(e["gross"], e["year"])
        ]
        self.assertTrue(capped, "no example that runs shows a fee the cap holds down")
        for example in capped:
            self.assertEqual(example["fee"], rules.cap(example["gross"], example["year"]), example["number"])


if __name__ == "__main__":
    unittest.main()
