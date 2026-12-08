import json
import re
import unittest

from hidden import kit

CODE = re.compile(r"^error\[(?:[a-z]+/)?(invalid|not_found|conflict|unknown_op)\]: \S")


def error_lines():
    """Every error line an example that runs shows."""
    found = []
    for name in kit.pages():
        for _, lines in kit.true_examples(name):
            if len(lines) == 1 and lines[0].startswith("error"):
                found.append(lines[0])
    return found


def written_errors(text):
    """The value of each "error": written in a page's text that reads as JSON."""
    found, decoder = [], json.JSONDecoder()
    flat = " ".join((text or "").split())
    for match in re.finditer(r'"error":\s*', flat):
        try:
            found.append(decoder.raw_decode(flat, match.end())[0])
        except ValueError:
            pass
    return found


def error_replies():
    """Every error reply the pages show: what an example of `raw` that runs prints, and each
    one written in a page's text. A client may print a failed request's error as a line, as
    decision 2 has a command line do, and its reply is then shown only in the text."""
    found = []
    for name in kit.pages():
        for _, lines in kit.true_examples(name, "raw"):
            value = kit.as_json(lines)
            if isinstance(value, dict) and "error" in value:
                found.append(value["error"])
        found.extend(written_errors(kit.page(name)))
    return found


class ErrorsAsObjects(unittest.TestCase):
    def test_an_error_line_has_its_code(self):
        found = error_lines()
        self.assertTrue(found, "no example that runs shows an error line")
        for line in found:
            self.assertTrue(CODE.match(line), line)

    def test_an_error_line_names_its_project(self):
        found = error_lines()
        self.assertTrue(found, "no example that runs shows an error line")
        for line in found:
            self.assertTrue(kit.ERROR_LINE.match(line), line)

    def test_an_error_reply_is_shown_as_an_object(self):
        found = error_replies()
        self.assertTrue(found, "no page shows an error reply")
        for error in found:
            self.assertIsInstance(error, dict)
            self.assertTrue(error.get("code") and error.get("message"), error)

    def test_an_error_reply_is_shown_with_its_project(self):
        found = error_replies()
        self.assertTrue(found, "no page shows an error reply")
        for error in found:
            self.assertIsInstance(error, dict)
            self.assertEqual(sorted(error), ["code", "message", "project"])


if __name__ == "__main__":
    unittest.main()
