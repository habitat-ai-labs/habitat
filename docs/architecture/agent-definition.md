# Agent definition

Habitat runs agents; it does not write them. An agent is defined by its
author in one Markdown file: a frontmatter with the settings Habitat
enforces, and a body with the author's prompt, used verbatim.
Code: [`crates/core/src/definition.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/core/src/definition.rs).

## The file

```markdown
---
name: news
description: Daily tech news digest
mind: openrouter/deepseek/deepseek-v4.1-flash-1017
goal: Summarize today's top 5 stories on https://news.ycombinator.com
done_when: report.md has, for each story, title, link, a 3-5 sentence summary and the main discussion points
budget_usd: 1
ttl_days: 30
tools: [web.fetch, file.write, file.read]
allow_domains: ["*"]
reasoning: medium
---
# Role
You are a tech news analyst writing for busy engineers.

# Definition of done
- Each summary is based on the article itself, not its title.
```

```powershell
habitat create --from news.md
habitat run news
```

### Frontmatter

All keys are optional in the file, but an agent needs a name, a goal and a
done condition, from the file or from flags. Flags win over the file.

| Key | Meaning | Default | Can change later |
| --- | --- | --- | --- |
| `name` | Agent name (`a-z`, `0-9`, `-`, `_`) | from the command | no |
| `description` | One line shown by `status` | none | yes |
| `mind` | `provider/model`, or a list tried in order when one fails | none | yes |
| `goal` | What the agent is for | required | no |
| `done_when` | How its owner checks the goal is met | required | no |
| `budget_usd` | Total spend on models | 10 | no |
| `ttl_days` | Lifetime | 30 | no |
| `tools` | Tools it may use; `finish` is always allowed | all | yes |
| `allow_domains` | Domains it may reach; `"*"` for any. `create`/`set --allow-domain` write it | any | yes |
| `reasoning` | `none` to `max` | provider default | yes |
| `privacy` | `zdr` (zero data retention, no training) or `no-training`; merged into `provider`, and it wins | none | yes |
| `provider` | JSON object sent as OpenRouter's `provider` ([privacy and routing](../guides/models.md#privacy-and-routing)) | none | yes |
| `body` | `vm` or `host` | `vm` | yes |
| `browser` | `lightpanda` or `cdp:ws(s)://...` | none | yes |
| `cpu` | Virtual CPUs for its VM (1 to 64) | 2 | yes |
| `memory` | Memory for its VM, in MiB (256 to 65536) | 384, or 1024 with `lightpanda` | yes |
| `compact_at` | Tokens before older steps are summarized | from the model, see [memory.md](memory.md) | yes |
| `context_window` | The mind's context window, for providers that do not publish it | from the provider | yes |
| `max_steps` | Step limit per run, or `none`: only the budget, and 300 for a mind that costs nothing | 60 | yes |
| `max_tokens` | The most tokens one answer may have (256 or more) | what the model allows, up to 16384; 8192 when unknown | yes |
| `inputs` | Names of the values it is created with (`--input name=value`), used as `{{name}}` | none | no: fixed at creation |
| `exports` | Files or folders in its workspace its parent receives when it ends, under `children/<name>/` ([agents that spawn agents](../guides/orchestration.md)) | none (only its legacy) | yes |
| `price_in`, `price_out` | Dollars per million input and output tokens, for providers that do not report each call's cost (0 or more) | counted at $15 and $75 | yes |
| `verify` | Checks run when it calls `finish`: `file: PATH` (in the workspace, not empty), `run: COMMAND` (exits with 0, in its body) or `schema: PATH` (JSON matching `output_schema`) ([verifying the goal](../guides/defining-agents.md#verifying-the-goal)) | none: `finish` ends the run | yes |
| `verify_attempts` | Failed `finish` calls in a row before it is blocked (1 or more) | 3 | yes |
| `output_schema` | JSON Schema, as block text, for `schema:` checks ([a JSON result with a fixed shape](../guides/defining-agents.md#a-json-result-with-a-fixed-shape)) | none | yes |

The parser supports the YAML these files need: `key: value`, quoted strings,
numbers, `[a, b]` and `- a` lists, `|` and `>` blocks, and `#` comments.
Unknown keys are an error, so a typo does not go unnoticed.

Goal, done condition, budget and lifetime are fixed: a bounded agent must not
move its own finish line. Only its owner changes them, with `habitat mutate`
(see [lifecycle.md](lifecycle.md)), which can take a new definition with
`--from` so goal and prompt change together.

### Body

Everything after the frontmatter is the author's prompt. Habitat adds it to
the system prompt under "Agent definition" without changing it. Put the
agent's role, context, method, definition of done, examples and output
format here.

A file without frontmatter is all body, so a plain `AGENTS.md` can define an
agent; pass the name, goal and done condition as flags.

## Updating

```powershell
habitat set news --from news.md
```

The full file is recorded in the log as a new `instructions` record, with its
digest in the manifest, so the history shows which definition the agent had
at every step. Changes apply to new steps only.

## The system prompt

Habitat's part of the prompt is short and neutral. It states facts about the
runtime and gives no advice about the work:

1. The agent's name and today's date (UTC).
2. Goal and done condition.
3. Runtime: steps are recorded and resumed, the workspace, the budget and
   what is left, that old steps may be summarized (and that saved facts stay,
   if the agent has `memory.save`), and that `finish` ends its life.
4. Its tools, as allowed by the definition.
5. **Agent definition**: the body, verbatim.
6. **Project context (AGENTS.md)**: see below.
7. **What you remember**: its saved facts.

## AGENTS.md

[AGENTS.md](https://agents.md) is the open format many coding agents read for
project context. If the agent's workspace has an `AGENTS.md`, Habitat loads
it on every run under "Project context (AGENTS.md)", after the agent's own
definition. It is read fresh each run, so it can change between runs.

## Not built yet

- Nested `AGENTS.md` files in subfolders (the closest one wins).
- A workspace that is a folder of your own project instead of the agent's
  private folder.
- Definitions that pin a mind per purpose (for example a cheaper mind for
  summaries).
