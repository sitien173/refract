"""Load settings from a TOML file."""

import json
import tomllib

REDACTED = "***"
FORMATS = ("json", "env")


def load_settings(path):
    """Return the settings in the TOML file at `path` as a dict."""
    with open(path, "rb") as handle:
        return tomllib.load(handle)


def get_setting(settings, dotted_key, default=None):
    """Return the value at `dotted_key`, such as `database.host`, or `default`."""
    value = settings
    for part in dotted_key.split("."):
        if not isinstance(value, dict) or part not in value:
            return default
        value = value[part]
    return value


def _flatten(table, prefix=""):
    for name, value in table.items():
        key = f"{prefix}{name}"
        if isinstance(value, dict):
            yield from _flatten(value, f"{key}.")
        else:
            yield key, value


def _env_value(value):
    if isinstance(value, bool):
        return "true" if value else "false"
    text = value if isinstance(value, str) else str(value)
    if isinstance(value, str) and any(char in text for char in ' #"\\'):
        escaped = text.replace("\\", "\\\\").replace('"', '\\"')
        return f'"{escaped}"'
    return text


def export_settings(settings, fmt, redact=()):
    """Return the settings as a `json` or `env` string. Redacted keys show `***`."""
    if fmt not in FORMATS:
        raise ValueError(f"unsupported format: {fmt}")
    flat = {
        key: REDACTED if key in redact else value
        for key, value in _flatten({k: v for k, v in settings.items() if k != "export"})
    }
    if fmt == "env":
        lines = {key.upper().replace(".", "_"): _env_value(value) for key, value in flat.items()}
        return "".join(f"{name}={lines[name]}\n" for name in sorted(lines))
    nested = {}
    for key, value in flat.items():
        node = nested
        *parents, leaf = key.split(".")
        for part in parents:
            node = node.setdefault(part, {})
        node[leaf] = value
    return json.dumps(nested, indent=2, sort_keys=True) + "\n"
