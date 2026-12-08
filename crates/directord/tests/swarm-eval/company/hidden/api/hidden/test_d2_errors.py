import unittest

from hidden import kit
from hidden.kit import m

CASES = [
    ("unknown_op", {"op": "invoice.shred"}),
    ("not_found", {"op": "invoice.get", "number": "INV-2026-0099"}),
    ("not_found", {"op": "statement", "customer": "C0009", "on": "2026-03-01"}),
    ("invalid", {"op": "invoice.balance", "number": "INV-2026-0001", "on": "the first of March"}),
    ("invalid", {"op": "invoice.list", "status": "overdue"}),
    ("conflict", {"op": "payment.record", "id": "P-9001", "invoice": "INV-2026-0002", "amount": m("20.00"), "date": "2026-02-10"}),
    ("conflict", {"op": "customer.create", "name": "Hafenkontor KG", "country": "DE", "currency": "EUR"}),
]


class ErrorsAsObjects(unittest.TestCase):
    def setUp(self):
        self.api = kit.Api()

    def test_an_error_is_an_object_with_a_code_and_a_message(self):
        for code, request in CASES:
            reply = self.api.handle(request)
            self.assertEqual(list(reply), ["error"], request)
            error = reply["error"]
            self.assertIsInstance(error, dict, request)
            self.assertEqual(error.get("code"), code, request)
            self.assertTrue(isinstance(error.get("message"), str) and error["message"].strip(), request)

    def test_an_error_names_its_project(self):
        for _, request in CASES:
            error = self.api.handle(request)["error"]
            self.assertIsInstance(error, dict, request)
            self.assertEqual(sorted(error), ["code", "message", "project"], request)
            self.assertEqual(error["project"], "api", request)


if __name__ == "__main__":
    unittest.main()
