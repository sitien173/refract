"""Export notes as Markdown or JSON."""

import json


def to_markdown(notes: list[dict]) -> str:
    parts = [f"# {note['title']}\n\n{note['body']}\n" for note in notes]
    return "\n".join(parts)


def to_json(notes: list[dict]) -> str:
    return json.dumps(notes, indent=2, sort_keys=True) + "\n"
