# Agents that spawn agents

One agent can hand work to others: a lead agent spawns a child for each
city, ticket or file, and each child works on its own. Habitat does not ship
an orchestrator or fixed patterns. It gives you the pieces, and you decide
the shape: fan out, a chain, a supervisor, a tree.

Today you spawn children from the command line, by hand or from your own
script. Next come a parent that waits for its children and reads what they
left, and tools so the agent's own mind can spawn them.

## Spawn a child

A parent needs permission to spawn:

```bash
habitat create lead --goal "Weather of three cities" --done "summary.md" \
  --budget 1 --mind openrouter/<vendor>/<model> --allow-domain api.open-meteo.com
habitat grant lead --spawn
```

`--spawn` lets it spawn up to 10 children, two levels deep (its children may
spawn their own, and theirs may not). Change that with `--max-children N`
and `--max-depth N`.

Write one definition for the children, with an input for what changes
between them ([defining agents](defining-agents.md#one-definition-many-agents)):

```markdown
---
name: city
goal: Report the weather of {{city}} for next week
done_when: report.md has seven days for {{city}}
inputs: [city]
budget_usd: 0.3
---
Look up the forecast for {{city}} and write report.md.
```

Then spawn one child per case:

```bash
habitat spawn lead --from city.md --input city=Paris
habitat spawn lead --from city.md --input city=Lima
habitat spawn lead --from city.md --input city=Tokyo
```

```text
Spawned `lead-city-1` (agt_01...) for `lead`, with $0.30 of its budget; `lead` has $0.70 left.
The daemon starts it when there is room (`habitat daemon`), or run it now: habitat run lead-city-1
```

A child is named `PARENT-<definition name>-N` unless you name it:
`habitat spawn lead paris --from city.md --input city=Paris`. Spawning a
name that is already the parent's child does nothing, so a script that
spawns by name can run again safely.

`habitat daemon` starts new children as soon as there is room, side by side
([lifecycle](lifecycle.md)). Without the daemon, run each one with
`habitat run NAME`.

## See the tree

```bash
habitat agents        # same as habitat list
```

```text
lead                             Born
├─ lead-city-1                   Working
├─ lead-city-2                   Working
└─ lead-city-3                   Born
```

`habitat status lead` shows its children and how much it set aside for
them; `habitat log lead` has a `spawned` line for each.

## What a child gets

| | Default | Limit |
| --- | --- | --- |
| Budget | the definition's `budget_usd`, else $1 | what the parent has left; it is set aside from the parent's budget |
| Lifetime | what the parent has left | the same |
| Mind | the definition's, else the parent's | |
| Domains | the definition's, else the parent's | domains the parent reaches |
| Permissions | none: only its workspace | the parent's, or narrower |

Give a child permissions when you spawn it, with the same flags as
`habitat grant`: `--shell`, `--browser`, `--read DIR`, `--write DIR`,
`--secret NAME`, `--mcp NAME` and `--spawn`. Each must be covered by what
the parent holds: a folder inside one the parent may read, read instead of
write, fewer children and at least one level less to spawn. The same holds
for `habitat grant` on a child later, and taking a permission from a parent
takes it from its children too.

The money set aside for a child is no longer the parent's to spend, so the
whole tree never spends more than you gave the first agent.

## Stopping a tree

When a parent retires, meets its goal or reaches the end of its lifetime,
its children stop too, and theirs. A child that is not running retires at
once, with a legacy that says why. A running child retires before its next
step.

```bash
habitat retire lead
```

```text
`lead` is retired. Its legacy: ~/.habitat/agents/lead/legacy.md
`lead-city-1` stopped: its parent `lead` was retired
`lead-city-2` is running; it stops before its next step (its parent `lead` was retired)
```

## Limits for now

- The parent must not be running while you spawn its children.
- A tree moves as a whole or not at all: a parent with children still
  working does not move, nor does a child whose parent lives here.
- Money a child did not spend stays set aside.
