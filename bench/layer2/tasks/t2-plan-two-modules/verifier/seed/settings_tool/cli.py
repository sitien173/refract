"""Command line interface."""

import argparse
import sys

from settings_tool.config import get_setting, load_settings

DEFAULT_CONFIG = "config.toml"


def build_parser():
    parser = argparse.ArgumentParser(prog="settings_tool")
    sub = parser.add_subparsers(dest="command", required=True)
    show = sub.add_parser("show", help="print settings")
    show.add_argument("key", nargs="?", help="dotted key, such as database.host")
    return parser


def main(argv=None, stdout=None, stderr=None, config_path=None):
    """Run the CLI and return the exit code."""
    stdout = stdout if stdout is not None else sys.stdout
    stderr = stderr if stderr is not None else sys.stderr
    try:
        args = build_parser().parse_args(argv)
    except SystemExit as exc:
        return int(exc.code or 0)
    settings = load_settings(config_path or DEFAULT_CONFIG)
    if args.command == "show":
        if args.key:
            value = get_setting(settings, args.key)
            if value is None:
                print(f"error: unknown key: {args.key}", file=stderr)
                return 1
            print(value, file=stdout)
        else:
            for section, table in settings.items():
                for name, value in table.items():
                    print(f"{section}.{name}={value}", file=stdout)
        return 0
    return 2


if __name__ == "__main__":
    sys.exit(main())
