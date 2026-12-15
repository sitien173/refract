"""Note files. Each note is one JSON file in <NOTES_HOME>/notes/<id>.json."""

import json
import os
from pathlib import Path


def home() -> Path:
    return Path(os.environ.get("NOTES_HOME", "data"))


def notes_dir() -> Path:
    return home() / "notes"


def note_path(note_id: str) -> Path:
    return notes_dir() / f"{note_id}.json"


def exists(note_id: str) -> bool:
    return note_path(note_id).is_file()


def load(note_id: str) -> dict:
    with open(note_path(note_id), encoding="utf-8") as handle:
        return json.load(handle)


def save(note: dict) -> None:
    notes_dir().mkdir(parents=True, exist_ok=True)
    text = json.dumps(note, indent=2, sort_keys=True) + "\n"
    note_path(note["id"]).write_text(text, encoding="utf-8")


def all_ids() -> list[str]:
    folder = notes_dir()
    if not folder.is_dir():
        return []
    return sorted(path.stem for path in folder.glob("*.json"))


def all_notes() -> list[dict]:
    return [load(note_id) for note_id in all_ids()]


def next_id() -> str:
    numbers = [int(note_id[1:]) for note_id in all_ids() if note_id[1:].isdigit()]
    return f"n{max(numbers, default=0) + 1:04d}"
