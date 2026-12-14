"""Command line interface."""

import argparse
import sys

from settings_tool.config import export_settings, get_setting, load_settings

DEFAULT_CONFIG = "config.toml"


def build_parser():
    parser = argparse.ArgumentParser(prog="settings_tool")
    sub = parser.add_subparsers(dest="command", required=True)
    show = sub.add_parser("show", help="print settings")
    show.add_argument("key", nargs="?", help="dotted key, such as database.host")
    export = sub.add_parser("export", help="export settings")
    export.add_argument("--format", dest="fmt", help="json or env")
    export.add_argument("--output", help="write to this file instead of stdout")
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
    if args.command == "export":
        fmt = args.fmt
        if fmt is None:
            fmt = get_setting(settings, "export.default_format", "json")
        redact = get_setting(settings, "export.redact", [])
        try:
            text = export_settings(settings, fmt, redact)
        except ValueError as exc:
            print(f"error: {exc}", file=stderr)
            return 2
        if args.output:
            with open(args.output, "w", encoding="utf-8") as handle:
                handle.write(text)
        else:
            stdout.write(text)
        return 0
    return 2


if __name__ == "__main__":
    sys.exit(main())
