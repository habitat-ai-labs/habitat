# Agent loop

The agent loop lets an agent work on its own: its mind chooses tools, the
runner runs them, until the agent says its goal is met.
Code: [`crates/runtime/src/agent.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/runtime/src/agent.rs) and
[`crates/runtime/src/tools.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/runtime/src/tools.rs).

## Defining an agent

Agents are defined by their authors in a Markdown file with an optional
frontmatter; see [agent-definition.md](agent-definition.md).

```powershell
habitat create --from examples/hn-digest.md
habitat run hn-digest
```

## The prompt

Habitat's part of the system prompt is a short, neutral contract about the
runtime (goal and check, tools, budget, recorded steps, memory, `finish`).
The author's definition follows verbatim, then any `AGENTS.md` in the
workspace, then the agent's saved facts. Details in
[agent-definition.md](agent-definition.md#the-system-prompt).

The conversation starts with one user message ("Start working on your goal
now.") and grows with each answer and each tool result.

## Reasoning

`run --reasoning <effort>` (`none`, `minimal`, `low`, `medium`, `high`,
`xhigh`, `max`), or `reasoning:` in the definition, asks the mind to reason
before each answer. It is sent as `reasoning.effort` to OpenRouter and as
`reasoning_effort` to other OpenAI-style providers; Anthropic ignores it for
now. When a provider returns the model's reasoning, it is recorded with the
answer and sent back on later turns, as reasoning models expect after a tool
call.

## The loop

```mermaid
flowchart TD
    A[Think: ask the mind<br/>or replay its recorded answer] --> B{Tool calls?}
    B -- none --> C[Nudge: continue or call finish] --> A
    B -- yes --> D[Act: one step per tool call<br/>run, or replay its recorded result]
    D --> E{finish called?}
    E -- no --> A
    E -- yes --> F[Agent retired]
    A -. step limit or budget .-> G[Stop; run again to continue]
```

- Every answer and every tool call is a step, numbered in order. Step 1 is the
  first answer, step 2 its first tool call, and so on.
- **Limits.** A run stops at its step limit or when its budget is spent.
  The agent is told once, before it gets there, to write what it has and
  call `finish`: when 10 steps are left (for limits of 20 or more), or when
  a fifth of its budget is left. With `max_steps: none` only the budget
  limits it.
- **Loops.** The same tool call with the same result, three times, gets a
  note that it will not change. At five, the run stops (`Looping`), and the
  agent is blocked until it runs again. A call whose result changes, such as
  tests after an edit, is not a loop.
- **Replay.** On a new run, recorded answers and results are replayed and the
  conversation is rebuilt from them, exactly as it was. The first step with no
  result is where real work resumes. An answer interrupted mid-call is asked
  again; a tool interrupted mid-call is resumed by its effect (see
  [runner.md](runner.md)).
- **What changed since.** Before its first new step, a resumed agent is told,
  once, that this is a new run: in a VM, that anything it made outside its
  workspace is gone; and, if it moved since its last step, from which machine
  to which (compiled programs may not run, unfit file names were renamed).
  A fresh start is not told anything.
- **Errors are results.** A tool that fails, or an unknown tool, returns
  `{"error": "..."}` to the model, which can try something else. A model that
  cannot be reached stops the run; running again resumes at that step.
- **Stopping.** The run stops when the agent calls `finish` (the agent is then
  retired and leaves a legacy), when it calls `sleep`, when the budget is spent, or at
  `--max-steps` (default 60, counting steps already in the log). Running again
  with a higher limit continues.

## Tools

| Tool | Effect | What it does |
| --- | --- | --- |
| `web.fetch` | Read | GET a page and return its text, with links kept as `text (url)`, cut at 20,000 characters |
| `file.read` | Read | Read a file from the agent's workspace |
| `file.write` | External | Write a file in the agent's workspace |
| `repo.read`, `repo.grep`, `repo.ls`, `repo.diff`, `repo.log` | Read | Read a git repository at a commit with `git`, on this machine, without checking it out. Only a repository in a folder granted with `read:` or `write:`; any body |
| `shell` | External | Run a command line on the owner's computer, in the workspace. Only with the `shell` grant ([bodies.md](bodies.md)) |
| `browser.show` | External | Open a page in the owner's browser. Only with the `browser` grant |
| `memory.save` | Read | Remember a fact (see [memory.md](memory.md)) |
| `memory.forget` | Read | Forget a fact |
| `sleep` | Read | Sleep until a time; the run ends and continues later (see [lifecycle.md](lifecycle.md)) |
| `agent.spawn` | External | Spawn a child agent. Only with the `spawn` grant; see [lifecycle.md](lifecycle.md#children) |
| `agent.wait` | Read | Sleep until its children end; the run ends like `sleep` |
| `agent.result` | External | Read what its children left, and receive their files and unspent budget |
| `finish` | Read | Declare the goal met, with a summary; the agent retires and leaves a legacy |

The workspace is `<agent folder>/workspace`. File paths must be relative and
cannot use `..`.

`web.fetch` can reach any domain unless the definition sets `allow_domains`
or `run` is given `--allow-domain` (repeatable), which limits it to those
domains and their subdomains. The definition's `tools` limits which tools the
agent is offered; `finish` is always available. The
egress broker will enforce this for every body; today the tools run in the
CLI process on your machine.

## Not built yet

- A browser tool (Chromium in the body).
- Running tools inside a microVM body.
- Asking a human before a risky external action.
