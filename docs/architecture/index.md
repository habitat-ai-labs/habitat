# Architecture

How each part of Habitat works today, for contributors and the curious.
Architecture pages describe the code as it is: when code and docs disagree,
the docs are wrong, so please open an issue.

| Page | What it covers |
| --- | --- |
| [Local history](local-history.md) | How an agent's history is stored on disk |
| [Runner](runner.md) | How steps are recorded, replayed and resumed |
| [Minds](minds.md) | How agents call models, and how cost and budget are tracked |
| [Agent definition](agent-definition.md) | How authors define agents in Markdown, and AGENTS.md |
| [Agent loop](agent-loop.md) | How an agent chooses tools until its goal is met |
| [Memory](memory.md) | How long runs stay small and facts are remembered |
| [Lifecycle](lifecycle.md) | Sleep, new goals, retirement, moving and encryption |
| [Bodies](bodies.md) | The host, the VM, grants and the guest protocol |
| [Browser](browser.md) | Pluggable browsers over CDP: Lightpanda in the VM or remote |
| [Broker](broker.md) | The VM's only way out: allowed domains, secrets and the egress log |

The on-disk contract: [History format v0](../spec/history-v0.md).
