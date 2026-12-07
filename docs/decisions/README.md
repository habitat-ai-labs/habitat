# Decision records

Each significant technical decision gets a short record in this folder, so
anyone can see what we chose, what we rejected and why.

## Status

| Status | Meaning |
| --- | --- |
| Proposed | Recommended and possibly implemented, waiting for the maintainer's approval. |
| Accepted | Approved. Changing it needs a new record that supersedes this one. |
| Superseded | Replaced by a later record, linked from here. |

## Template

```markdown
# NNNN: Title

- Status: Proposed | Accepted | Superseded by NNNN
- Date: YYYY-MM-DD

## Context
What problem forces a decision now.

## Options
The alternatives considered, with their trade-offs.

## Decision
What we chose, in one or two sentences.

## Consequences
What gets easier, what gets harder, and when we would revisit this.
```

## Index

| # | Decision | Status |
| --- | --- | --- |
| [0001](0001-rust.md) | Rust for the core, daemon and CLI | Accepted |
| [0002](0002-jsonl-log.md) | JSON Lines for the log | Proposed |
| [0003](0003-resume-semantics.md) | Resume semantics: replay, re-run reads, check external effects | Proposed |
| [0004](0004-minds.md) | Swappable minds: replay by prompt digest, blocking HTTP, explicit prices | Proposed |
| [0005](0005-agent-loop.md) | Agent loop: conversation rebuilt from the log, versioned instructions, `finish` retires | Proposed |
| [0006](0006-memory.md) | Memory: summaries written by the mind as recorded steps, plus facts saved on purpose | Proposed |
| [0007](0007-agent-definition.md) | Agents are defined by their authors: Markdown with frontmatter, neutral runtime prompt, AGENTS.md | Accepted |
| [0008](0008-lifecycle.md) | Lifecycle: sleep, chapters on new goals, legacy, exclusive moves with bundles | Proposed |
| [0009](0009-bundle-encryption.md) | Bundles encrypted by default with age: passphrase or post-quantum machine keys | Proposed |
| [0010](0010-bodies.md) | Host and VM bodies behind one interface; swappable VMMs | Proposed |
| [0011](0011-broker.md) | Network and secrets through a broker: serial tunnel, allowed domains, placeholders | Proposed |
| [0012](0012-browser.md) | Pluggable browsers over CDP: Lightpanda in the VM or any CDP endpoint | Proposed |
| [0013](0013-vm-image.md) | The VM's system on a read-only disk; the guest comes with Habitat | Proposed |
| [0014](0014-arm-vms.md) | VMs on ARM64; host and guest talk over virtio-serial | Proposed |
