import unittest

from hidden import fees, kit


class TheLateFeesPage(unittest.TestCase):
    def test_the_page_is_there_and_linked(self):
        self.assertIsNotNone(kit.page(fees.PAGE))
        self.assertTrue(kit.linked(fees.PAGE))

    def test_its_examples_print_what_it_shows(self):
        self.assertTrue(kit.examples(kit.page(fees.PAGE)))
        problems = kit.wrong(fees.PAGE)
        self.assertEqual(problems, [], "\n" + "\n".join(problems))

    def test_an_example_of_a_fee(self):
        self.assertTrue([example for example in fees.examples() if example["fee"] > 0])


if __name__ == "__main__":
    unittest.main()
