"""Builds a small git repository to try `habitat review` on.

    python make_shop.py [FOLDER] [--unit]

FOLDER (default: ./shop) gets a toy Python shop with two branches:

- `main`: the shop, and its review settings in .habitat/review/;
- `add-discounts`: a change with problems planted on purpose, listed in
  expected.md next to this script.

With --unit, the settings on `main` also run the shop's tests in isolated
VMs, before and after the fixes, and turn up to three findings into
regression tests (see "Run existing tests in isolated VMs" in
docs/guides/reviewing-code.md). It needs `habitat setup` first.
"""

import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent

MAIN = {
    "shop/__init__.py": "",
    "shop/cart.py": '''\
from decimal import Decimal


def subtotal(items):
    """Sum of price times quantity, as a Decimal."""
    return sum((Decimal(i["price"]) * i["qty"] for i in items), Decimal("0"))


def average_price(items):
    """Average price of one unit; 0 for an empty cart."""
    units = sum(i["qty"] for i in items)
    if units == 0:
        return Decimal("0")
    return subtotal(items) / units
''',
    "shop/db.py": '''\
import sqlite3


def connect(path):
    """Opens the shop's database."""
    return sqlite3.connect(path)


def find_order(conn, order_id):
    """The order's id and total, or None."""
    return conn.execute(
        "SELECT id, total FROM orders WHERE id = ?", (order_id,)
    ).fetchone()
''',
    "shop/api.py": '''\
import logging
from decimal import Decimal

from shop import db

log = logging.getLogger(__name__)


def order_total(conn, order_id):
    """The total of an order, as a Decimal."""
    row = db.find_order(conn, order_id)
    if row is None:
        raise KeyError(f"no order {order_id}")
    return Decimal(row[1])
''',
    "tests/__init__.py": "",
    "tests/test_cart.py": '''\
import unittest
from decimal import Decimal

from shop import cart


class CartTest(unittest.TestCase):
    def test_average_price_of_an_empty_cart_is_zero(self):
        self.assertEqual(cart.average_price([]), Decimal("0"))

    def test_subtotal(self):
        items = [{"price": "2.50", "qty": 2}, {"price": "1.00", "qty": 1}]
        self.assertEqual(cart.subtotal(items), Decimal("6.00"))
''',
}

# The change under review. Each planted problem is in expected.md.
CHANGE = {
    "shop/cart.py": MAIN["shop/cart.py"] + '''

def apply_discount(items, percent):
    """The subtotal after a discount of `percent`, from 0 to 100."""
    total = subtotal(items)
    return total - total * Decimal(percent) / 100


def price_per_item(items):
    """Price of one item, on average, over the items in the cart."""
    return subtotal(items) / sum(i["qty"] for i in items)


def last_items(items, n):
    """The last `n` items added to the cart."""
    return items[len(items) - n - 1:]
''',
    "shop/db.py": MAIN["shop/db.py"] + '''

def find_customer_orders(conn, email):
    """Every order of the customer with this email."""
    return conn.execute(
        f"SELECT id, total FROM orders WHERE email = '{email}'"
    ).fetchall()
''',
    "shop/api.py": MAIN["shop/api.py"] + '''

def charge(conn, order_id, card_number):
    """Charges an order, tax included, to a card."""
    total = order_total(conn, order_id)
    log.info("charging %s to card %s", total, card_number)
    return float(total) * 1.16
''',
}


def git(folder, *args):
    subprocess.run(
        ["git", "-C", str(folder), "-c", "user.name=Example", "-c", "user.email=example@example.com",
         "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false", *args],
        check=True, capture_output=True,
    )


def write(folder, files):
    for name, text in files.items():
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8", newline="\n")


# Appended to the settings on `main` with --unit. The image has Python's
# standard library and no pytest, so the shop's tests use unittest.
UNIT = """
[verification]
level = "unit"

[environment]
test = ["python3 -m unittest discover -s tests -t ."]

[regression]
enabled = true
"""


def main():
    args = [a for a in sys.argv[1:] if a != "--unit"]
    unit = "--unit" in sys.argv[1:]
    folder = Path(args[0] if args else "shop").resolve()
    if folder.exists() and any(folder.iterdir()):
        sys.exit(f"{folder} is not empty; pass another folder")
    folder.mkdir(parents=True, exist_ok=True)
    git(folder, "init", "-q", "-b", "main")
    write(folder, MAIN)
    settings = folder / ".habitat" / "review"
    settings.mkdir(parents=True)
    for name in ("review.toml", "rules.md", "context.md"):
        text = (HERE / "settings" / name).read_text(encoding="utf-8")
        if unit and name == "review.toml":
            text += UNIT
        (settings / name).write_text(text, encoding="utf-8", newline="\n")
    git(folder, "add", ".")
    git(folder, "commit", "-q", "-m", "A small shop")
    git(folder, "switch", "-q", "-c", "add-discounts")
    write(folder, CHANGE)
    git(folder, "commit", "-q", "-am", "Add discounts, customer orders and charging")
    git(folder, "switch", "-q", "main")
    print(f"Made {folder}: branch `main`, and `add-discounts` to review"
          + (", with its tests run in VMs." if unit else "."))
    print(f"Next: habitat review --repo {folder} --base main --head add-discounts --mind <provider>/<model>")


if __name__ == "__main__":
    main()
