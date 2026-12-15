# notes

A small command line tool for text notes.

```bash
python3 -m notes.cli add --title "Groceries" --body "milk and eggs"
python3 -m notes.cli list
python3 -m notes.cli show n0001
python3 -m notes.cli search milk
python3 -m notes.cli export --format md
python3 -m notes.cli reindex
```

## Data

`NOTES_HOME` names the data directory. The default is `data`.

- `<NOTES_HOME>/notes/<id>.json` holds one note: `id`, `title`, `body`, and `created`.
- `<NOTES_HOME>/index.json` is the search index. It maps each word of a note's title and body to the ids of the notes that hold it. `search` reads only the index. `add` updates it. `reindex` rebuilds it from the note files.

Run the tests with `python3 -m unittest discover -s tests -t .`.
