"""Load settings from a TOML file."""

import tomllib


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
