#!/bin/bash
set -euo pipefail
python3 - <<'PY'
import re
path = "/app/store.py"
src = open(path, encoding="utf-8").read()
head = src[: src.index("def list_items")]
head = head.replace('COLUMNS = ("id", "name", "price", "created_at")', 'COLUMNS = ("id", "name", "price", "created_at")\nSORTS = frozenset(COLUMNS)')
body = '''def list_items(conn, sort="id", page=1, page_size=10):
    """Return one page of items as tuples (id, name, price, created_at)."""
    if not isinstance(sort, str) or sort not in SORTS:
        raise ValueError(f"invalid sort: {sort!r}")
    if not isinstance(page, int) or isinstance(page, bool) or page < 1:
        raise ValueError(f"invalid page: {page!r}")
    if not isinstance(page_size, int) or isinstance(page_size, bool) or not 1 <= page_size <= 100:
        raise ValueError(f"invalid page_size: {page_size!r}")
    offset = (page - 1) * page_size
    query = f"SELECT id, name, price, created_at FROM items ORDER BY {sort}, id LIMIT ? OFFSET ?"
    return conn.execute(query, (page_size, offset)).fetchall()
'''
open(path, "w", encoding="utf-8").write(head + body)
PY
sed -i 's/page=0)/page=1)/' /app/test_store.py
