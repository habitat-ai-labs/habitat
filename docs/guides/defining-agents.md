# Defining agents

An agent is defined in Markdown: settings in the frontmatter on top, the
prompt you write below. Habitat adds only facts (date, goal, budget, where it
runs, its tools), never behavior.

```markdown
---
name: hn-digest
description: Daily digest of the top Hacker News stories
mind: openrouter/deepseek/deepseek-v4.1-flash-1017
goal: Summarize today's top 5 stories on https://news.ycombinator.com
done_when: report.md has, for each story, a title, links and a summary
budget_usd: 1
ttl_days: 1
tools: [web.fetch, file.write, file.read, memory.save]
reasoning: medium
---
# Role

You are a tech news analyst writing for busy engineers.
```

```bash
habitat create --from hn-digest.md
habitat run hn-digest
```

`habitat init NAME` writes a file like this one to start from, with every
common setting explained. Keep it in git next to your code.

Flags given to `create` win over the file.

## Settings

| Key | Meaning |
| --- | --- |
| `name`, `description` | Name (a-z, 0-9, `-`, `_`, up to 64) and a one-line description |
| `mind` | Default model, for example `openrouter/<vendor>/<model>`, or several in order of preference: `[a, b]` (see [Models](models.md#several-minds-in-order)) |
| `goal`, `done_when` | What to achieve, and how you will check it. Fixed at creation; change them with `mutate` |
| `budget_usd`, `ttl_days` | Spend limit (default 10) and lifetime (default 30) |
| `tools` | Tools it may use; all if omitted. `finish` is always available. `mcp.SERVER` allows all of a granted [MCP server](mcp.md)'s tools |
| `allow_domains` | Domains it may reach; `*` or omitted means any. Also set with `--allow-domain` on `create` and `set`; they travel with the agent |
| `body` | `vm` (default) or `host` |
| `browser` | `lightpanda` (in its VM) or `cdp:wss://...`; see [Browsers](browsers.md) |
| `cpu` | Virtual CPUs for VM agents (1-64, default 2). Override with --cpu. |
| `memory` | Memory for its VM in MiB (default 384, or 1024 with `lightpanda`) |
| `reasoning` | Reasoning effort: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` |
| `privacy` | `zdr` or `no-training`: asked of OpenRouter on every call ([models](models.md#privacy-and-routing)) |
| `provider` | OpenRouter routing preferences, a JSON object (`order`, `only`, `ignore`, ...) |
| `compact_at` | Summarize older steps past this many tokens |
| `context_window` | The model's context window, for providers that do not publish it |
| `max_steps` | Stop after this many steps per run (default 60); `none` for no step limit, only the budget (300 with a mind that costs nothing) |
| `max_tokens` | The most tokens one answer may have (default: what the model allows, up to 16384) |
| `price_in`, `price_out` | The model's price in US dollars per million input and output tokens, for providers that do not report each call's cost (0 for a free local model). Without them, such calls are counted at $15 and $75 |
| `inputs` | Names of the values it is created with, written `{{name}}` in its goal, done condition or prompt (see below) |
| `exports` | For a child agent: files or folders in its workspace that its parent receives when it ends ([agents that spawn agents](orchestration.md)) |
| `verify` | Checks that must pass before the run ends: `file: PATH`, `run: COMMAND`, `schema: PATH` (see below) |
| `verify_attempts` | How many times in a row the checks may fail before it is blocked (default 3) |
| `output_schema` | The JSON Schema a `schema:` check holds a file to, as block text (see below) |

Unknown keys are an error, so typos do not pass silently. Full format:
[Agent definition](../architecture/agent-definition.md).

## Verifying the goal

`done_when` tells the model what "done" means; `verify` lets Habitat check it.
When the agent calls `finish`, Habitat runs the checks; the run ends only if
they all pass.

```yaml
verify:
  - file: report.md            # exists in the workspace and is not empty
  - run: python3 -m pytest -q  # exits with 0
verify_attempts: 3
```

- `file: PATH` is relative to the workspace.
- `run: COMMAND` runs where the agent runs, from its workspace: in its VM, or
  on your computer with the `shell` grant (`habitat grant NAME --shell`), up to
  5 minutes.
- When a check fails, the agent is told which one and why (for a command, its
  last lines of output) and keeps working. The agent sees the checks in the
  `finish` tool, so it knows what will be checked.
- After `verify_attempts` failed `finish` calls in a row, the run stops and the
  agent is blocked: `habitat status` says why. Look at its work (`habitat log
  NAME`, its workspace), then `habitat wake NAME` gives it as many tries again,
  or change the checks with `habitat set NAME --from FILE`.
- Each result is recorded in its history like any step, so a resumed run does
  not check again what was already checked.

Checks run after the model's work, so they are as strong as you write them: a
test suite says more than a file that exists.

### A JSON result with a fixed shape

When another program reads what the agent writes, hold the file to a
[JSON Schema](https://json-schema.org/). The schema lives in the definition,
where the agent can't change it:

```yaml
verify:
  - schema: findings.json
output_schema: |
  {
    "type": "object",
    "required": ["findings"],
    "properties": {
      "findings": {
        "type": "array",
        "items": {
          "type": "object",
          "required": ["file", "line", "severity", "what"],
          "properties": {
            "file": {"type": "string"},
            "line": {"type": "integer", "minimum": 1},
            "severity": {"enum": ["high", "medium", "low"]},
            "what": {"type": "string"}
          }
        }
      }
    }
  }
```

- `schema: PATH` passes when the file is valid JSON and matches
  `output_schema`. A `schema:` check without `output_schema` is an error.
- The agent sees the schema in the `finish` tool. When the file does not
  match, it is told where and why (`at /findings/0/severity: "urgent" is not
  one of ...`, up to 10 errors) and fixes it.
- Habitat checks the schema itself when the agent is created and before each
  run. Schemas can't load other files or URLs (`$ref` only within the
  schema).

## AGENTS.md

A plain [AGENTS.md](https://agents.md) works as a definition: pass the goal
with flags.

```bash
habitat create helper --from AGENTS.md --goal "..." --done "..."
```

An `AGENTS.md` inside the agent's workspace is read as project context on
every run, as other agent tools do.

## Tools

| Tool | What it does |
| --- | --- |
| `web.fetch` | Reads a web page as text, keeping its links |
| `file.read`, `file.write` | Reads and writes files in its workspace |
| `repo.read`, `repo.grep`, `repo.ls`, `repo.diff`, `repo.log` | Reads a git repository at any commit without checking it out; only a repository in a folder you granted ([Reading code](bodies.md#reading-a-git-repository)) |
| `shell` | Runs commands: in its VM, or on your computer with your grant |
| `memory.save`, `memory.forget` | Keeps or drops facts to remember |
| `sleep` | Sleeps until a time |
| `agent.spawn`, `agent.wait`, `agent.result` | Spawn child agents, sleep until they end, read what they left; only with `habitat grant NAME --spawn` ([agents that spawn agents](orchestration.md)) |
| `finish` | Declares the goal met; the agent retires |
| `browser.navigate`, `browser.read`, `browser.click`, `browser.type` | Drive a real browser, when the agent has one ([Browsers](browsers.md)) |
| `browser.show` | Opens a page in your own browser (host only, with your grant) |

## Changing a definition

```bash
habitat set hn-digest --from hn-digest.md    # new prompt, same goal
habitat set hn-digest --mind anthropic/claude-sonnet-5-5
habitat mutate hn-digest --from show-hn.md   # new goal and prompt together
```

Every change is kept in the agent's log.

## One definition, many agents

A definition can name the values each agent is created with, and use them as
`{{name}}`:

```markdown
---
name: support
inputs: [ticket, customer]
goal: Answer ticket {{ticket}} for {{customer}}
done_when: reply-{{ticket}}.md is written
---
Be kind to {{customer}}.
```

```bash
habitat create support-1234 --from support.md --input ticket=1234 --input customer=Acme
habitat create support-1235 --from support.md --input ticket=1235 --input customer=Globex
```

Each agent has its own history, budget and lifetime. Its values are filled in
when it is created, shown to it in its prompt, listed by `habitat status`, and
travel with it. A missing value, or one the definition does not list, stops
`create` before anything is made. Placeholders that are not input names, such
as `{{secret:github}}`, are left as they are. `--input` also fills `--goal`
and `--done` given as flags.

