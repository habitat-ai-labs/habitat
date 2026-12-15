# Quickstart

Create an agent with a goal, run it, and look at what it did.

## Create and run

```bash
habitat create notes \
  --goal "Write notes.md with today's date and the output of uname -a" \
  --done "notes.md exists" \
  --mind openrouter/deepseek/deepseek-v4.1-flash-1214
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
habitat init weather --mind openrouter/deepseek/deepseek-v4.1-flash-1214 --allow-domain api.open-meteo.com
# edit weather.md: the goal, how you check it, the prompt
habitat create --from weather.md
habitat run weather
```

See [Defining agents](../guides/defining-agents.md).

## Check the work, not the claim

Add `verify` to a definition and the agent may finish only when your checks
pass: a file exists, a command (your tests) succeeds.

```yaml
verify:
  - file: report.md
  - run: python3 -m unittest -q
```

If the model calls `finish` too early, the run shows `checks failed: ...` and
the agent keeps working. A complete example, an agent that fixes a bug and is
done only when the tests pass: [`examples/fix-issue`](https://github.com/habitat-ai-labs/habitat/tree/main/examples/fix-issue).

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

## Keep it running

The daemon wakes sleeping agents, starts the ones that were cut off, and
stops runs that are stuck. Make it a service of your system, and hear from
your agents:

```bash
habitat service install --with-keys     # starts with your session; reads the keys from ~/.habitat/env
habitat notify --webhook https://hooks.slack.com/services/...   # when an agent finishes or needs you
```

If an agent stops before its goal, `habitat status` says why (`Halted:` or
`Blocked:`) and what to do. See [Lifecycle](../guides/lifecycle.md).

## Next

- Write the agent in a file, with checks: [Defining agents](../guides/defining-agents.md).
- Pick models and fallbacks: [Models](../guides/models.md).
- Give it a new goal, put it to sleep, retire it: [Lifecycle](../guides/lifecycle.md).
- Take it to another machine: [Moving agents](../guides/moving.md).
