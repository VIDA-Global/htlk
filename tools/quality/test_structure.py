import unittest
from structure import analyze, violations


class StructuralLimits(unittest.TestCase):
    def test_all_functions_are_checked_at_the_boundary(self):
        def measure(size, arguments):
            params = ", ".join(f"x{i}: i32" for i in range(arguments))
            body = "".join(f"work({i});\n" for i in range(size))
            source = f"fn existing({params}) {{\n{body}}}"
            return list(violations(analyze([("src/lib.rs", source.encode())])[0]))
        self.assertFalse(measure(60, 6))
        self.assertIn("lines 61 > 60", measure(61, 6)[0])
        self.assertIn("arguments 7 > 6", measure(60, 7)[0])

    def test_invalid_and_missing_sources_fail(self):
        for data in [[], [("bad.rs", b"fn (")]]:
            with self.assertRaises(ValueError):
                analyze(data)
