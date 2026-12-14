import sqlite3
import unittest

import store


class StoreTest(unittest.TestCase):
    def setUp(self):
        self.conn = sqlite3.connect(":memory:")
        store.init_db(self.conn)

    def test_add_returns_row_id(self):
        self.assertEqual(store.add_item(self.conn, "pen", 1.5, "2026-01-01"), 1)

    def test_list_returns_tuple_columns(self):
        store.add_item(self.conn, "pen", 1.5, "2026-01-01")
        rows = store.list_items(self.conn, page=0)
        self.assertEqual(rows, [(1, "pen", 1.5, "2026-01-01")])


if __name__ == "__main__":
    unittest.main()
