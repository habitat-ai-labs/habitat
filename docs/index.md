---
description: Habitat is a free, open-source runtime for AI agents on any model, in isolated VMs on your own machines, and a self-hosted AI code reviewer for branches and GitHub pull requests.
---

# Habitat

**Run AI agents on any model, on your own machines, and trust them to finish.**
**Review your pull requests with them, on your own key.**

Habitat is a free, open-source runtime for AI agents. You write an agent in
Markdown and pick any model; Habitat runs it in a VM of its own on your
laptop or server, keeps it within the budget and permissions you set,
resumes it after any crash without repeating work, and lets it finish only
when your checks pass.

```bash
habitat create --from fix-issue.md   # an agent with a goal, a budget and checks
habitat run fix-issue                # in its own VM; Ctrl+C and run again: it resumes
habitat service install --with-keys  # the daemon keeps your agents going
```

Built on the same parts, `habitat review` is a self-hosted AI code reviewer:
reviewers read the change side by side, a verifier drops what is not real, a
fixer proposes a patch checked to apply, and your tests can run in isolated
VMs before and after the fix. On the example shop it found seven of seven
planted problems, none made up, for under two cents.
[Review your first pull request](getting-started/review-quickstart.md).

## Five parts of an agent

| Part | Answers | In Habitat |
| --- | --- | --- |
| **Mind** | Who thinks? | Any model, several in order of preference, swappable at any time |
| **Body** | Where does it run? | Its own VM on your computer, or your computer with the permissions you grant |
| **History** | What has it learned and done? | Every step recorded; it resumes from the last one and moves between machines |
| **Policy** | What may it do? | Budget, lifetime, tools, domains, grants, secrets it never sees |
| **Verification** | How do we know it did it right? | Your checks run before it may finish |

Habitat is infrastructure, not an agent: it does not decide how your agent
thinks. You bring the definition and the model; Habitat gives every agent
these five parts and keeps the rules.

<div class="grid cards" markdown>

- **[Get started](getting-started/installation.md)**: install Habitat and run your first agent in a few minutes.
- **[Review code](getting-started/review-quickstart.md)**: review a branch on your computer, then every GitHub pull request.
- **[Concepts](concepts.md)**: the five parts, and what happens when things go wrong.
- **[Guides](guides/defining-agents.md)**: define agents, choose models, keep them running, verify their work.
- **[Reference](reference/cli.md)**: every command, the definition format and the history format.

</div>

Habitat is free and open source (Apache 2.0), with no account and no
telemetry: it talks to the model providers with your keys, and everything an
agent is lives in files you own. It is young and moving fast; see what is
built and what is next in the
[README](https://github.com/habitat-ai-labs/habitat#status), and
[tell us what breaks](https://github.com/habitat-ai-labs/habitat/issues).
