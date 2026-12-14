# settings_tool

A small tool that reads `config.toml` and prints settings.

```bash
python3 -m settings_tool.cli show
python3 -m settings_tool.cli show database.host
```

Run the tests with `python3 -m unittest discover -s tests -t .`.

## Export

```bash
python3 -m settings_tool.cli export
python3 -m settings_tool.cli export --format json --output settings.json
```

- `--format`: `json` or `env`. The default is `export.default_format` in `config.toml`.
- `--output`: write to a file instead of stdout.
