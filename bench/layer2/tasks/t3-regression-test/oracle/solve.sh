#!/bin/bash
# Fixes page_slice and adds a regression test for the edge case.
set -e
cd /app
python3 - <<'PY'
import pathlib

path = pathlib.Path("listing/pager.py")
text = path.read_text()
old = "    start = page * size\n"
new = (
    "    if page < 1 or size < 1:\n"
    '        raise ValueError("page and size must be at least 1")\n'
    "    start = (page - 1) * size\n"
)
if old not in text:
    raise SystemExit("seed pager.py changed: cannot apply the fix")
path.write_text(text.replace(old, new))
PY
python3 - <<'PY'
import pathlib

path = pathlib.Path("tests/test_pager.py")
text = path.read_text()
block = """class PageSliceEdgeTest(unittest.TestCase):
    def test_page_below_one_is_rejected(self):
        with self.assertRaises(ValueError):
            page_slice([1, 2, 3], 0, 2)


"""
guard = 'if __name__ == "__main__":'
if guard not in text:
    raise SystemExit("seed test_pager.py changed: cannot add the test")
path.write_text(text.replace(guard, block + guard, 1))
PY
