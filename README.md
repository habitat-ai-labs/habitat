# Habitat

**Run AI agents on any model, on your own machines, and trust them to finish.**

Habitat is a free, open-source runtime for AI agents. You write an agent in
Markdown and pick any model; Habitat runs it in a VM of its own on your
laptop or server, keeps it within the budget and permissions you set,
resumes it after any crash without repeating work, and lets it finish only
when your checks pass.

It is infrastructure, not an agent framework: it does not decide how your
agent thinks. It gives every agent the same five parts, and keeps the rules.

## Five parts of an agent

| Part | Answers | In Habitat |
| --- | --- | --- |
| **Mind** | Who thinks? | Any model: Anthropic, OpenAI, OpenRouter, Fireworks, Ollama, or any OpenAI-compatible API (vLLM, LM Studio, your company's gateway). Several in order of preference, so one that is down hands over to the next. Change it in the middle of an agent's life. |
| **Body** | Where does it run? | Its own Linux VM on your computer (Windows, macOS, Linux; x86-64 and ARM), with a shell and a browser and no network unless you allow it. Or your computer itself, with only the permissions you grant. Disposable. |
| **History** | What has it learned and done? | Every step written down before and after it happens: an agent that is stopped resumes from its last step, without paying for a model answer twice or repeating an action. Memory, files and a legacy when it ends. Moves, encrypted, to another machine. |
| **Policy** | What may it do? | A budget no answer can overrun, a lifetime, its tools, the domains it may reach, the folders and secrets you grant (it never sees a secret's value), and what happens when a provider fails or a run gets stuck. |
| **Verification** | How do we know it did it right? | Checks you write, such as "the tests pass" or "report.md exists", run by Habitat when the agent says it is done. Until they pass, it is not done. |

The history is the agent. Minds and bodies come and go; policy and
verification are yours, written in the agent's definition and enforced by
Habitat, not left to the model.

## Why

Agents are easy to start and hard to trust. They stop halfway when a machine
sleeps or a provider returns an error; they spend more than you meant; they
say "done" when they are not; and they tie you to one vendor. Habitat is for
people and teams who run agents for minutes or for weeks, on the models they
choose, on machines they control, and want them to be dependable.

## A first look

An agent that fixes a reported bug, and is done only when the project's tests
pass ([`examples/fix-issue`](examples/fix-issue)):

```markdown
---
name: fix-issue
goal: Fix the bug described in ISSUE.md, in durations.py
done_when: The tests pass, the tests are unchanged, and CHANGES.md explains the fix
mind: openrouter/deepseek/deepseek-v4.1-flash-1214
budget_usd: 0.5
tools: [shell, file.read, file.write]
verify:
  - file: CHANGES.md
  - run: python3 -m unittest -q test_durations
---
# Role
You are a careful maintainer of a small Python library. ...
```

```bash
habitat create --from fix-issue.md
habitat run fix-issue
```

```text
Starting a VM (whpx, 384 MiB, no network)...
  step 1   think            executed  I'll start by reading the relevant files. -> file.read ...
  step 6   shell            executed  exit 0: python3 -m unittest -v test_durations ...
  step 8   file.write       executed  durations.py
  ...
  step 16  finish           executed  Fixed `parse` in durations.py. ...

Spent on models: $0.0013 of $0.50.
Checks passed: CHANGES.md exists; `python3 -m unittest -q test_durations` passes.
Goal met. `fix-issue` is now retired.
```

Press Ctrl+C in the middle and run it again, or let the daemon do it: it
continues from its last step. Then the rest of its life:

```bash
habitat status fix-issue                   # state, spend, checks, why it stopped if it did
habitat log fix-issue                      # every step, in order
habitat sleep my-agent --until 1d          # or the agent sleeps itself
habitat mutate my-agent --goal "..." --done "..."   # a new goal; memory stays
habitat move my-agent --to ssh://my-server # encrypted, over SSH; it resumes there
habitat service install --with-keys        # the daemon starts with your session
habitat notify --webhook https://hooks.slack.com/...   # hear when one finishes or needs you
```

## Install

```powershell
irm https://habitat-ai-labs.github.io/habitat/install.ps1 | iex       # Windows
```

```bash
brew install habitat-ai-labs/tap/habitat && habitat setup             # macOS (Homebrew)
curl -fsSL https://habitat-ai-labs.github.io/habitat/install.sh | sh  # macOS, Linux
pipx install habitat-ai && habitat setup                              # or with Python
```

`habitat setup` installs what VMs need (QEMU, the hypervisor) and the VM
image; `habitat bodies` shows what your machine can run. Then follow the
[Quickstart](https://habitat-ai-labs.github.io/habitat/getting-started/quickstart/).

## Documentation

**https://habitat-ai-labs.github.io/habitat/** (sources in [docs/](docs/)):

- [Concepts](docs/concepts.md): the five parts, and what happens when things go wrong.
- [Defining agents](docs/guides/defining-agents.md): the Markdown format, and verifying the goal.
- [Models](docs/guides/models.md): providers, fallbacks, cost and budget.
- [Lifecycle](docs/guides/lifecycle.md): sleep, new goals, the daemon, halted runs, notifications.
- [Reviewing code](docs/guides/reviewing-code.md): `habitat review`, reviewers, a verifier and a fixer for local branches and GitHub PRs.
- [Agents that spawn agents](docs/guides/orchestration.md), [Moving agents](docs/guides/moving.md), [Network and secrets](docs/guides/network.md), [Browsers](docs/guides/browsers.md), [MCP servers](docs/guides/mcp.md).
- [Command reference](docs/reference/cli.md) and the [history format](docs/spec/history-v0.md).

## Principles

- **Any model, any machine.** No account, no service in the middle: Habitat talks to the providers with your keys, and the history is plain files you own.
- **Isolated by default.** Every agent runs in a VM of its own, with no network card. Its traffic goes through a broker that allows only the domains you list and logs every request.
- **Secrets never reach the agent.** A definition names a secret; the broker fills it into requests to that secret's domains.
- **Bounded.** Every agent has a goal, a done condition, a budget and a lifetime.
- **Checked, not trusted.** The model's "done" is a claim; your checks decide.
- **Infrastructure, not an agent.** Habitat's own prompt is neutral and minimal; the agent's behavior is yours.
- **Open.** Apache 2.0, no telemetry, and a public, versioned history format others can implement.

## Status

Habitat is young and moving fast: it runs on Windows, macOS and Linux, and
commands and formats may still change. What is built, by part:

- **Mind:** five providers and any OpenAI-compatible API; fallbacks; retries when a provider is down or busy; cost reported or counted at a safe default; privacy and routing asked of OpenRouter.
- **Body:** VMs with QEMU (WHPX, HVF, KVM) on x86-64 and ARM64, including Raspberry Pi 4 and 5; the host with grants; read-only git repositories at any commit; Lightpanda or any CDP browser; MCP servers.
- **History:** resume after a crash, memory, legacy, sleep and wake, new goals, encrypted moves (passphrase or post-quantum keys), over SSH in one command.
- **Policy:** strict budget, lifetime, tools, domains, grants, secrets, limits for spawned agents, retries with backoff, stuck runs stopped, a clear `blocked` state with what to do.
- **Verification:** `verify:` checks (files, commands, JSON held to a schema) that gate `finish`.
- **Around them:** a daemon that wakes agents and runs them side by side, as a service of your system; notifications; agents that spawn agents and give them files; `habitat review`, a code review built from these pieces.

- **GitHub reviews.** Use `habitat review --pr 42 --incremental` to preview changes since the last review. Add `--post` to publish verified inline comments, or [run the reusable Action](docs/guides/reviewing-code.md#on-github-pull-requests) on authorized pushes.

- **Review verification (experimental).** Run existing suites in [isolated VMs](docs/guides/reviewing-code.md#run-existing-tests-in-isolated-vms-experimental) and [generate Python regression tests](docs/guides/reviewing-code.md#generate-regression-tests-per-finding-experimental) to check individual fixes.

Next, and open for discussion in the [issues](https://github.com/habitat-ai-labs/habitat/issues):

- Policy in one place, with human approval before chosen actions.
- Full service verification.
- Bring the agent you already have: wrap any process (Claude Code, a Python script, LangGraph) and give it the same five parts.
- A remote body: any Linux server over SSH.
- History in any S3-compatible bucket; faster VMs with libkrun; winget and npm.

## Contributing

Habitat is built in the open, for the community, and stays free. Every kind
of help counts: trying it and reporting what breaks, examples of agents you
run, a new provider, docs, code. Start with [CONTRIBUTING.md](CONTRIBUTING.md).
Security issues: [SECURITY.md](SECURITY.md).

## Repository layout

```text
crates/
  core/      history types: log, goal, lifecycle, definitions, checks
  runtime/   the agent loop: runs an agent in a body, resumes it, verifies it
  minds/     model adapters: Anthropic, OpenAI, OpenRouter, Fireworks, Ollama
  bodies/    the VM and the host
  broker/    egress policy and secret resolution
  cli/       the `habitat` command (published as `habitat-ai`)
  guest/     the program Habitat runs inside each VM
images/      builds the VMs' Linux image
examples/    agents you can run, and orchestration recipes
tests/       end-to-end reliability checks against a fake provider
docs/        documentation and the history format spec (docs/spec)
packages/    the PyPI package
packaging/   the Homebrew formula generator
```

## License

[Apache License 2.0](LICENSE)
