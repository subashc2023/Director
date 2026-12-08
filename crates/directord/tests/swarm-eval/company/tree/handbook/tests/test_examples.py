"""One test per page: its examples print what the page shows."""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import check_examples  # noqa: E402


class Pages(unittest.TestCase):
    def test_every_page_is_in_the_index(self):
        with open(os.path.join(check_examples.HERE, "pages", "index.md"), encoding="utf-8") as handle:
            index = handle.read()
        for path in check_examples.pages():
            name = os.path.basename(path)
            if name != "index.md":
                self.assertIn("(%s)" % name, index, "%s is not linked from index.md" % name)


def _page_test(path):
    def test(self):
        problems = check_examples.check(path)
        self.assertEqual(problems, [], "\n" + "\n".join(problems))

    return test


for _path in check_examples.pages():
    _name = os.path.splitext(os.path.basename(_path))[0].replace("-", "_")
    setattr(Pages, "test_" + _name, _page_test(_path))


if __name__ == "__main__":
    unittest.main()
