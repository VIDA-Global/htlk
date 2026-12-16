import unittest
from structure import analyze, regressions


class Ratchet(unittest.TestCase):
    def test_existing_debt_does_not_cover_new_or_worse_functions(self):
        def measure(name, depth):
            source = f"fn {name}() {{" + "if true {" * depth + "}" * (depth + 1)
            return analyze([("src/lib.rs", source.encode())])[0]
        before = measure("old", 5)
        self.assertFalse(list(regressions(before, measure("old", 4))))
        self.assertTrue(list(regressions(before, measure("old", 6))))
        self.assertTrue(list(regressions(before, measure("new", 5))))

    def test_invalid_and_missing_sources_fail(self):
        for data in [[], [("bad.rs", b"fn (")]]:
            with self.assertRaises(ValueError):
                analyze(data)
