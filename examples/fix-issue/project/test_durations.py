import unittest

from durations import format_seconds, parse


class Parse(unittest.TestCase):
    def test_one_unit(self):
        self.assertEqual(parse("45s"), 45)
        self.assertEqual(parse("2d"), 172800)

    def test_several_units(self):
        self.assertEqual(parse("1h30m"), 5400)
        self.assertEqual(parse("1d2h3m4s"), 93784)

    def test_spaces_between_units(self):
        self.assertEqual(parse("1h 30m"), 5400)
        self.assertEqual(parse(" 2m 5s "), 125)

    def test_decimals(self):
        self.assertEqual(parse("1.5h"), 5400)
        self.assertEqual(parse("0.5m"), 30)

    def test_upper_case(self):
        self.assertEqual(parse("2H"), 7200)

    def test_not_durations(self):
        for text in ["", "abc", "1x", "h1", "1h30", "1..5h"]:
            with self.assertRaises(ValueError, msg=text):
                parse(text)


class Format(unittest.TestCase):
    def test_round_trip(self):
        for seconds in [0, 45, 5400, 90061]:
            self.assertEqual(parse(format_seconds(seconds)), seconds)

    def test_shortest(self):
        self.assertEqual(format_seconds(5400), "1h30m")
        self.assertEqual(format_seconds(90061), "1d1h1m1s")


if __name__ == "__main__":
    unittest.main()
