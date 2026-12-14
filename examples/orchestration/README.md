# Orchestration examples

Habitat has no built-in orchestrator. It gives agents and your code the same
pieces (`spawn`, `wait`, `result`) and keeps the rules: a child never holds
more than its parent, its budget comes out of its parent's, and stopping a
parent stops its children. These examples are recipes to copy; the shape of
the work is yours. See [Agents that spawn agents](../../docs/guides/orchestration.md).

Both compare the weather in several cities. Each city is a child agent made
from [`city.md`](city.md): it looks the city up on Open-Meteo, writes
`report.md` with one line per day, and exports it to its parent.

Both need `habitat daemon` running in another terminal: it starts the
children side by side, as memory allows, and wakes the parent when they end.

## A model decides: `lead.md`

The parent is an agent. Its definition tells its mind, in plain words, to
spawn one child per city, wait, and write `summary.md` from their reports.

```bash
habitat create --from lead.md --input cities="Paris, Lima, Tokyo" \
  --input start=2026-12-21 --input end=2026-12-27 \
  --mind openrouter/deepseek/deepseek-v4.1-flash-1214
habitat grant weather-lead --spawn --max-children 3 --max-depth 1
mkdir -p ~/.habitat/agents/weather-lead/workspace
cp city.md ~/.habitat/agents/weather-lead/workspace/
habitat run weather-lead
```

On Windows (PowerShell), the copy is:

```powershell
New-Item -ItemType Directory -Force "$HOME\.habitat\agents\weather-lead\workspace"
Copy-Item city.md "$HOME\.habitat\agents\weather-lead\workspace\"
```

`run` spawns the children and puts `weather-lead` to sleep without a body.
The daemon runs the children, then wakes it; it is told what they left and
writes `summary.md`. Follow along with `habitat agents`, then read:

```bash
habitat result weather-lead
cat ~/.habitat/agents/weather-lead/workspace/summary.md
```

A run on December 14, 2026 with DeepSeek V4.1 Flash 1214 took about a
minute and cost about one cent for the whole tree.

## Your code decides: `python/fan_out.py`

The parent is only a holder for the budget and the permission to spawn: it
never runs. The script spawns a child per city, waits for them with
`habitat wait`, reads `habitat result --json` and builds the table itself.
No model decides anything but each city's lookup.

```bash
python python/fan_out.py Paris Lima Tokyo --start 2026-12-21 --end 2026-12-27 \
  --mind openrouter/deepseek/deepseek-v4.1-flash-1214
```

```text
| Date | Paris max/min °C, rain mm | Lima max/min °C, rain mm | Tokyo max/min °C, rain mm | Warmest |
|---|---|---|---|---|
| 2026-12-21 | 7.8 / 4.3, 1.95 | 28.4 / 24.8, 0.4 | 2.9 / 0.1, 2.6 | Lima |
...
```

Run it again and nothing is spawned twice: a child spawned by name is not
spawned again, and results already received are only read. Set `HABITAT` to
the `habitat` program if it is not on your `PATH`.

The same calls work from any language or tool that can run a command, such as
a shell script, a CI job or a workflow engine.
