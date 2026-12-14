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


if __name__ == "__main__":
    unittest.main()
