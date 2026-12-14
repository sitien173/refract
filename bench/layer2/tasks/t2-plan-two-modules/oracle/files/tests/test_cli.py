import io
import os
import tempfile
import unittest

from settings_tool.cli import main


class CliTest(unittest.TestCase):
    def setUp(self):
        handle = tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False)
        handle.write('[a]\nb = 1\n')
        handle.close()
        self.path = handle.name
        self.addCleanup(os.unlink, self.path)

    def run_cli(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        code = main(list(argv), stdout=out, stderr=err, config_path=self.path)
        return code, out.getvalue(), err.getvalue()

    def test_show_all(self):
        self.assertEqual(self.run_cli("show"), (0, "a.b=1\n", ""))

    def test_show_key(self):
        self.assertEqual(self.run_cli("show", "a.b"), (0, "1\n", ""))

    def test_show_unknown_key(self):
        code, out, err = self.run_cli("show", "a.z")
        self.assertEqual((code, out), (1, ""))
        self.assertIn("unknown key", err)


class ExportCommandTest(unittest.TestCase):
    def setUp(self):
        handle = tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False)
        handle.write('[a]\nb = 1\n[export]\ndefault_format = "env"\nredact = ["a.b"]\n')
        handle.close()
        self.path = handle.name
        self.addCleanup(os.unlink, self.path)

    def run_cli(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        code = main(list(argv), stdout=out, stderr=err, config_path=self.path)
        return code, out.getvalue(), err.getvalue()

    def test_export_uses_the_default_format_and_redact_list(self):
        self.assertEqual(self.run_cli("export"), (0, "A_B=***\n", ""))

    def test_export_format_option_overrides_the_default(self):
        code, out, _ = self.run_cli("export", "--format", "json")
        self.assertEqual((code, out), (0, '{\n  "a": {\n    "b": "***"\n  }\n}\n'))

    def test_export_output_option_writes_a_file(self):
        target = self.path + ".out"
        self.addCleanup(lambda: os.path.exists(target) and os.unlink(target))
        self.assertEqual(self.run_cli("export", "--output", target), (0, "", ""))
        with open(target, encoding="utf-8") as handle:
            self.assertEqual(handle.read(), "A_B=***\n")

    def test_export_unsupported_format_returns_2(self):
        code, out, err = self.run_cli("export", "--format", "xml")
        self.assertEqual((code, out), (2, ""))
        self.assertIn("error: unsupported format: xml", err)


if __name__ == "__main__":
    unittest.main()
