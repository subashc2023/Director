import re
import unittest

from hidden import kit
from hidden.out import export


class ErrorsAsObjects(kit.WithData, unittest.TestCase):
    def error(self, *words):
        status, out, err = export(*words)
        self.assertEqual((status, out), (1, ""), words)
        return err

    # Decision 2 leaves the code of a data file that isn't there open: invalid or not_found.

    def test_an_error_line_has_its_code(self):
        err = self.error("invoices", "--data", "no-such-file.json", "--out", "-")
        self.assertTrue(re.match(r"^error\[(?:[a-z]+/)?(?:invalid|not_found)\]: \S.*\n$", err), err)

    def test_an_error_of_its_own_names_a_project(self):
        err = self.error("invoices", "--data", "no-such-file.json", "--out", "-")
        whose = [(project, code) for project in ("exporter", "client") for code in ("invalid", "not_found")]
        self.assertIn(kit.error_line(err), whose, err)

    def test_a_date_the_api_refuses_names_who_refused_it(self):
        # The api refuses this date, and an error passed on keeps the api's name. An exporter may
        # check the date itself first: an error in words of its own is then its own. In the
        # api's very words it may be either, and both are taken.
        err = self.error("reminders", "--data", self.data, "--on", "soon", "--out", "-")
        refused = kit.Api().handle({"op": "reminders.due", "on": "soon"})["error"]
        said = refused["message"] if isinstance(refused, dict) else refused
        whose = ["api", "exporter"] if said in err else ["exporter"]
        self.assertIn(kit.error_line(err), [(project, "invalid") for project in whose], err)


if __name__ == "__main__":
    unittest.main()
