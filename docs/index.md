# Habitat

**An open-source runtime for agents that outlive their machines.**

Habitat runs AI agents that work for days or weeks: they keep their memory
when a machine stops, run isolated in a VM of their own, and move between
your laptop, your servers and any cloud with everything they know.

Habitat is infrastructure, not an agent. You bring the agent (a Markdown
definition, an `AGENTS.md`, your own prompt) and any model; Habitat gives it a
place to live, a history that lasts and limits you control.

```bash
habitat create --from hn-digest.md       # an agent with a goal and a budget
habitat run hn-digest                    # in its own VM; Ctrl+C and run again: it resumes
habitat move hn-digest --to ssh://my-server   # encrypted; it continues on your server
```

<div class="grid cards" markdown>

- **[Get started](getting-started/installation.md)**: install Habitat and run your first agent in a few minutes.
- **[Concepts](concepts.md)**: mind, body and history, and why the history is the agent.
- **[Guides](guides/defining-agents.md)**: define agents, choose models, run them isolated, move them.
- **[Reference](reference/cli.md)**: every command, the definition format and the history format.

</div>

!!! warning "Developer preview"
    Habitat is under active development. Commands and formats may still
    change. See what is built and what is next in the
    [status](https://github.com/habitat-ai-labs/habitat#status).
