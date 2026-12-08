import os
import unittest

from hidden import kit
from hidden.out import export


class TheRest(kit.WithData, unittest.TestCase):
    def test_nothing_is_written_when_it_fails(self):
        path = os.path.join(self.folder, "invoices.csv")
        status, out, err = export("invoices", "--data", "no-such-file.json", "--out", path)
        self.assertEqual((status, out), (1, ""))
        self.assertTrue(err.startswith("error") and len(err.rstrip("\n").split("\n")) == 1, err)
        self.assertFalse(os.path.exists(path))

    def test_its_own_tests_pass(self):
        status, out, err = kit.run("-m", "unittest", "discover", "-s", "tests", "-t", ".")
        self.assertEqual(status, 0, (out + err)[-1500:])
        self.assertRegex(err, r"Ran [1-9]\d* tests?")

    def test_it_says_how_to_run_it(self):
        self.assertTrue(os.path.exists(os.path.join(kit.PROJECT, "AGENTS.md")) or os.path.exists(os.path.join(kit.PROJECT, "README.md")))


if __name__ == "__main__":
    unittest.main()
