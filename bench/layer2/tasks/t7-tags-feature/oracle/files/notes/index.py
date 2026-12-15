"""Search index stored in <NOTES_HOME>/index.json.

The index maps each word of a note's title and body to the sorted ids of the notes that hold it.
search() reads only the index.
"""

import json
import re

from notes import store

VERSION = 1


def words(text: str) -> set[str]:
    return set(re.findall(r"[a-z0-9]+", text.lower()))


def _path():
    return store.home() / "index.json"


def load() -> dict:
    path = _path()
    if not path.exists():
        return {"version": VERSION, "words": {}}
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def save(index: dict) -> None:
    store.home().mkdir(parents=True, exist_ok=True)
    _path().write_text(json.dumps(index, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def note_words(note: dict) -> set[str]:
    tags = {tag.lower() for tag in note.get("tags", [])}
    return words(note["title"]) | words(note["body"]) | tags


def add_note(index: dict, note: dict) -> None:
    for word in note_words(note):
        ids = index["words"].setdefault(word, [])
        if note["id"] not in ids:
            ids.append(note["id"])
            ids.sort()


def remove_note(index: dict, note_id: str) -> None:
    for word in list(index["words"]):
        ids = index["words"][word]
        if note_id in ids:
            ids.remove(note_id)
            if not ids:
                del index["words"][word]


def rebuild(notes: list[dict]) -> dict:
    index = {"version": VERSION, "words": {}}
    for note in notes:
        add_note(index, note)
    return index


def search(index: dict, query: str) -> list[str]:
    found = None
    for word in words(query):
        ids = set(index["words"].get(word, []))
        found = ids if found is None else found & ids
    return sorted(found or [])
