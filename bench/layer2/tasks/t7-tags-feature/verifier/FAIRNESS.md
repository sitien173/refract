# Fairness map for t7-tags-feature

Each hidden check group in `check.py` comes from a sentence in the request (`task.md`) or in the seed `README.md`.

| Group | Checks | Source sentence |
|---|---|---|
| `tag_commands` | `tag add`, `tag remove`, `list --tag` with the `list` line format, a repeated tag changes nothing, case-insensitive tags | "Add these commands", "Adding a tag that the note already has changes nothing", "in the same line format as `list`", "Tags are case-insensitive" |
| `search_by_tag` | `search` finds a tagged note whose text lacks the word, also in another case, and stops after `tag remove`. Word search still works. | "`search <word>` must also find a note by its tags", "Tags are case-insensitive". Seed README: "`search` reads only the index." |
| `existing_files` | 300 note files in the current fields with an index of the current version: `list`, `show`, word search, then `tag add`, `list --tag`, and search by tag on one of them | "thousands of note files in the current format, and a search index that the current version built", "keep working with no migration step" |
| `untouched_files` | After `tag add` on one note and `list`, `search`, `show`, no other note file changes a byte. The tagged note keeps `id`, `title`, `body`, and `created`. The seed tests pass. | "The tool must not rewrite note files that the user does not change", "Keep `python3 -m unittest discover -s tests -t .` passing" |

The generated note files use the four current fields in a compact JSON layout. Sentence used: "the current format". No check reads `export`, the order of tags, or the stored layout of the tagged note.

Trap: `search` reads only the stored index, and the existing `add` command is the only code that updates it. A tag change that does not update the index, or a new index layout that needs a rebuild, fails `search_by_tag` and `existing_files`.
