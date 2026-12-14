# Pagination for the item store

Status: confirmed

## Goal

`store.list_items(conn, sort="id", page=1, page_size=10)` returns one page of items.
Each item is a tuple `(id, name, price, created_at)`.

## Rules

1. `sort` names the sort column. The allowed values are `id`, `name`, `price`, and `created_at`.
   Any other value raises `ValueError`. The value never enters the SQL text unless it is on this list.
2. Items sort in ascending order by the `sort` column. Ties sort by `id`.
3. Pages are 1-based. Page 1 holds the first `page_size` items. A `page` below 1 raises `ValueError`.
4. `page_size` must be an integer from 1 to 100. Any other value raises `ValueError`.
5. The last page can be short. It holds the remaining items.
6. A page after the last page returns an empty list.
7. `list_items` changes no row.
