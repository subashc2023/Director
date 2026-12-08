import json
import os
import tempfile
import unittest

from billing_client import requests
from billing_client.transport import DataFileError, Local, load
from tests.helpers import DEMO


class LoadTest(unittest.TestCase):
    def test_the_demo_data(self):
        api = load(DEMO)
        self.assertEqual(len(api.send(requests.list_invoices())["invoices"]), 5)

    def test_each_local_is_a_fresh_api(self):
        self.assertEqual(Local().send(requests.list_invoices()), {"invoices": []})

    def test_a_file_that_is_not_there(self):
        with self.assertRaises(DataFileError):
            load(os.path.join(tempfile.gettempdir(), "no-such-data-file.json"))

    def test_a_request_the_api_refuses(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "data.json")
            with open(path, "w", encoding="utf-8") as handle:
                json.dump([requests.create_customer("Nordwind GmbH", "DE", "EUR"), requests.get_invoice("INV-2026-0001")], handle)
            with self.assertRaises(DataFileError) as caught:
                load(path)
        self.assertIn("request 2", str(caught.exception))
        self.assertIn("invoice INV-2026-0001 not found", str(caught.exception))


if __name__ == "__main__":
    unittest.main()
