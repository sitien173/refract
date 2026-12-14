import os
import tempfile
import unittest

from settings_tool.config import export_settings, get_setting, load_settings


class ConfigTest(unittest.TestCase):
    def setUp(self):
        handle = tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False)
        handle.write('[a]\nb = 1\n[c]\nd = "x"\n')
        handle.close()
        self.path = handle.name
        self.addCleanup(os.unlink, self.path)

    def test_load_settings(self):
        self.assertEqual(load_settings(self.path), {"a": {"b": 1}, "c": {"d": "x"}})

    def test_get_setting_found(self):
        self.assertEqual(get_setting(load_settings(self.path), "c.d"), "x")

    def test_get_setting_missing_returns_default(self):
        self.assertEqual(get_setting(load_settings(self.path), "c.z", "none"), "none")


class ExportSettingsTest(unittest.TestCase):
    SETTINGS = {
        "a": {"b": 1, "flag": True, "name": "x y"},
        "export": {"default_format": "env"},
    }

    def test_json_is_sorted_and_skips_the_export_table(self):
        text = export_settings(self.SETTINGS, "json")
        self.assertEqual(
            text,
            '{\n  "a": {\n    "b": 1,\n    "flag": true,\n    "name": "x y"\n  }\n}\n',
        )

    def test_env_lines_are_sorted_and_quoted(self):
        self.assertEqual(
            export_settings(self.SETTINGS, "env"), 'A_B=1\nA_FLAG=true\nA_NAME="x y"\n'
        )

    def test_redacted_keys_show_stars(self):
        text = export_settings(self.SETTINGS, "env", redact=["a.b"])
        self.assertIn("A_B=***\n", text)

    def test_unsupported_format_raises_value_error(self):
        with self.assertRaises(ValueError) as ctx:
            export_settings(self.SETTINGS, "xml")
        self.assertEqual(str(ctx.exception), "unsupported format: xml")


if __name__ == "__main__":
    unittest.main()
