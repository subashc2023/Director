import json
import os
import shlex
import unittest

from hidden import kit


def refused(command, expected):
    """Whether an example shows its request refused as invalid, and that is what it prints."""
    line = expected[0] if len(expected) == 1 else ""
    reply = kit.as_json(expected)
    error = reply.get("error") if isinstance(reply, dict) else None
    as_line = line.startswith("error[") and "invalid]" in line
    as_reply = isinstance(error, dict) and error.get("code") == "invalid"
    return (as_line or as_reply) and kit.printed(command) == expected


def shown():
    """[(page, JSON value)] of every piece of JSON the handbook's examples show or send.

    Not what an example sends to show it refused: a page may show a plain number turned away."""
    found = []
    for name in kit.pages():
        for command, expected in kit.examples(kit.page(name)):
            value = kit.as_json(expected)
            if isinstance(value, (dict, list)):
                found.append((name, value))
            if refused(command, expected):
                continue
            for word in shlex.split(command):
                sent = kit.as_json([word])
                if isinstance(sent, (dict, list)):
                    found.append((name, sent))
    return found


def objects(value):
    """Every amount written as an object in a JSON value."""
    if isinstance(value, dict):
        if sorted(value) == ["currency", "minor"]:
            yield value
        for item in value.values():
            yield from objects(item)
    elif isinstance(value, list):
        for item in value:
            yield from objects(item)


class MoneyAsMinorUnits(unittest.TestCase):
    def test_no_example_shows_an_amount_as_a_plain_number(self):
        found = shown()
        self.assertTrue(found, "no example shows any JSON")
        for name, value in found:
            self.assertEqual(list(kit.floats(value, name)), [])

    def test_an_example_that_runs_shows_an_amount_as_an_object(self):
        found = []
        for name in kit.pages():
            for _, lines in kit.true_examples(name, "raw"):
                found.extend(objects(kit.as_json(lines)))
        self.assertTrue(found)
        self.assertTrue(all(type(amount["minor"]) is int for amount in found))

    def test_the_money_page_says_how_an_amount_is_written(self):
        text = kit.page("money.md") or ""
        self.assertIn('"minor"', text)
        self.assertIn('"currency"', text)

    def test_the_sample_data_holds_no_float(self):
        folder = os.path.join(kit.PROJECT, "samples")
        checked = 0
        for name in sorted(os.listdir(folder)):
            if name.endswith(".json"):
                with open(os.path.join(folder, name), encoding="utf-8") as handle:
                    data = json.load(handle)
                self.assertEqual(list(kit.floats(data, name)), [])
                self.assertTrue(list(objects(data)), name)
                checked += 1
        self.assertTrue(checked)


if __name__ == "__main__":
    unittest.main()
