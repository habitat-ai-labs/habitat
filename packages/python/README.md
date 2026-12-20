# habitat-ai

**Run AI agents on any model, on your own machines, and trust them to finish.
Review your pull requests with them, on your own key.**

Habitat is an open-source runtime for AI agents: each agent lives in a
portable history and runs in a VM of its own on your laptop, your servers or
any cloud. `habitat review` is a self-hosted AI code reviewer built on it, for
branches and GitHub pull requests. This package installs the `habitat`
command.

```bash
pipx install habitat-ai      # or: uv tool install habitat-ai, pip install habitat-ai
habitat setup                # installs QEMU if needed and downloads the VM image
habitat bodies
```

Documentation: https://habitat-ai-labs.github.io/habitat/

Source: https://github.com/habitat-ai-labs/habitat
