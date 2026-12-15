# Habitat AI

**Agents that outlive their machines.**

Habitat is an open-source runtime for AI agents that run for minutes or for
weeks, on any model. Each agent lives in a portable history, so it survives
failures, keeps to its budget and moves between your laptop and your own
servers without losing its memory, its work or its sessions.

> **Status: developer preview.** It installs on Windows, macOS and Linux
> (x86-64 and ARM64), runs agents in VMs of their own and resumes them after a
> crash. Commands and formats may still change. Try it, and tell us what
> breaks: [open an issue](https://github.com/habitat-ai-labs/habitat/issues).

## The idea

An agent has five parts:

| Part | Answers | In Habitat |
| --- | --- | --- |
| **Mind** | Who thinks? | Any API (Claude, OpenAI, OpenRouter) or a local model (Ollama, llama.cpp), several in order of preference. Swappable per task. |
| **Body** | Where does it run? | An isolated VM with a shell and a browser on your computer (or the computer itself, if you allow it). Servers and the cloud are next. Disposable. |
| **History** | What has it learned and done? | An append-only log, layered memory, identity and secret references. Portable, encrypted when it moves, and the only thing that persists. |
| **Policy** | What may it do? | A budget that an answer cannot overrun, a lifetime, the tools, domains and permissions you grant, and what happens when a provider fails. |
| **Verification** | How do we know it did it right? | Checks you write (a file exists, the tests pass) that must pass before the run ends. The model's word is not enough. |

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
habitat move hn-digest --to ssh://my-server  # encrypted, over SSH; resumes there, memory intact
habitat retire hn-digest                   # leaves legacy.md
```

## Design principles

- **Neutral.** Any model, any machine. The history is plain files you own.
- **Isolated by default.** Every agent runs in a VM of its own, with no network card. Its traffic goes through an egress broker that allows only the domains you list and logs every request.
- **Secrets never reach the agent.** The definition names a secret; the broker fills it into requests to that secret's domains, and the agent never sees the value.
- **Bounded.** Every agent has a goal, a done condition, a budget and a lifetime. An answer that takes spending past the budget is kept, but its actions do not run.
- **Open format.** The history format is a public, versioned spec so others can implement it.

## Status

Built:

- [x] Agents defined in Markdown with frontmatter; `AGENTS.md` supported
- [x] Agent loop: the mind chooses tools until the goal is met; working memory summarized as it grows, and facts the agent saves on purpose
- [x] Resumes from the last committed step after a crash or a lost body
- [x] Lifecycle: `create`, `run`, `sleep`, `wake`, `mutate`, `retire` with a legacy, `move` and `import` with encrypted bundles (passphrase or post-quantum keys), and `habitat daemon` to wake agents on time and end their lifetimes
- [x] Minds: Anthropic, OpenAI, OpenRouter, Fireworks, Ollama and any OpenAI-compatible API with tool use
- [x] Bodies: `vm`, its own VM (QEMU with WHPX, KVM or HVF; Ubuntu with Python, curl, git; 384 MiB), and `host`, on your computer, with permissions you grant
- [x] VMs on x86-64 and ARM64: Windows, Linux, Intel and Apple silicon Macs, Raspberry Pi 4 and 5
- [x] Egress broker: allowed domains, secrets filled in without the agent seeing them, a log of every request
- [x] Pluggable browsers over CDP: Lightpanda in the VM, or any remote browser (Kernel, Browserbase, your Chromium)
- [x] Installers: PowerShell and shell scripts, Homebrew, pip; `habitat setup` installs QEMU and the VM image
- [x] Move an agent to another machine over SSH in one command
- [x] MCP servers: local or remote, imported from Claude Code's `.mcp.json`, granted per agent
- [x] Reliability: checks that must pass before an agent finishes, a strict budget, retries when a provider fails, runs cut off or stuck run again, and notifications (webhook or command) when an agent finishes or needs you
- [x] The daemon as a service of your system (`habitat service install`): systemd, launchd or a Windows sign-in entry

Next:

- [ ] Remote body: any Linux server over SSH, then a hosted cloud
- [ ] Browser: screenshots, approval before irreversible clicks, saved sessions
- [ ] libkrun: faster VMs on macOS and Linux, with nothing else to install
- [ ] History stored in any S3-compatible bucket
- [ ] Bring the agent you already have: wrap any process (for example Claude Code in headless mode); Python and TypeScript SDKs; adapters for the Claude Agent SDK and LangGraph
- [ ] winget and npm

## Repository layout

```text
crates/
  core/      history types: log, goal, lifecycle, secret references
  runtime/   runs an agent in a body and resumes it from its log
  minds/     model adapters: Anthropic, OpenAI, OpenRouter, Fireworks, Ollama
  bodies/    body adapters and capability manifests
  broker/    egress policy and secret resolution
  cli/       the `habitat` command (published as `habitat-ai`)
  guest/     the program Habitat runs inside each VM
images/      builds the VMs' Linux image
examples/    agent definitions you can run, and orchestration recipes
docs/        documentation and the history format spec (docs/spec)
packages/    PyPI (and, later, npm) packages
packaging/   the Homebrew formula generator
```

## Contributing

We would love your feedback, especially if you already run long-lived agents.
See [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: see [SECURITY.md](SECURITY.md).

## License

[Apache License 2.0](LICENSE)
