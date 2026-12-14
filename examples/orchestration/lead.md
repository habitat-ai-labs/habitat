---
name: weather-lead
description: Compares the weather in several cities by spawning one child per city
goal: Compare the weather in {{cities}} from {{start}} to {{end}}
done_when: summary.md compares every city day by day, with numbers taken from their reports
inputs: [cities, start, end]
budget_usd: 0.5
ttl_days: 2
allow_domains: [open-meteo.com]
tools: [agent.spawn, agent.wait, agent.result, file.read, file.write]
reasoning: low
---
Do not look up the weather yourself: your children do.

1. For each city in "{{cities}}", call agent.spawn with the definition
   `city.md` from your workspace, a short lowercase name for the child (the
   city's name), and the inputs `city`, `start` ({{start}}) and `end` ({{end}}).
   Spawn them all in one answer.
2. Call agent.wait. You sleep until they end.
3. When you wake up, read children/<name>/report.md for each city.
4. Write summary.md in one go: a table with one row per day and, for each
   city, its maximum, minimum and rain; then which city is warmest and which
   is rainiest each day, and three lines of conclusion. Use only numbers from
   the reports. Then finish.
