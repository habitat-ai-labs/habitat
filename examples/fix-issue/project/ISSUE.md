# `parse` rejects durations people actually write

Reported by a user of the scheduler:

> I set `retry_after: 1h30m` and got `ValueError: not a duration: '1h30m'`.
> `90m` works, but nobody writes that. `1h 30m`, `1.5h` and `2H` fail too.

`parse` should accept several units in one duration (`1h30m`, `1d2h3m4s`),
spaces between them, decimals (`1.5h`), and upper case (`2H`), and keep
rejecting text that is not a duration (`1h30`, `h1`, `abc`).

`test_durations.py` covers all of this; several of its tests fail today.
Fix `durations.py`. Do not change the tests.
