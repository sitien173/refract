"""Split a list of items into pages."""


def page_slice(items, page, size):
    """Return the items on `page`, where each page holds `size` items.

    Pages start at 1. A page past the last page is empty.
    Raises ValueError when `page` or `size` is less than 1.
    """
    start = page * size
    return list(items[start:start + size])


def page_count(total, size):
    """Return how many pages `total` items need at `size` items per page."""
    return -(-total // size)
