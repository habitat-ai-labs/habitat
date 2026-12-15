# Concepts

## Mind, body, history, policy and verification

An agent has five parts, and only one of them lasts:

| Part | Answers | In Habitat |
| --- | --- | --- |
| **Mind** | Who thinks? | Any provider, swappable at any time |
| **Body** | Where does it run? | Its own VM by default, or your computer |
| **History** | What has it learned and done? | A folder on disk; the only part that persists |
| **Policy** | What may it do? | Budget, lifetime, tools, domains, grants, what to do when a provider fails |
| **Verification** | How do we know it did it right? | Checks in its definition (`verify`) that must pass before the run ends |

Minds and bodies are replaceable. The history is the agent: move the history
and the agent continues somewhere else, with another model if you like.
Policy and verification are yours, written in its definition and enforced by
Habitat, not left to the model.

## Every step is recorded first

Each answer from the model and each tool call is a **step**. Habitat writes
the intent of a step to the agent's log before acting and the result after.
If the body dies in the middle, the next `habitat run`:

- **replays** steps already recorded, without calling the model or the tool
  again, so nothing is paid twice;
- **re-runs** interrupted reads, which are safe to repeat;
- **does not repeat** interrupted actions with effects outside the agent (a
  shell command, a sent message): the agent is told it may or may not have
  happened and checks first.

Details: [Runner](architecture/runner.md).

## Bounded by design

Every agent is created with:

- a **goal** and a **done condition**: what to achieve and how you check it;
- a **budget** in dollars for model use, enforced before each call;
- a **lifetime** in days.

It works until the goal is met, the budget is spent, or you stop it. With
`verify` in its definition, "the goal is met" is checked by Habitat, not taken
from the model: see [Verifying the goal](guides/defining-agents.md#verifying-the-goal).

## Memory

Long runs would outgrow any model's context. Habitat summarizes older steps
as the conversation grows (the summary is itself a recorded step) and lets
the agent save facts on purpose with `memory.save`. Both move with the
agent. Details: [Memory](architecture/memory.md).

## Lifecycle

An agent is born with a goal, works, can sleep until a time, can be given a
new goal (a new chapter), can move to another machine, and retires when its
goal is met or you retire it, leaving a legacy: what it did, spent and
learned. See [Lifecycle](guides/lifecycle.md).

## Infrastructure, not an agent

Habitat does not decide how your agent behaves. Its own prompt is neutral and
minimal: the goal, the budget, where it runs, the tools. Everything else is
your definition. See [Defining agents](guides/defining-agents.md).
