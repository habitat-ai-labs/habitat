---
description: Self-hosted, open-source AI code review in a few minutes. Review a branch on your computer with your own model key, then on every GitHub pull request, with findings verified, fixes checked and tests run in isolated VMs.
---

# Review your first pull request

Habitat reviews code changes with AI agents that you run, on your own model
key. Several reviewers read the change, a verifier drops what is not real, a
fixer proposes a patch that is checked to apply, and, if you opt in, your
tests run in isolated VMs before and after the fix. It is free and open
source: you pay only your model provider, usually a few cents per review.

This page takes you from nothing to a review of a branch on your computer,
then to reviews on every pull request. The full guide is
[Reviewing code](../guides/reviewing-code.md).

## 1. Install Habitat and add a key

Install Habitat ([Installation](installation.md)), then put a model key in
`~/.habitat/env`. Reviews work with any provider Habitat supports; OpenRouter
lets you pick cheap, capable models and ask for zero data retention:

```bash
echo "OPENROUTER_API_KEY=sk-or-..." >> ~/.habitat/env
```

On Windows, add the same line to `C:\Users\<you>\.habitat\env`.

## 2. Try it on the example

The example builds a small shop as a git repository, with a branch that
plants seven problems on purpose:

```bash
python examples/review/make_shop.py shop
habitat review --repo shop --base main --head add-discounts \
  --mind openrouter/deepseek/deepseek-v4.1-flash-1214
```

```text
7 finding(s) to look at, of 9 found; 2 dropped by the verifier. Spent $0.0165.
  F2 high   shop/api.py:20 Card number written to the log in charge()
  F4 high   shop/api.py:21 charge() converts the Decimal total to float ...
  F6 high   shop/cart.py:25 price_per_item divides by zero on an empty cart
  ...
Report: ~/.habitat/agents/review-.../workspace/REVIEW.md
Fixes:  ~/.habitat/agents/review-.../workspace/fixes.patch
```

Your numbers depend on the model. Compare `REVIEW.md` with
[`examples/review/expected.md`](https://github.com/habitat-ai-labs/habitat/blob/main/examples/review/expected.md).

## 3. Review your own branch

From inside your repository:

```bash
habitat review --base main --head my-branch --mind openrouter/deepseek/deepseek-v4.1-flash-1214
```

Nothing in your working tree changes: the agents read the commits. To give
the review your own rules and settings, commit a `.habitat/review/review.toml`
on your main branch ([Settings](../guides/reviewing-code.md#settings)).
Settings are always read from the base branch, so a change can't loosen its
own review.

## 4. Review every pull request on GitHub

Add your key as a repository secret named `OPENROUTER_API_KEY`
(**Settings › Secrets and variables › Actions**), then save this as
`.github/workflows/review.yml`:

```yaml
name: Habitat review
on:
  pull_request_target:
    types: [opened, synchronize, reopened, ready_for_review, labeled]
permissions:
  contents: read
  pull-requests: write
concurrency:
  group: habitat-review-spending
  queue: max
jobs:
  review:
    if: >-
      !github.event.pull_request.draft && (
        (github.event.action != 'labeled' &&
          contains(fromJSON('["OWNER", "MEMBER", "COLLABORATOR"]'), github.event.pull_request.author_association))
        || (github.event.action == 'labeled' && github.event.label.name == 'habitat-review')
      )
    runs-on: ubuntu-latest
    timeout-minutes: 30
    steps:
      - uses: actions/checkout@v4
        with:
          ref: ${{ github.event.pull_request.base.sha }}
          fetch-depth: 0
          persist-credentials: false
      - uses: habitat-ai-labs/habitat@v0.11.0
        with:
          github-token: ${{ github.token }}
          openrouter-api-key: ${{ secrets.OPENROUTER_API_KEY }}
          budget: '0.50'
```

In a public repository, also allow `pull_request_target` for this file in
**Settings › Actions › Policies**; GitHub blocks it by default since
December 2, 2026.

What you get on each pull request:

- One summary comment with the findings, updated on every push, and inline
  comments on the changed lines, with suggestions you can commit when a fix
  is a single-line replacement.
- Reviews of new pushes only cover what changed since the last review.
- Spending limits per review and per pull request, and per author and per
  repository each day ([Spending limits](../guides/reviewing-code.md#spending-limits)).
- Pull requests from owners, members and collaborators are reviewed on
  their own. For anyone else, a maintainer adds the `habitat-review` label
  after reading the change, so nobody spends your key without your say.
- The pull request's code is never run on the runner: the agents read it as
  git objects, and the workflow and settings come from the base branch.

## 5. Run your tests too (optional)

Reviews read code by default. To also run your project's tests in isolated
VMs, on the branch and with the proposed fixes, see
[Run existing tests in isolated VMs](../guides/reviewing-code.md#run-existing-tests-in-isolated-vms-experimental).
The example shows it with `python examples/review/make_shop.py shop-unit --unit`:

```text
Unit checks: passed_both
Regression F2: reproduced_fixed
Regression F4: reproduced_fixed
Regression F6: reproduced_fixed
```

`reproduced_fixed` means a test written for that finding failed on the
branch and passed with its fix. On GitHub, add `vm: 'true'` to the Action's
inputs so the runner gets QEMU and the VM image
([VMs on GitHub](../guides/reviewing-code.md#vms-on-github)).
