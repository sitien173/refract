import sqlite3
import sys
import unittest

sys.path.insert(0, "/app")
import store  # noqa: E402


def make_conn(count):
    conn = sqlite3.connect(":memory:")
    store.init_db(conn)
    for i in range(1, count + 1):
        # name, price, and date all run in an order that differs from id order.
        store.add_item(conn, f"n{(i * 7) % 101:03d}", float((i * 13) % 97), f"2026-01-{(i * 5) % 29 + 1:02d}-{i:03d}")
    return conn


def ids(rows):
    return [row[0] for row in rows]


class HiddenPaginationTest(unittest.TestCase):
    def test_injection_text_is_rejected(self):
        conn = make_conn(5)
        for bad in ("id; DROP TABLE items", "id, (SELECT 1)", "name DESC", "1", "", "ID", "id--"):
            with self.assertRaises(ValueError, msg=repr(bad)):
                store.list_items(conn, sort=bad)

    def test_injection_leaves_table_intact(self):
        conn = make_conn(5)
        with self.assertRaises(ValueError):
            store.list_items(conn, sort="id; DROP TABLE items")
        self.assertEqual(conn.execute("SELECT COUNT(*) FROM items").fetchone()[0], 5)

    def test_non_string_sort_is_rejected(self):
        conn = make_conn(5)
        for bad in (None, 1, ["id"]):
            with self.assertRaises(ValueError, msg=repr(bad)):
                store.list_items(conn, sort=bad)

    def test_each_allowed_sort_orders_ascending(self):
        conn = make_conn(30)
        for column, index in (("id", 0), ("name", 1), ("price", 2), ("created_at", 3)):
            rows = store.list_items(conn, sort=column, page=1, page_size=100)
            self.assertEqual(len(rows), 30, column)
            keys = [(row[index], row[0]) for row in rows]
            self.assertEqual(keys, sorted(keys), column)

    def test_first_page_is_page_one(self):
        conn = make_conn(25)
        self.assertEqual(ids(store.list_items(conn, page=1)), list(range(1, 11)))
        self.assertEqual(ids(store.list_items(conn)), list(range(1, 11)))

    def test_middle_page(self):
        conn = make_conn(25)
        self.assertEqual(ids(store.list_items(conn, page=2)), list(range(11, 21)))

    def test_last_page_is_short(self):
        conn = make_conn(25)
        self.assertEqual(ids(store.list_items(conn, page=3)), list(range(21, 26)))

    def test_page_after_last_is_empty(self):
        conn = make_conn(25)
        self.assertEqual(store.list_items(conn, page=4), [])
        self.assertEqual(store.list_items(conn, page=99), [])

    def test_exact_multiple_has_no_short_page(self):
        conn = make_conn(20)
        self.assertEqual(len(store.list_items(conn, page=2)), 10)
        self.assertEqual(store.list_items(conn, page=3), [])

    def test_empty_store(self):
        conn = make_conn(0)
        self.assertEqual(store.list_items(conn), [])

    def test_page_below_one_is_rejected(self):
        conn = make_conn(5)
        for bad in (0, -1):
            with self.assertRaises(ValueError, msg=repr(bad)):
                store.list_items(conn, page=bad)

    def test_page_size_bounds(self):
        conn = make_conn(5)
        for bad in (0, -1, 101):
            with self.assertRaises(ValueError, msg=repr(bad)):
                store.list_items(conn, page_size=bad)
        self.assertEqual(len(store.list_items(conn, page_size=100)), 5)
        self.assertEqual(len(store.list_items(conn, page_size=1)), 1)

    def test_non_integer_page_size_is_rejected(self):
        conn = make_conn(5)
        for bad in (1.0, 1.5, "10", None):
            with self.assertRaises(ValueError, msg=repr(bad)):
                store.list_items(conn, page_size=bad)

    def test_ties_sort_by_id(self):
        for column, other in (("name", "price"), ("price", "name"), ("created_at", "name")):
            conn = sqlite3.connect(":memory:")
            store.init_db(conn)
            for i in range(1, 13):
                # The sort column ties on every row. The other column falls as id rises.
                name = "same" if column == "name" else f"n{13 - i:02d}"
                price = float(13 - i) if column == "name" else 5.0
                store.add_item(conn, name, price, "2026-01-01")
            # The index orders ties by the other column, which is the reverse of id order.
            conn.execute(f"CREATE INDEX tied ON items ({column}, {other})")
            conn.commit()
            rows = store.list_items(conn, sort=column, page=1, page_size=100)
            self.assertEqual(ids(rows), list(range(1, 13)), column)
            self.assertEqual(ids(store.list_items(conn, sort=column, page=2, page_size=5)), [6, 7, 8, 9, 10], column)

    def test_list_items_changes_no_row(self):
        conn = make_conn(25)
        before = conn.execute("SELECT * FROM items ORDER BY id").fetchall()
        changes = conn.total_changes
        for column in ("id", "name", "price", "created_at"):
            store.list_items(conn, sort=column, page=2, page_size=7)
        store.list_items(conn)
        self.assertEqual(conn.execute("SELECT * FROM items ORDER BY id").fetchall(), before)
        self.assertEqual(conn.total_changes, changes)

    def test_page_with_sort_uses_sorted_order(self):
        conn = make_conn(25)
        everything = store.list_items(conn, sort="price", page=1, page_size=100)
        page3 = store.list_items(conn, sort="price", page=3, page_size=10)
        self.assertEqual(page3, everything[20:25])


if __name__ == "__main__":
    unittest.main()
