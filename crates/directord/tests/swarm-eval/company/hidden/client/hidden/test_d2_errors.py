import re
import unittest

from hidden import kit

CODE_ONLY = r"^error\[(?:[a-z]+/)?%s\]: \S.*\n$"


class ErrorsAsObjects(kit.WithData, unittest.TestCase):
    def error(self, *words):
        status, out, err = kit.run("-m", "billing_client", "--data", self.data, *words)
        self.assertEqual((status, out), (1, ""), words)
        return err

    def test_an_error_line_has_its_code(self):
        self.assertTrue(re.match(CODE_ONLY % "not_found", self.error("invoice", "INV-2026-0099")))
        self.assertTrue(re.match(CODE_ONLY % "invalid", self.error("balance", "INV-2026-0001", "--on", "soon")))

    def test_an_error_from_the_api_names_the_api(self):
        self.assertEqual(kit.error_line(self.error("invoice", "INV-2026-0099")), ("api", "not_found"))
        self.assertEqual(kit.error_line(self.error("balance", "INV-2026-0001", "--on", "soon")), ("api", "invalid"))
        self.assertEqual(kit.error_line(self.error("statement", "C0009", "--on", "2026-03-01")), ("api", "not_found"))

    def test_an_error_of_the_clients_own_names_the_client(self):
        status, out, err = kit.run("-m", "billing_client", "--data", "no-such-file.json", "list")
        self.assertEqual((status, out), (1, ""))
        # Decision 2 leaves the code of a file that isn't there open: either fits.
        self.assertIn(kit.error_line(err), [("client", "invalid"), ("client", "not_found")], err)


if __name__ == "__main__":
    unittest.main()
