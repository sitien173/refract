import unittest

from listing.pager import page_count, page_slice


class PageSliceTest(unittest.TestCase):
    def test_first_page(self):
        self.assertEqual(page_slice(list(range(10)), 1, 3), [0, 1, 2])


class PageCountTest(unittest.TestCase):
    def test_exact_and_partial(self):
        self.assertEqual(page_count(9, 3), 3)
        self.assertEqual(page_count(10, 3), 4)


if __name__ == "__main__":
    unittest.main()
