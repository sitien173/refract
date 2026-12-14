"""Small item store on sqlite3."""

import sqlite3

COLUMNS = ("id", "name", "price", "created_at")


def init_db(conn):
    conn.execute(
        "CREATE TABLE IF NOT EXISTS items ("
        "id INTEGER PRIMARY KEY, name TEXT NOT NULL, price REAL NOT NULL, created_at TEXT NOT NULL)"
    )
    conn.commit()


def add_item(conn, name, price, created_at):
    cur = conn.execute(
        "INSERT INTO items (name, price, created_at) VALUES (?, ?, ?)", (name, price, created_at)
    )
    conn.commit()
    return cur.lastrowid


def list_items(conn, sort="id", page=1, page_size=10):
    """Return one page of items as tuples (id, name, price, created_at)."""
    offset = page * page_size
    query = f"SELECT id, name, price, created_at FROM items ORDER BY {sort} LIMIT ? OFFSET ?"
    return conn.execute(query, (page_size, offset)).fetchall()
