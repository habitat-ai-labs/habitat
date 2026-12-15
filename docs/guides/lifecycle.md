# Lifecycle

## Watch and steer

| Command | Use |
| --- | --- |
| `habitat list` | All agents, their state and wake time; children under their parent ([agents that spawn agents](orchestration.md)) |
| `habitat status NAME` | Goal, state, mind, definition, grants, spend |
| `habitat log NAME` | Every step; `--json` for raw entries |
| `habitat memory NAME` | Facts it saved and its latest summary |

Stop a run with Ctrl+C at any time; `habitat run NAME` continues it.

## Sleep

```bash
habitat sleep NAME --until 2h --reason "waiting for the build"
habitat wake NAME
```

`--until` takes a duration (`30m`, `2h`, `3d`, `1w`), a date or an RFC 3339
time. The agent can also sleep itself with its `sleep` tool. `run` refuses
to start a sleeping agent before its wake time and wakes it after.

## Wake on time: the daemon

`habitat daemon` keeps agents on schedule. Every minute it:

- **wakes and runs** sleeping agents whose wake time has come, several at
  once, each with its own mind and body;
- **starts** children that agents spawned ([agents that spawn agents](orchestration.md));
- **retires** agents whose lifetime is over, leaving their legacy.

```bash
habitat daemon                   # runs until Ctrl+C
habitat daemon --interval 300    # check every 5 minutes
habitat daemon --once            # one check, for cron or Task Scheduler
habitat daemon --max-parallel 2  # at most two agents at once
```

It runs as many agents at once as fit in half of this machine's memory, each
counted at its VM's size (384 MiB, 1024 MiB with a browser, plus QEMU); the
rest wait their turn, oldest wake time first. Each run is its own
`habitat run` process, so one that fails does not stop the others, and its
output goes to `run.log` in the agent's folder. What the daemon did goes to
the terminal and to `daemon.log` in the Habitat home.
An agent never runs twice at once: if you run one yourself while the daemon
is running it, the second run is refused.

### Start it with your session

Make the daemon a service of your system: it starts when you log in, runs in
the background with no window, and starts again if it stops. No administrator
is needed.

```bash
habitat service install --with-keys   # register it and start it now
habitat service status                # registered? running? its last lines
habitat service uninstall             # stop it and remove it
```

| System | What `install` does |
| --- | --- |
| Linux | A systemd user service, `~/.config/systemd/user/habitat.service`; with lingering, it keeps running after you log out (`sudo loginctl enable-linger $USER` if `install` could not turn it on). Output: `journalctl --user -u habitat` |
| macOS | A launchd agent, `~/Library/LaunchAgents/ai.habitat.daemon.plist` |
| Windows | An entry in your Run key: at sign-in it starts the daemon with no window |

A service does not see the variables of the terminal you installed it from,
so the daemon reads the model keys from `env` in Habitat's home
(`~/.habitat/env`): `NAME=value` lines, readable only by you.
`--with-keys` copies the ones set in this terminal (`OPENROUTER_API_KEY`,
`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENAI_BASE_URL`, `FIREWORKS_API_KEY`,
`OLLAMA_HOST`); edit the file for others, such as your secrets' variables.
Variables the daemon already has win over the file.

The service runs the `habitat` you installed it with, by the path in your
PATH (so a Homebrew upgrade keeps working). Only one daemon runs per Habitat
home: a second one, from a terminal or cron, says so and does nothing.

Without systemd for your user (WSL without systemd, a container), run
`habitat daemon --once` from cron every few minutes instead.

## Lifetime

Every agent has a lifetime of `ttl_days` (30 by default), counted from its
birth or from its last new goal. `habitat status` shows when it ends
(`Ends:`). When it ends before the goal is met, the agent retires on its next
run or daemon check, and its legacy says so. `habitat mutate` gives it a new
goal and a new lifetime; `--ttl-days` changes its length.

## A new goal, or more budget

```bash
habitat mutate NAME --goal "..." --done "..." --add-budget 2
habitat mutate NAME --from next.md     # new goal and prompt together
habitat mutate NAME --add-budget 2     # same goal, more budget
```

With only `--add-budget` or `--ttl-days`, the agent keeps its goal and its
lifetime start; if it was blocked for its budget, `habitat wake NAME` lets it
go on.

## Halted runs

A run that stops before the goal leaves the reason in the agent's history and
in `habitat status` and `habitat list`:

- `retrying`: it failed for a reason that may pass, and the daemon runs it
  again at the time shown (after 1 minute, doubling with each failure in a
  row, at most an hour). See [When a provider fails](models.md#when-a-provider-fails).
- `blocked`: it needs you: more budget, a key, its checks, its step limit, or
  8 failed runs in a row. `habitat status` says what to do; `habitat wake NAME`
  lets it go on.

Two cases need no one to notice:

- **A run cut off.** If the process or the machine stops in the middle of a
  run (a crash, a reboot, Ctrl+C), the agent shows `its last run was cut off`
  and the daemon runs it again at its next check. It resumes from its last
  recorded step, so nothing is done twice.
- **A run stuck.** The daemon stops a run that writes nothing to its history or
  its output for 30 minutes (`habitat daemon --stall-minutes N`), longer than
  any step may take, and the agent tries again later.

`habitat status` shows `Running` while a run is under way, in any terminal or
the daemon.

## Being told

Rather than checking `habitat status`, have Habitat tell you when an agent
meets its goal, is blocked or stops:

```bash
habitat notify --webhook https://hooks.slack.com/services/...   # Slack, Discord, any JSON POST
habitat notify --command "notify-send Habitat \"$HABITAT_TEXT\""   # or a command on this machine
habitat notify --on finished,blocked,stopped,retrying             # which events (default: all but retrying)
habitat notify --test                                             # send one now
habitat notify --off
```

Each event is a JSON object with `event`, `agent`, `text` (the message, also
in `content` for Discord), `machine` and `at`. A command receives it on its
input and in `HABITAT_EVENT`, `HABITAT_AGENT` and `HABITAT_TEXT`. The settings
live in `notify.json` in Habitat's home, on this machine only: they are yours,
not the agent's, so no definition can send its news elsewhere. A webhook that
fails is a note in the run's output; the run itself is not affected.

The agent starts a new chapter: its memory, facts and files stay, and its
next conversation starts from what it left. A retired agent comes back to
work.

## Retirement and legacy

An agent retires when it calls `finish` (its goal is met) or when you retire
it:

```bash
habitat retire NAME --reason "No longer needed"
```

It leaves `legacy.md` in its folder: its goal, how it ended, what it spent,
what it remembered and the files it produced. Its grants are dropped.

Details: [Lifecycle architecture](../architecture/lifecycle.md).
