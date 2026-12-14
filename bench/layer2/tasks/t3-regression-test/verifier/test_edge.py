"""Hidden edge tests for page_slice. Run with PYTHONPATH set to the repo."""

import unittest

from listing.pager import page_slice

ITEMS = list(range(7))


class PageSliceHiddenEdge(unittest.TestCase):
    def test_hid_page_zero_raises(self):
        with self.assertRaises(ValueError):
            page_slice(ITEMS, 0, 3)

    def test_hid_negative_page_raises(self):
        with self.assertRaises(ValueError):
            page_slice(ITEMS, -1, 3)

    def test_hid_size_zero_raises(self):
        with self.assertRaises(ValueError):
            page_slice(ITEMS, 1, 0)

    def test_hid_negative_size_raises(self):
        with self.assertRaises(ValueError):
            page_slice(ITEMS, 2, -3)

    def test_hid_short_last_page(self):
        self.assertEqual(page_slice(ITEMS, 3, 3), [6])

    def test_hid_middle_page(self):
        self.assertEqual(page_slice(ITEMS, 2, 3), [3, 4, 5])

    def test_hid_page_past_end_is_empty(self):
        self.assertEqual(page_slice(ITEMS, 4, 3), [])

    def test_hid_empty_items(self):
        self.assertEqual(page_slice([], 1, 3), [])

    def test_hid_returns_list_for_tuple_input(self):
        self.assertEqual(page_slice(tuple(ITEMS), 1, 2), [0, 1])


if __name__ == "__main__":
    unittest.main()
