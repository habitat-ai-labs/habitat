A toy online shop in Python 3, used to try `habitat review`. `shop/cart.py`
computes cart totals, `shop/db.py` reads the orders from SQLite and
`shop/api.py` is what the web layer calls. Tests are in `tests/` and run
with `pytest`. A cart is a list of `{"price": str, "qty": int}`.
