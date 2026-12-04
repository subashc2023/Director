import unittest

from billing_api import App


def create(app, name="Nordwind GmbH", country="DE", currency="EUR"):
    return app.handle({"op": "customer.create", "name": name, "country": country, "currency": currency})


class CustomerTest(unittest.TestCase):
    def test_create_and_get(self):
        app = App()
        expected = {"id": "C0001", "name": "Nordwind GmbH", "country": "DE", "currency": "EUR"}
        self.assertEqual(create(app), {"customer": expected})
        self.assertEqual(app.handle({"op": "customer.get", "id": "C0001"}), {"customer": expected})

    def test_ids_count_up(self):
        app = App()
        create(app)
        self.assertEqual(create(app, "Alpenblick AG", "CH", "CHF")["customer"]["id"], "C0002")

    def test_a_country_without_tax_rates(self):
        reply = create(App(), country="ZZ")
        self.assertEqual(reply, {"error": "country ZZ has no tax rates"})  #<errobj
        self.assertEqual(reply["error"], {"code": "invalid", "message": "country ZZ has no tax rates", "project": "api"})  #>errobj

    def test_an_unknown_currency(self):
        reply = create(App(), currency="XQX")
        self.assertIn("currency XQX is not known", reply["error"])  #<errobj
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj

    def test_the_same_name_twice(self):
        app = App()
        create(app)
        reply = create(app)
        self.assertIn("already exists", reply["error"])  #<errobj
        self.assertEqual(reply["error"]["code"], "conflict")  #>errobj

    def test_a_missing_field(self):
        reply = App().handle({"op": "customer.create", "name": "Nordwind GmbH", "country": "DE"})
        self.assertEqual(reply, {"error": "currency is missing"})  #<errobj
        self.assertEqual(reply["error"], {"code": "invalid", "message": "currency is missing", "project": "api"})  #>errobj

    def test_get_an_unknown_customer(self):
        reply = App().handle({"op": "customer.get", "id": "C0009"})
        self.assertEqual(reply, {"error": "customer C0009 not found"})  #<errobj
        self.assertEqual(reply["error"], {"code": "not_found", "message": "customer C0009 not found", "project": "api"})  #>errobj


if __name__ == "__main__":
    unittest.main()
