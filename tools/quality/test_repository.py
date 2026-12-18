import unittest

from repository import LAYERS, architecture, check_exceptions, check_text


class RepositoryTests(unittest.TestCase):
    def test_runtime_cannot_import_compiler_even_as_renamed_optional_dependency(self):
        packages = {name: dict(name=name, dependencies=[]) for name in LAYERS}
        edge = dict(name="htlk-compiler", rename="compile", optional=True, kind=None)
        packages["htlk"]["dependencies"].append(edge)
        self.assertEqual(architecture(packages.values()), {("htlk", "htlk-compiler")})
        packages["htlk-runtime"]["dependencies"].append(edge)
        with self.assertRaisesRegex(ValueError, "htlk-runtime -> htlk-compiler"):
            architecture(packages.values())

    def test_invalid_files(self):
        check_text("example.json", '{"key": 1}\n')
        for text in ['{"key": 1, "key": 2}\n', "{}\r\n", "{} ", "{}\n\n", "{} \n", "\ufeff{}\n"]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                check_text("example.json", text)
        with self.assertRaisesRegex(ValueError, "conflict"):
            check_text("example.rs", "<<<<<<< HEAD\n")

    def test_exceptions_cannot_be_transferred_or_hidden_in_cfg(self):
        previous = b"#[allow(dead_code)] fn a() {}"
        check_exceptions(previous, b"\n" + previous)
        check_exceptions(b"", b'#[expect(dead_code, reason = "backend stub")] fn a() {}')
        check_exceptions(b"", b'const TEXT: &str = "#[ignore]";')
        for attr in [b"allow(dead_code)", b"cfg_attr(test, allow(dead_code))", b"ignore",
                     b'expect(warnings, reason = "broad")', b'expect(dead_code, reason = " ")']:
            with self.subTest(attr=attr), self.assertRaises(ValueError):
                check_exceptions(previous, b"#[" + attr + b"] fn b() {}")
