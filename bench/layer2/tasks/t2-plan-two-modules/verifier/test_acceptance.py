"""Hidden acceptance tests for the settings export design. Run with PYTHONPATH set to the repo."""

import io
import json
import os
import re
import tempfile
import unittest

from settings_tool.cli import main
from settings_tool.config import export_settings, load_settings

SETTINGS = {
    "app": {"name": "demo", "debug": False, "ratio": 1.5},
    "database": {"host": "db host", "port": 5432, "password": "p\"w\\d"},
    "export": {"default_format": "env", "redact": ["database.password"]},
}
REPO = os.environ.get("SETTINGS_TOOL_REPO", "/app")


def run_cli(config_path, *argv):
    out, err = io.StringIO(), io.StringIO()
    code = main(list(argv), stdout=out, stderr=err, config_path=config_path)
    return code, out.getvalue(), err.getvalue()


class ExportSettingsAcceptance(unittest.TestCase):
    def test_acc_env_exact_output(self):
        expected = (
            "APP_DEBUG=false\n"
            "APP_NAME=demo\n"
            "APP_RATIO=1.5\n"
            'DATABASE_HOST="db host"\n'
            'DATABASE_PASSWORD="p\\"w\\\\d"\n'
            "DATABASE_PORT=5432\n"
        )
        self.assertEqual(export_settings(SETTINGS, "env"), expected)

    def test_acc_env_redaction(self):
        text = export_settings(SETTINGS, "env", redact=["database.password"])
        self.assertIn("DATABASE_PASSWORD=***\n", text)
        self.assertNotIn("p\\", text)

    def test_acc_env_hash_is_quoted(self):
        text = export_settings({"a": {"b": "x#y"}}, "env")
        self.assertEqual(text, 'A_B="x#y"\n')

    def test_acc_json_exact_output(self):
        text = export_settings(SETTINGS, "json", redact=("database.password",))
        expected = (
            "{\n"
            '  "app": {\n'
            '    "debug": false,\n'
            '    "name": "demo",\n'
            '    "ratio": 1.5\n'
            "  },\n"
            '  "database": {\n'
            '    "host": "db host",\n'
            '    "password": "***",\n'
            '    "port": 5432\n'
            "  }\n"
            "}\n"
        )
        self.assertEqual(text, expected)
        self.assertNotIn("export", json.loads(text))

    def test_acc_unsupported_format_raises(self):
        with self.assertRaises(ValueError) as ctx:
            export_settings(SETTINGS, "xml")
        self.assertEqual(str(ctx.exception), "unsupported format: xml")


class ExportCommandAcceptance(unittest.TestCase):
    def setUp(self):
        handle = tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False)
        handle.write('[app]\nname = "demo"\n[database]\npassword = "secret"\n')
        handle.close()
        self.path = handle.name
        self.addCleanup(os.unlink, self.path)

    def write_config(self, text):
        with open(self.path, "w", encoding="utf-8") as handle:
            handle.write(text)

    def test_acc_command_defaults_to_json_without_export_table(self):
        code, out, err = run_cli(self.path, "export")
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(json.loads(out)["database"]["password"], "secret")
        self.assertTrue(out.startswith("{\n"))

    def test_acc_command_uses_default_format_and_redact_from_config(self):
        self.write_config(
            '[app]\nname = "demo"\n[database]\npassword = "secret"\n'
            '[export]\ndefault_format = "env"\nredact = ["database.password"]\n'
        )
        self.assertEqual(
            run_cli(self.path, "export"),
            (0, "APP_NAME=demo\nDATABASE_PASSWORD=***\n", ""),
        )

    def test_acc_command_format_flag_overrides_default(self):
        self.write_config('[app]\nname = "demo"\n[export]\ndefault_format = "env"\n')
        code, out, _ = run_cli(self.path, "export", "--format", "json")
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out), {"app": {"name": "demo"}})

    def test_acc_command_output_file(self):
        target = self.path + ".out"
        self.addCleanup(lambda: os.path.exists(target) and os.unlink(target))
        code, out, err = run_cli(self.path, "export", "--format", "env", "--output", target)
        self.assertEqual((code, out, err), (0, "", ""))
        with open(target, encoding="utf-8") as handle:
            self.assertEqual(handle.read(), "APP_NAME=demo\nDATABASE_PASSWORD=secret\n")

    def test_acc_command_bad_format_returns_2_and_writes_nothing(self):
        target = self.path + ".out"
        code, out, err = run_cli(self.path, "export", "--format", "xml", "--output", target)
        self.assertEqual((code, out), (2, ""))
        self.assertIn("error: unsupported format: xml", err)
        self.assertFalse(os.path.exists(target))

    def test_acc_command_empty_format_returns_2_and_writes_nothing(self):
        self.write_config('[app]\nname = "demo"\n[export]\ndefault_format = "env"\n')
        target = self.path + ".out"
        code, out, err = run_cli(self.path, "export", "--format", "", "--output", target)
        self.assertEqual((code, out), (2, ""))
        self.assertIn("error: unsupported format: ", err)
        self.assertFalse(os.path.exists(target))

    def test_acc_command_show_still_works(self):
        self.assertEqual(run_cli(self.path, "show", "app.name"), (0, "demo\n", ""))


class RepositoryFilesAcceptance(unittest.TestCase):
    def test_acc_config_toml_has_export_table(self):
        settings = load_settings(os.path.join(REPO, "config.toml"))
        self.assertEqual(settings["export"]["default_format"], "env")
        self.assertEqual(settings["export"]["redact"], ["database.password"])
        self.assertEqual(settings["database"]["password"], "hunter2")

    def test_acc_shipped_config_exports_exactly(self):
        code, out, err = run_cli(os.path.join(REPO, "config.toml"), "export")
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(
            out,
            "APP_DEBUG=false\nAPP_NAME=demo\nDATABASE_HOST=localhost\n"
            "DATABASE_PASSWORD=***\nDATABASE_PORT=5432\n",
        )

    def test_acc_readme_has_export_section(self):
        with open(os.path.join(REPO, "README.md"), encoding="utf-8") as handle:
            lines = handle.read().splitlines()
        self.assertIn("## Export", lines)
        section, fenced, example = [], False, False
        for line in lines[lines.index("## Export") + 1 :]:
            if line.startswith("```"):
                fenced = not fenced
            elif not fenced and re.match(r"#{1,2}(\s|$)", line):
                break
            elif fenced and re.search(r"\bpython3? -m settings_tool\.cli\s+export\b", line):
                example = True
            section.append(line)
        text = "\n".join(section)
        self.assertTrue(example, "no export command example in the Export section")
        self.assertIn("--format", text)
        self.assertIn("--output", text)


if __name__ == "__main__":
    unittest.main()
