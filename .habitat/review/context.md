Habitat is an open-source runtime for AI agents, written in Rust (edition
2024). An agent is its history: a log on disk that any machine can resume.

Crates:

- `crates/core`: the history (`history.rs`), definitions (`definition.rs`),
  grants (`grants.rs`), bundles, secrets and time. No I/O but files.
- `crates/runtime`: the agent loop (`agent.rs`), built-in tools
  (`tools.rs`), host tools (`host_tools.rs`), `repo.*` tools
  (`repo_tools.rs`), checks (`verify.rs`), memory and MCP.
- `crates/minds`: model providers over HTTP (OpenRouter, Anthropic, OpenAI,
  Fireworks, Ollama).
- `crates/bodies`: where agents run, a microVM (QEMU) or the host.
- `crates/broker`: the network proxy that holds secrets and allows domains.
- `crates/guest`: the program inside the VM; it speaks a versioned protocol
  with the host.
- `crates/cli`: the `habitat` command (`main.rs`), the daemon, agent trees
  (`tree.rs`), `agent.*` tools and `habitat review` (`review/`).

Tests sit next to the code (`mod tests`); `tests/reliability` runs the
binary end to end against a fake provider. CI runs on Linux, macOS and
Windows, with `cargo clippy -- -D warnings`.

Don't report: formatting (`cargo fmt` runs in CI), clippy lints, wording of
comments, or a missing feature the change does not claim to add.
