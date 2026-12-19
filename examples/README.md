# Examples

Agents you can run as they are, and copy to start your own. Each one is a
Markdown definition: the settings Habitat enforces on top, the prompt below.

| Example | What it shows |
| --- | --- |
| [`fix-issue/`](fix-issue) | An agent that fixes a reported bug in a small Python project. It may finish only when Habitat's checks pass: the tests pass and are the ones it was given. Runs in its own VM, no network. |
| [`hn-digest.md`](hn-digest.md) | A daily digest of the top Hacker News stories: reaching the web, writing a report, saving facts to memory. |
| [`review/`](review) | `habitat review` on a toy shop with seven problems planted on purpose: reviewers, a verifier and a fixer, and what they should find. |
| [`orchestration/`](orchestration) | Agents that spawn agents: a lead that splits the work among children, and the same fan-out driven by a Python script. |

Run any of them with your model:

```bash
habitat create --from hn-digest.md --mind openrouter/deepseek/deepseek-v4.1-flash-1214
habitat run hn-digest
```

Have an agent that does something real? Add it here with a short README and,
if you can, `verify` checks; see [CONTRIBUTING.md](../CONTRIBUTING.md).
