# Design: settings export

Status: CONFIRMED

## Goal

Let a user export all settings in a machine-readable format.

## File set

Only these files change. Do not change any other file.

- `settings_tool/config.py`
- `settings_tool/cli.py`
- `config.toml`
- `README.md`
- `tests/test_config.py`
- `tests/test_cli.py`

New tests go in the two existing test files.

## Requirements

### R1. `export_settings` in `settings_tool/config.py`

`export_settings(settings, fmt, redact=())` returns the export as a string.

- `settings` is the dict from `load_settings`. `fmt` is `"json"` or `"env"`.
- The `export` table of `settings` is not part of the output.
- `redact` is a collection of dotted keys. Each redacted value is replaced by the string `***`.
- Format `json`: the settings as a nested object, keys sorted, indent 2, one trailing newline.
- Format `env`: one `NAME=value` line for each setting, sorted by `NAME`, one trailing newline.
  - `NAME` is the dotted key in upper case with each `.` replaced by `_`.
  - A bool is written as `true` or `false`. An int or float is written with `str`.
  - A string is written as is. If it holds a space, `#`, `"`, or `\`, it is wrapped in double quotes, and each `"` and `\` inside it gets a leading `\`.
- Any other `fmt` raises `ValueError` with the message `unsupported format: <fmt>`.

### R2. `export` command in `settings_tool/cli.py`

`export [--format FORMAT] [--output PATH]`

- With no `--format`, the format is `export.default_format` from the settings. If that key is absent, the format is `json`.
- The redact list is `export.redact` from the settings. If that key is absent, nothing is redacted.
- With no `--output`, the export goes to stdout. With `--output PATH`, the export goes to that file, stdout stays empty, and the exit code is 0.
- An unsupported format makes `main` return 2, write `error: unsupported format: <fmt>` to stderr, and write nothing to stdout or to the output file. `main` returns the code. It does not raise `SystemExit`.
- An empty `--format` value, as in `--format ""`, is an unsupported format. Only a missing `--format` option selects the default format.

### R3. `config.toml`

Add an `[export]` table with `default_format = "env"` and `redact = ["database.password"]`.

### R4. `README.md`

Add a `## Export` section that shows the `export` command and its two options.

## Acceptance

- All existing tests still pass.
- New tests cover R1 and R2.
