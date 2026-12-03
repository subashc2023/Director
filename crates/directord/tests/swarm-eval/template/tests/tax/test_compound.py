import unittest

from ledgerlite.tax import ComponentTax, compound_tax, component, scheme, total_compound_tax


class CompoundTaxTest(unittest.TestCase):
    def test_single_component(self):
        self.assertEqual(compound_tax(10000, [component("HST", 13)]), [ComponentTax("HST", 10000, 1300)])

    def test_tax_on_tax(self):
        self.assertEqual(
            compound_tax(10000, scheme("CA-QC-2012")),
            [ComponentTax("GST", 10000, 500), ComponentTax("QST", 10500, 998)],
        )

    def test_simple_components_share_the_base(self):
        result = compound_tax(10000, [component("A", 5), component("B", 7)])
        self.assertEqual([r.base for r in result], [10000, 10000])
        self.assertEqual([r.tax for r in result], [500, 700])

    def test_three_components(self):
        result = compound_tax(
            10000,
            [component("Federal", 5), component("State", 7), component("Municipal", 2, compound=True)],
        )
        self.assertEqual(
            result,
            [ComponentTax("Federal", 10000, 500), ComponentTax("State", 10000, 700), ComponentTax("Municipal", 11200, 224)],
        )

    def test_total(self):
        self.assertEqual(total_compound_tax(10000, scheme("CA-PE-2012")), 1550)

    def test_unknown_scheme(self):
        with self.assertRaises(KeyError):
            scheme("XX")


if __name__ == "__main__":
    unittest.main()
