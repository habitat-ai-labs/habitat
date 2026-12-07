# Habitat AI

**Agents that outlive their machines.**

Habitat is an open-source runtime that lets any AI agent live in a portable
history and move between your laptop, your own servers and any cloud, without
losing its memory, its work or its sessions.

> **Status: pre-alpha.** Nothing here is ready to use yet. We are designing in
> the open. Read the [history format draft](docs/spec/history-v0.md), open an issue,
> or star the repo to follow along.

## The idea

An agent has three parts:

| Part | What it is | In Habitat |
| --- | --- | --- |
| **Mind** | The model that thinks | Any API (Claude, OpenAI, OpenRouter) or a local model (Ollama, llama.cpp). Swappable per task. |
| **Body** | Where the agent executes | An isolated microVM with a shell and a browser, on your laptop, a server or the cloud. Disposable. |
| **History** | Who the agent is and what it has done | An append-only log, layered memory, identity and secret references. Encrypted, portable, and the only thing that persists. |

Because the history lives apart from the body, an agent can:

- **Survive** losing its machine and resume from its last step.
- **Move** to a bigger body with one command and keep working.
- **Sleep** for days without holding any compute, then wake on a schedule or event.
- **Retire** when its goal is met, leaving a readable legacy and revoking its secrets.

## Install

```powershell
irm https://habitat-ai-labs.github.io/habitat/install.ps1 | iex       # Windows
```

```bash
brew install habitat-ai-labs/tap/habitat && habitat setup             # macOS (Homebrew)
curl -fsSL https://habitat-ai-labs.github.io/habitat/install.sh | sh  # macOS, Linux
pipx install habitat-ai && habitat setup                              # or with Python
```

Then `habitat bodies` shows what your machine can run. Details and building
from source: [Installation](https://habitat-ai-labs.github.io/habitat/getting-started/installation/).

## What it looks like

Documentation: **https://habitat-ai-labs.github.io/habitat/** (sources in [docs/](docs/)).

You write the agent in Markdown: the settings Habitat enforces in the
frontmatter, your prompt in the body. Habitat runs it.

```markdown
---
name: hn-digest
mind: openrouter/deepseek/deepseek-v4.1-flash-1017
goal: Summarize today's top 5 stories on https://news.ycombinator.com
done_when: report.md has a real summary and the main discussion points of each story
budget_usd: 1
tools: [web.fetch, file.write, file.read]
---
# Role
You are a tech news analyst writing for busy engineers. ...
```

```bash
habitat create --from hn-digest.md
habitat run hn-digest                      # crash it, run again: it resumes
habitat memory hn-digest
```

Its whole life:

```bash
habitat sleep hn-digest --until 1d         # or the agent sleeps itself
habitat mutate hn-digest --goal "..." --done "..."   # a new goal; memory stays
habitat move hn-digest --to hn.habitat     # encrypted; then on another machine:
habitat import hn.habitat                  # resumes there, memory intact
habitat retire hn-digest                   # leaves legacy.md
```

Bring the agent you already have: Habitat wraps any process (for example
Claude Code in headless mode), and offers Python and TypeScript SDKs plus
adapters for frameworks such as the Claude Agent SDK and LangGraph.

## Design principles

- **Neutral.** Runs on your machine, your servers or any cloud. Stores history in any S3-compatible bucket.
- **Isolated by default.** Every body is a microVM. All network traffic goes through an egress broker with an allow-list.
- **Secrets never touch the disk.** The history holds references like `secret://github/token`; the broker injects values per request.
- **Bounded.** Every agent has a goal, a done condition, a budget and a lifetime.
- **Open format.** The history format is a public, versioned spec so others can implement it.

## Roadmap to v0.1 (developer preview)

- [ ] History format v0: log, layered memory, identity, encrypted and versioned (log, identity and memory done)
- [x] Runner that resumes from the last committed step after losing its body
- [x] Bodies: `host` (on your computer, with grants) and `vm` (its own VM with Python, curl, git and the Lightpanda browser)
- [x] Pluggable browsers over CDP: Lightpanda in the VM, or any remote browser (Kernel, Browserbase, your Chromium)
- [ ] Remote body: any Linux server over SSH
- [x] Agent loop: the mind chooses tools (`web.fetch`, `file.read`, `file.write`, `finish`) until the goal is met
- [x] Memory: working memory summarized as it grows, and facts the agent saves on purpose
- [x] Agents defined in Markdown with frontmatter; AGENTS.md supported
- [x] Lifecycle: `create`, `run`, `sleep`, `wake`, `mutate`, `retire` with a legacy, `move` and `import` with encrypted bundles, and `habitat daemon` to wake agents on time and end their lifetimes
- [x] Minds: Anthropic, OpenAI, OpenRouter, Fireworks, Ollama and any OpenAI-compatible API with tool use
- [x] Egress broker: allowed domains, secrets filled in without the agent seeing them, a log of every request
- [ ] Claude Agent SDK adapter

Platforms for v0.1: macOS on Apple Silicon and Linux with KVM. Windows 11 is
experimental.

## Repository layout

```text
crates/
  core/      history types: log, goal, lifecycle, secret references
  runtime/   runs an agent in a body and resumes it from its log
  minds/     model adapters: Anthropic, OpenAI, OpenRouter, Fireworks, Ollama
  bodies/    body adapters and capability manifests
  broker/    egress policy and secret resolution
  cli/       the `habitat` command (published as `habitat-ai`)
spec/        the history format specification
examples/    agent definitions you can run
docs/        how things work and why we decided them
packages/    npm and PyPI distribution packages
```

## Contributing

We would love your feedback, especially if you already run long-lived agents.
See [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: see [SECURITY.md](SECURITY.md).

## License

[Apache License 2.0](LICENSE)
