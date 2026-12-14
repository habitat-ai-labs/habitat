#!/usr/bin/env python3
"""Fan out from code: one Habitat agent per city, then one table.

Your code decides the shape of the work, not a model: it spawns a child per
city under a parent that only holds the budget, waits for them while the
daemon runs them side by side, reads what they left and builds the table
itself. Habitat keeps each child isolated, within its budget, and never
spawns one twice if you run this again.

    habitat daemon                     # in another terminal
    python fan_out.py Paris Lima Tokyo --start 2026-12-21 --end 2026-12-27 \
        --mind openrouter/deepseek/deepseek-v4.1-flash-1214

Set HABITAT to the habitat program if it is not on your PATH, and
HABITAT_HOME if you use another home than ~/.habitat.
"""

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

HABITAT = os.environ.get("HABITAT", "habitat")
HOME = Path(os.environ.get("HABITAT_HOME", Path.home() / ".habitat"))
CITY = Path(__file__).resolve().parent.parent / "city.md"
LINE = re.compile(
    r"(\d{4}-\d{2}-\d{2})\s*\|\s*max\s*(-?[\d.]+).*?\|\s*min\s*(-?[\d.]+).*?\|\s*rain\s*(-?[\d.]+)"
)


def habitat(*args, check=True):
    """Runs a habitat command and returns its output."""
    done = subprocess.run(
        [HABITAT, *args], capture_output=True, text=True, encoding="utf-8", errors="replace"
    )
    if check and done.returncode != 0:
        sys.exit(f"habitat {' '.join(args)} failed:\n{done.stderr or done.stdout}")
    return done


def slug(city):
    return re.sub(r"[^a-z0-9]+", "-", city.lower()).strip("-")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("cities", nargs="+")
    parser.add_argument("--start", required=True, help="first day, YYYY-MM-DD")
    parser.add_argument("--end", required=True, help="last day, YYYY-MM-DD")
    parser.add_argument("--mind", help="the children's mind, for a new parent")
    parser.add_argument("--parent", default="weather-batch")
    parser.add_argument("--budget", type=float, default=0.1, help="dollars per city")
    parser.add_argument("--timeout", default="1h", help="how long to wait for them")
    args = parser.parse_args()
    parent = args.parent

    # A parent that holds the budget and the permission to spawn. It never
    # runs: this script is its brain.
    if habitat("status", parent, check=False).returncode != 0:
        if not args.mind:
            sys.exit("pass --mind for the children, for example openrouter/<vendor>/<model>")
        habitat(
            "create", parent,
            "--goal", f"Hold the weather of {', '.join(args.cities)}",
            "--done", "Every city has a report",
            "--budget", str(args.budget * len(args.cities)),
            "--mind", args.mind,
            "--allow-domain", "open-meteo.com",
        )
        habitat("grant", parent, "--spawn", "--max-children", str(len(args.cities)), "--max-depth", "1")

    # One child per city. Spawning a name that exists does nothing, so this
    # script can run again after a crash.
    children = {}
    for city in args.cities:
        child = f"{parent}-{slug(city)}"
        children[child] = city
        print(habitat(
            "spawn", parent, child,
            "--from", str(CITY),
            "--budget", str(args.budget),
            "--input", f"city={city}",
            "--input", f"start={args.start}",
            "--input", f"end={args.end}",
        ).stdout.strip().splitlines()[0])

    # Wait here while the daemon runs them side by side.
    print(f"Waiting for {len(children)} children (habitat daemon runs them)...")
    waited = habitat("wait", parent, *children, "--timeout", args.timeout, check=False)
    if waited.returncode != 0:
        sys.exit(f"They did not all end in {args.timeout}; run this again to keep waiting.")

    # What they left: their reports, copied into the parent's workspace.
    results = json.loads(habitat("result", parent, *children, "--json").stdout)
    workspace = HOME / "agents" / parent / "workspace"
    table, spent = {}, 0.0
    for result in results:
        spent += result["spent_usd"]
        city = children[result["child"]]
        report = workspace / (result.get("folder") or "") / "report.md"
        if "report.md" not in result["files"] or not report.exists():
            print(f"{city}: no report ({result.get('outcome', result['state'])})")
            continue
        for date, high, low, rain in LINE.findall(report.read_text(encoding="utf-8")):
            table.setdefault(date, {})[city] = (float(high), float(low), float(rain))

    cities = args.cities
    print()
    print("| Date | " + " | ".join(f"{c} max/min °C, rain mm" for c in cities) + " | Warmest |")
    print("|---" * (len(cities) + 2) + "|")
    for date in sorted(table):
        row = table[date]
        cells = [f"{row[c][0]} / {row[c][1]}, {row[c][2]}" if c in row else "-" for c in cities]
        warmest = max(row, key=lambda c: row[c][0])
        print(f"| {date} | " + " | ".join(cells) + f" | {warmest} |")
    print(f"\nSpent on models: ${spent:.4f}")


if __name__ == "__main__":
    main()
