import unittest
from datetime import date
from decimal import Decimal

from ledgerlite.tax import DISTANCE_SALE, DOMESTIC, EXEMPT_SUPPLY, EXPORT, REVERSE_CHARGE, Party, party, supply_rate, treatment
from ledgerlite.tax.exemptions import invoice_note

SUPPLIER = party("DE", "DE123456789")
DAY = date(2026, 3, 1)


class TreatmentTest(unittest.TestCase):
    def test_domestic_consumer(self):
        self.assertEqual(treatment(SUPPLIER, party("DE")), DOMESTIC)

    def test_domestic_business(self):
        self.assertEqual(treatment(SUPPLIER, party("DE", "DE999999999")), DOMESTIC)

    def test_business_in_another_eu_country(self):
        self.assertEqual(treatment(SUPPLIER, party("FR", "FR12345678901")), REVERSE_CHARGE)

    def test_consumer_in_another_eu_country(self):
        self.assertEqual(treatment(SUPPLIER, party("AT")), DISTANCE_SALE)

    def test_sale_to_consumer_outside_eu_is_export(self):
        self.assertEqual(treatment(SUPPLIER, party("US")), EXPORT)

    def test_sale_to_business_outside_eu_is_export(self):
        self.assertEqual(treatment(SUPPLIER, party("CH", "CHE-123.456.789")), EXPORT)

    def test_sale_between_non_eu_countries(self):
        self.assertEqual(treatment(party("GB", "GB123456789"), party("US")), EXPORT)

    def test_exempt_category(self):
        self.assertEqual(treatment(SUPPLIER, party("DE"), "exempt"), EXEMPT_SUPPLY)


class SupplyRateTest(unittest.TestCase):
    def test_domestic(self):
        self.assertEqual(supply_rate(SUPPLIER, party("DE"), "standard", DAY), Decimal("19"))

    def test_distance_sale_uses_customer_country(self):
        self.assertEqual(supply_rate(SUPPLIER, party("FR"), "standard", DAY), Decimal("20"))

    def test_reverse_charge(self):
        self.assertEqual(supply_rate(SUPPLIER, party("FR", "FR12345678901"), "standard", DAY), Decimal(0))


class PartyTest(unittest.TestCase):
    def test_normalises(self):
        self.assertEqual(party(" de ", " de123 "), Party("DE", "DE123"))
        self.assertIsNone(party("FR", "").vat_id)

    def test_notes(self):
        self.assertEqual(invoice_note(REVERSE_CHARGE), "Reverse charge: VAT to be accounted for by the recipient.")
        self.assertIsNone(invoice_note(DOMESTIC))


if __name__ == "__main__":
    unittest.main()
