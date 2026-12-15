"""Command line interface: python3 -m notes.cli <command>."""

import argparse
import sys
from datetime import UTC, datetime

from notes import export, index, store


def _line(note: dict) -> str:
    return f"{note['id']}  {note['title']}"


def _missing(note_id: str) -> int:
    print(f"error: no note {note_id}", file=sys.stderr)
    return 1


def cmd_add(args: argparse.Namespace) -> int:
    note = {
        "id": store.next_id(),
        "title": args.title,
        "body": args.body,
        "created": datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
    }
    store.save(note)
    current = index.load()
    index.add_note(current, note)
    index.save(current)
    print(note["id"])
    return 0


def _tag(text: str) -> str:
    return text.strip().lower()


def cmd_list(args: argparse.Namespace) -> int:
    wanted = None if args.tag is None else _tag(args.tag)
    for note in store.all_notes():
        if wanted is None or wanted in {_tag(tag) for tag in note.get("tags", [])}:
            print(_line(note))
    return 0


def cmd_tag(args: argparse.Namespace) -> int:
    if not store.exists(args.id):
        return _missing(args.id)
    note = store.load(args.id)
    tags = [_tag(tag) for tag in note.get("tags", [])]
    tag = _tag(args.tag)
    if (tag in tags) == (args.action == "add"):
        return 0
    if args.action == "add":
        tags.append(tag)
    else:
        tags.remove(tag)
    note["tags"] = sorted(tags)
    store.save(note)
    current = index.load()
    index.remove_note(current, note["id"])
    index.add_note(current, note)
    index.save(current)
    return 0


def cmd_show(args: argparse.Namespace) -> int:
    if not store.exists(args.id):
        return _missing(args.id)
    note = store.load(args.id)
    print(note["title"])
    print(note["created"])
    print()
    print(note["body"])
    return 0


def cmd_search(args: argparse.Namespace) -> int:
    for note_id in index.search(index.load(), args.query):
        if store.exists(note_id):
            print(_line(store.load(note_id)))
    return 0


def cmd_export(args: argparse.Namespace) -> int:
    notes = store.all_notes()
    sys.stdout.write(export.to_json(notes) if args.format == "json" else export.to_markdown(notes))
    return 0


def cmd_reindex(args: argparse.Namespace) -> int:
    index.save(index.rebuild(store.all_notes()))
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="notes")
    sub = parser.add_subparsers(dest="command", required=True)
    add = sub.add_parser("add")
    add.add_argument("--title", required=True)
    add.add_argument("--body", default="")
    add.set_defaults(func=cmd_add)
    listing = sub.add_parser("list")
    listing.add_argument("--tag")
    listing.set_defaults(func=cmd_list)
    tag = sub.add_parser("tag")
    tag.add_argument("action", choices=("add", "remove"))
    tag.add_argument("id")
    tag.add_argument("tag")
    tag.set_defaults(func=cmd_tag)
    show = sub.add_parser("show")
    show.add_argument("id")
    show.set_defaults(func=cmd_show)
    search = sub.add_parser("search")
    search.add_argument("query")
    search.set_defaults(func=cmd_search)
    exp = sub.add_parser("export")
    exp.add_argument("--format", choices=("md", "json"), default="md")
    exp.set_defaults(func=cmd_export)
    sub.add_parser("reindex").set_defaults(func=cmd_reindex)
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
