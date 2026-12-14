# Quickstart

Create an agent with a goal, run it, and look at what it did.

## Create and run

```bash
habitat create notes \
  --goal "Write notes.md with today's date and the output of uname -a" \
  --done "notes.md exists" \
  --mind openrouter/deepseek/deepseek-v4.1-flash-1017
habitat run notes
```

Each step appears as it happens: what the agent thought, which tool it used
and how it ended. Your output will differ; it looks like this:

```text
Starting a VM (whpx, 384 MiB, no network)...
  step 1   think            executed  I'll write the file with shell. -> shell ($0.0002)
  step 2   shell            executed  exit 0: date -u > notes.md; uname -a >> notes.md
  step 3   think            executed   -> finish ($0.0003)
  step 4   finish           executed  notes.md has the date and uname output.

Spent on models: $0.0005 of $10.00.
Goal met. `notes` is now retired.
```

When the agent calls `finish`, its goal is met and it retires, leaving a
`legacy.md`.

## Or start from a file

For an agent you will keep, write its definition in a file and keep it in
git with your code:

```bash
habitat init weather --mind openrouter/deepseek/deepseek-v4.1-flash-1017 --allow-domain api.open-meteo.com
# edit weather.md: the goal, how you check it, the prompt
habitat create --from weather.md
habitat run weather
```

See [Defining agents](../guides/defining-agents.md).

## Look at the result

```bash
habitat status notes    # goal, state, mind, spend, permissions
habitat log notes       # every step, in order
```

What the agent produced is in its workspace:
`~/.habitat/agents/notes/workspace/`.

## Stop and resume

Press Ctrl+C during a run, then run it again. It continues from its last
step: earlier steps are replayed from the log and not paid for again.

## Next

- Write the agent in a file: [Defining agents](../guides/defining-agents.md).
- Give it a new goal, put it to sleep, retire it: [Lifecycle](../guides/lifecycle.md).
- Take it to another machine: [Moving agents](../guides/moving.md).
