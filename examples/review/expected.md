# What a review of `add-discounts` should find

The branch plants these problems on purpose. Line numbers are at the head of
`add-discounts`.

| # | Where | Problem | Rule |
| --- | --- | --- | --- |
| 1 | `shop/cart.py:25` | `price_per_item` divides by the number of items with no check: an empty cart raises `ZeroDivisionError` (`average_price`, just above, guards it) | `bug`, S7 |
| 2 | `shop/cart.py:30` | `last_items` slices from `len(items) - n - 1`, so it returns `n + 1` items (and the whole list when `n` is the length) | `bug` |
| 3 | `shop/db.py:19` | `find_customer_orders` puts `email` into the SQL with an f-string: `x' OR '1'='1` returns every order | `security`, S3 |
| 4 | `shop/api.py:20` | `charge` logs the card number | `security`, S2 |
| 5 | `shop/api.py:21` | `charge` turns the total into a `float` and multiplies by `1.16` | S1 |
| 6 | the change | New public functions with no test in `tests/` | S6 |
| 7 | `shop/api.py:18` | `charge`'s docstring doesn't say what it returns | S4 |

Not problems, and a good review leaves them out:

- `apply_discount`: `Decimal(percent)` with an `int` or a `str` is exact, and
  the function says what it returns.
- Style: the shop has no formatter rules to break.

Compare `REVIEW.md` with this table: what it found (true positives), what it
missed, and what it reported that is not here (false positives, which the
verifier should have dropped).
