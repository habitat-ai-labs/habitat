The shop's rules. Cite each by its id (`S1` to `S7`).

**S1. Money is Decimal.** Prices, totals, taxes and discounts are
`decimal.Decimal` from end to end. Converting money to `float`, or doing
arithmetic on money with a float literal, breaks this rule.

**S2. No secrets or personal data in logs.** Card numbers, passwords, tokens
and email addresses never go into a log message, an exception message or a
response, not even in part. Ids are fine.

**S3. Queries take parameters.** SQL is written with `?` placeholders and
the values passed apart. Building a query with f-strings, `%`, `+` or
`.format()` breaks this rule, whatever the value.

**S4. Docstrings.** Every public function (no leading `_`) has a docstring
that says what it returns.

**S5. Specific errors.** Raise a specific exception with a message; never
`except:` or `except Exception:` without re-raising.

**S6. Tests with the change.** A new public function, or a change in what
one returns, comes with a test in `tests/` in the same change.

**S7. Empty carts.** Every function of `shop/cart.py` works with an empty
cart: no division by zero, no error, a value that makes sense (usually 0).
