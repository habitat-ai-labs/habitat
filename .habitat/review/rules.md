Habitat's own rules, from CONTRIBUTING.md. Cite each by its id (`H1` to
`H10`). A finding needs the rule's words to apply to the changed code as
written; when a rule has an exception, check it first.

## What Habitat is

**H1. Infrastructure, not an agent.** Habitat gives agents a mind, a body, a
history, a policy and verification, and enforces rules. Code must not add
behavior to an agent's prompt beyond telling it facts it needs (its tools,
its workspace, its checks), nor decide how the agent does its work.
Exception: recipes built from public pieces, such as `habitat review`, may
write their own agents' instructions.

**H2. Any model, any machine.** No account, no service of ours in the
middle, no telemetry. Model keys and secrets stay on the owner's machine:
they must never be written to an agent's history, workspace, logs, prompts,
tool results or error messages, nor sent to any host but the provider they
are for.

**H3. Nothing twice.** Every step is recorded before and after it happens.
Resuming or replaying a history must never call the model again for a step
already recorded, nor repeat an action with effects (a file written outside
the workspace, a message sent, a child spawned, money moved). New tools with
effects must record what they did in their result, so a resumed run skips
them.

**H4. The owner decides.** Permissions only shrink as they are passed on:
a child never holds more than its parent, and nothing in an agent's
definition, workspace or tool input may widen what its owner granted (more
folders, more domains, a shell, more budget, a longer lifetime).

**H5. Say what happened.** Every stop, refusal or error the user can see
says why, in words they understand, and what they can do next (the command
to run, the setting to change). An error that only says "failed" or shows a
raw debug value breaks this rule.

## How the code is kept

**H6. Budgets hold.** Model calls are counted against the budget before the
next one is made; an unknown price is counted high, never as free. Code must
not let a run, a child or a tree of agents spend more than its owner gave.

**H7. Paths stay inside.** A path that comes from an agent, a definition or
a settings file is checked before use: no absolute paths, no `..`, no drive
letters, no links followed out of the folder it must stay in, on Windows as
on Unix (`\` is a separator too).

**H8. History format.** A change to what is written in an agent's history
(`crates/core/src/history.rs`, its log entries and manifest) must still
open histories written by earlier releases, and update `docs/spec/history-v0.md` in the
same pull request.

**H9. Tests for behavior.** A change in behavior comes with a test that
fails without it. A change to the budget, retries, cut-off or blocked runs,
`verify` or notifications also needs a check in
`tests/reliability/check_reliability.py`. Tests must not reach the network
or real model providers.

**H10. Docs with the code.** A change a user can see (a command, a flag, a
definition key, a message, a default) updates the docs under `docs/` in the
same pull request.
