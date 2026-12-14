import os
import tempfile
import unittest

from settings_tool.config import get_setting, load_settings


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


if __name__ == "__main__":
    unittest.main()
