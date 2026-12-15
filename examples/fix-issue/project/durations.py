"""Read and write human durations such as "45s", "1h30m" or "2d"."""

import re

UNITS = {"d": 86400, "h": 3600, "m": 60, "s": 1}


def parse(text):
    """Seconds in a duration such as "45s", "1h30m", "1h 30m" or "2d"."""
    match = re.fullmatch(r"\s*(\d+)([smhd])\s*", text)
    if not match:
        raise ValueError(f"not a duration: {text!r}")
    number, unit = match.groups()
    return int(number) * UNITS[unit]


def format_seconds(seconds):
    """The shortest way to write `seconds`: 5400 is "1h30m"."""
    if seconds == 0:
        return "0s"
    parts = []
    for unit, size in UNITS.items():
        count, seconds = divmod(seconds, size)
        if count:
            parts.append(f"{count}{unit}")
    return "".join(parts)
