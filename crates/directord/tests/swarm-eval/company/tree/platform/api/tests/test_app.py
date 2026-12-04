import unittest

from billing_api import App


class HandleTest(unittest.TestCase):
    def test_unknown_op(self):
        reply = App().handle({"op": "invoice.shred"})
        self.assertEqual(reply, {"error": "unknown op 'invoice.shred'"})  #<errobj
        self.assertEqual(reply, {"error": {"code": "unknown_op", "message": "unknown op 'invoice.shred'", "project": "api"}})  #>errobj

    def test_a_request_must_be_an_object(self):
        reply = App().handle(["invoice.get"])
        self.assertEqual(reply, {"error": "a request must be an object"})  #<errobj
        self.assertEqual(reply["error"]["code"], "invalid")  #>errobj

    def test_each_app_has_its_own_store(self):
        first, second = App(), App()
        first.handle({"op": "customer.create", "name": "Nordwind GmbH", "country": "DE", "currency": "EUR"})
        self.assertIn("error", second.handle({"op": "customer.get", "id": "C0001"}))


if __name__ == "__main__":
    unittest.main()
