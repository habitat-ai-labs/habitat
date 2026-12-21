---
description: habitat review, a self-hosted open-source AI code reviewer. Reviewers, a verifier and a fixer on your own model key, for local branches and GitHub pull requests, with tests run in isolated VMs.
---

# Reviewing code

`habitat review` reviews a change to a git repository with agents, on your
computer, with your own model keys. Several reviewers read the change side by
side, each with its own focus. A verifier then checks what they found
against the code, keeps what is real and drops the rest, with a reason for
each. A fixer writes the smallest fix for what was kept, as a patch you can
apply.

It is a recipe built from the same pieces any agent uses: a parent that
holds the budget, [children](orchestration.md) that get the diff as a
file, [read-only git tools](bodies.md#reading-a-git-repository), output held
to a [JSON Schema](defining-agents.md#a-json-result-with-a-fixed-shape) and
[privacy](models.md#privacy-and-routing) asked of the provider.

## Review a GitHub pull request

Use a clone with a github.com `origin` (HTTPS or SSH) and an authenticated
GitHub CLI (`gh auth login`). Git must also be able to fetch from origin.
Run this from the clone, or give its path with `--repo`.

```bash
habitat review --pr 42 --out review
```

Habitat reads both commit IDs from GitHub and fetches any missing objects
without switching branches. It reads settings from the base commit. Use
`--mind` if the base has no default model. You cannot combine `--pr` with
`--base` or `--head`.

Read `review/REVIEW.md` and inspect `review/github-review.json` for the
candidate inline comments. No comments are sent by default. To run the
review and publish new comments in a single GitHub review, use:

```bash
habitat review --pr 42 --out review --post
```

This resolves the current commits again. If they changed since your preview,
Habitat reviews the new revision. It does not upload an edited preview file.
Only a complete review can post. Each comment needs a kept verdict and
a line added or modified in the PR. Habitat includes a GitHub suggestion
only for a checked replacement of that single line. Other fixes stay in
the local patch. Comments over 60,000 bytes are local only.

Habitat skips existing right-side comments with the same path, current
line and first line of text (ignoring case and spacing). It checks both
commit IDs and the open state again just before posting. Concurrent
publishers can still race. A comment review never approves or blocks a PR.

### Test evidence on GitHub

With [unit verification](#run-existing-tests-in-isolated-vms-experimental),
the review body reports how the repository suite ran on the PR head and,
when available, with the combined patch. A review with no new eligible
inline comments stays local. The Actions bot also shows the result in its
summary, including when inline comments are disabled.

With [generated tests](#generate-regression-tests-per-finding-experimental),
each selected finding gets its own result above any suggestion. For example,
when an assertion fails on the head and passes with that individual fix,
the comment includes this line.

> **Regression test** - Reproduced on the PR head. The same test passed with this fix alone.

If the test passed on the head, Habitat says it could not reproduce the
bug. A skipped test or an untested fix is identified explicitly. Findings
outside the generation limit have no regression line. Static reviews keep
their existing format. Evidence changes alone do not reopen a thread.

Inspect `github-review.json` before posting. Incomplete reviews stay in
the preview and omit suggestions for inconclusive or failing regression
checks. The evidence text uses fixed English descriptions. Generated test
source, agent rationale for the test, raw VM output and execution errors
remain in `review.json`, which the Action includes in its artifacts.

## Incremental reviews

Run `habitat review --pr 42 --incremental` on each push. Add `--post` to
publish the findings. The first run reviews the full PR. After a complete
review, the next run compares the last successful head with the new head.
Reviewers can still read the entire repository at the new head. The report
describes the delta only. Check `incremental` and `diff_base_sha` in
`review.json`. Older inline threads remain on GitHub.

Habitat falls back to the full PR if the base changes, a force push removes
the previous head from the ancestry, or the model, budget or CLI version
changes. A partial or failed run never advances the checkpoint. A local
retry on the same commits reuses the original range, so a preview can be
posted later. Omit `--incremental` for a full review.

## Spending limits

The following example matches Habitat's own base branch configuration.
Put the table in `.habitat/review/review.toml`. All four fields are optional.

```toml
[limits]
per_review_usd = 0.50
per_pr_usd = 2.00
per_author_daily_usd = 5.00
per_repo_daily_usd = 20.00
```

The review cap bounds the requested budget even with `--budget`. Cumulative
caps apply to `--pr` reviews. Habitat reserves the entire requested amount
after applying the review cap. If it does not fit, the review stops before
calling a model. Request less with `--budget`. On completion Habitat replaces
the reservation with reported spending, rounded to microdollars. A crash can
leave a reservation charged. Provider billing can exceed a prediction on
the last call. Keep billing controls at the provider too.

The PR total follows the PR number. The author limit groups PRs by GitHub
user ID in this repository. Daily totals use the start date in UTC.
Local runs share a locked ledger in `$HABITAT_HOME/reviews` (normally
`~/.habitat/reviews`). Actions and local runs have separate totals.
Independent clones with different Habitat homes also have separate totals.

## Review a branch

From inside the repository:

```bash
habitat review --base main --head my-branch --mind openrouter/<vendor>/<model>
```

```text
Reviewing my-branch (686be7df) against main (6d8cf10e): 2 files changed, 7 insertions(+), 1 deletion(-)
Running the reviewers: correctness (openrouter/...) (logs in ~/.habitat/agents/review-686be7df-6d8cf10e-3f2a/workspace/logs)
  correctness: 3 finding(s)
Running the verifier: verifier (openrouter/...)
2 finding(s) to look at, of 3 found; 1 dropped by the verifier. Spent $0.0142.
  F1 high   price.py:2 Division by zero when the cart is empty
  F2 medium api/orders.py:48 Order total read before the discount applies
Report: ~/.habitat/agents/review-686be7df-6d8cf10e-3f2a/workspace/REVIEW.md
        ~/.habitat/agents/review-686be7df-6d8cf10e-3f2a/workspace/review.json
Fixes:  ~/.habitat/agents/review-686be7df-6d8cf10e-3f2a/workspace/fixes.patch  (apply them with `git apply ...`)
```

| Option | Default | |
| --- | --- | --- |
| `--base` | `main` | the branch or commit the change goes into |
| `--head` | `HEAD` | the change |
| `--repo` | `.` | any folder inside the repository |
| `--mind` | the settings' `mind` | the mind of every agent that does not name its own |
| `--budget` | the settings', else $1 | dollars for the whole review |
| `--out` | the review agent's workspace | where `REVIEW.md`, `review.json` and `fixes.patch` go |

The change reviewed is what `--head` adds since it left `--base` (`git diff
$(git merge-base base head) head`). Your working tree is never touched: the
agents read the commits.

## What happens

```mermaid
flowchart LR
  S[Settings at the base] --> P[review-HEAD-BASE<br/>holds the budget]
  D[diff.patch] --> P
  P --> R1[reviewer: rules]
  P --> R2[reviewer: correctness]
  R1 -- findings.json --> M[Merge: one per problem]
  R2 -- findings.json --> M
  M -- candidates.json --> V[verifier]
  V -- kept.json --> F[fixer]
  F -- fixes.json --> G[git apply --check]
  G --> O[REVIEW.md<br/>review.json<br/>fixes.patch]
```

1. Habitat reads the settings from `.habitat/review/` **at the base commit**,
   so a change can't loosen its own review (a branch that turns the verifier
   off is reviewed with the verifier on).
2. It makes an agent named `review-<head>-<base>-<settings>` that holds the
   budget (the last part tells apart runs with other settings, `--mind` or
   `--budget`), and one child per reviewer. Each child runs on this
   computer (`body: host`) with only `repo.*` (to read the repository at the
   head), `file.read` and `file.write`. It gets `diff.patch` in its workspace and writes
   `findings.json`, which must match the findings schema before it may
   finish.
3. Findings on the same file, with lines that overlap and the same rule,
   become one, at the highest severity found.
4. The verifier gets the diff, the findings with ids (`F1`, `F2`, ...) and
   the reviewers' instructions, and writes a verdict for each: keep or drop,
   the severity, and why. A bug is kept only if its scenario can happen in
   the code; a rule finding, if the code breaks the rule as written.
5. The fixer gets what was kept and writes, for each, its fix as exact text
   replacements in files of the head (or why it skips it). Habitat turns each
   into a patch and checks it with `git apply --check` against the head, in
   an index of its own: your working tree and index are not touched. A fix
   whose text is not in the file, or is there more than once, is reported and
   left out. `fixes.patch` holds every fix that applies, together.
6. `REVIEW.md` lists what was kept (or not verified), highest severity first,
   each with its fix, then what was dropped and why, then each agent's mind,
   outcome, cost and time. `review.json` holds the same for programs.

To take the fixes, check out the branch and apply them, then look at the
change before you commit it:

```bash
git switch my-branch
git apply ~/.habitat/agents/review-686be7df-6d8cf10e-3f2a/workspace/fixes.patch
git diff
```

Each agent has its own history. Running the same command again resumes the
review: agents that finished are not run again, and no model call is made
twice. The same change with another `--mind`, `--budget` or settings is a
new review, next to the first one. `habitat agents` shows the review as a tree; `habitat log NAME` shows
each step of a reviewer.

## Settings

`.habitat/review/review.toml`, committed to the repository:

```toml
mind = "openrouter/<vendor>/<model>"   # every agent, unless it names its own
language = "Spanish"        # for what, why and suggestion; default English
budget_usd = 0.50           # the whole review; default 1
privacy = "zdr"             # zdr (default), no-training or none
context = "context.md"      # about the repository; default context.md if it exists
max_diff_kib = 400          # larger changes are refused

[split]                     # a large change is read in parts (see below)
part_kib = 50               # default 50
part_files = 20             # default 20
max_parts = 8               # default 8; 1 never splits

[[reviewers]]
name = "rules"
instructions = "rules.md"   # a file in .habitat/review/

[[reviewers]]
name = "correctness"
instructions = "builtin:correctness"

[[reviewers]]
name = "security"
instructions = "builtin:security"
mind = "openrouter/<vendor>/<other-model>"   # its own mind
max_steps = 80              # default: no step limit, the budget is the limit

[verifier]
enabled = true
mind = "openrouter/<vendor>/<model>"

[fixer]
enabled = true              # false: findings only, no fixes
mind = "openrouter/<vendor>/<model>"
```

- With no settings at the base, the review uses one reviewer,
  `builtin:correctness`, and the mind from `--mind`.
- Built-in focuses: `builtin:correctness` (defects) and `builtin:security`
  (vulnerabilities). Your own instructions are a Markdown file: say what to
  look for, and for project rules give each an id the findings can cite.
- `context.md` tells every agent about the repository: how it is built, what
  its folders hold, what not to report.
- Unknown keys are an error, so a typo does not pass silently.

### Large changes

A change with more than `part_kib` of diff or `part_files` files is split
into parts of whole files, in path order, so files of one folder stay
together. A file larger than a part is a part alone. If that makes more than
`max_parts` parts, the parts grow until it does not. Each reviewer runs once
per part, side by side (`correctness 1/3`, `correctness 2/3`, ...), with
only its part as `diff-N.patch` and the names of the files in the others. It
can still read any file at the head. The findings of all parts are merged as
that reviewer's, and the verifier and the fixer see the whole change.

Splitting increases the number of reviewers sharing the same budget.
Consider adaptive allocation for uneven work across parts.

### Steps, budget and loops

Review agents have no step limit unless you set `max_steps`: the budget is
the limit. Each agent is told once when a fifth of its budget is left, so it
writes what it has and finishes. An agent that makes the same call five
times with the same result is going in circles and is stopped, after a
warning at the third. With a mind that costs nothing (a local model), the
budget can't stop it, so it stops at step 300.

For review agents, Habitat also counts consecutive actions without fresh
evidence. It checks numbered lines across overlapping reads, search results
and output writes. Errors and empty searches add no evidence. After eight
unproductive actions it asks for conclusions. After twelve it stops the
agent. This heuristic cannot judge the relevance of every new line.

## Budget and privacy

By default the reviewers share half of the budget equally, and a reviewer of a large
change shares its share among its parts. The verifier, optional
regression agent and fixer run in that order. Each gets the remaining
budget divided by the number of enabled roles still to run, including
itself. Unspent funds carry forward within the same `budget_usd`.

### Adaptive allocation

To share unused reviewer funds, set the following on the base branch.

```toml
[budget]
strategy = "adaptive"
initial_per_agent_usd = 0.08
extension_usd = 0.04
reserve_verifier_usd = 0.08
reserve_fixer_usd = 0.06
pause_after_incomplete = 2
```

With three reviewers and a $0.50 review, $0.36 is available to reviewers
when verification and fixing are on and generation is off. Each starts
with up to $0.08. After a round, the parent collects unused funds and
accounts for the paid answer that crossed each limit. Reviewers that ran
out of funds after gathering new evidence can resume their histories in
up to four rounds of extensions. The parent divides available funds equally
among eligible reviewers, up to the extension amount per reviewer per round.
It records each increase before launching the next round.

Reserves protect the follow-up stages as a group. Generation reserves
another fixer share. Combined reserves are capped at half the requested
budget for small runs. Follow-up agents still split the remaining amount
as each starts. Costs are known after a provider answers, so concurrent
final responses may exceed a cap. Set a provider-side limit for a hard
billing ceiling.

In Actions, optional `pause_after_incomplete` stops automatic model calls
for that PR after the specified number of consecutive incomplete reports.
A complete report resets the counter. Manually rerun the current workflow
or apply the `habitat-review` label to retry within the remaining caps.
A paused invocation exits with code 3 before reserving money.

### Partial results and Actions recovery

Reviewers are asked to rewrite the complete findings file as they go.
An unfinished reviewer's last valid export can be checked by the verifier.
Coverage stays incomplete. Fix generation, VM execution and inline
publication wait until all reviewers finish.

Set `resume-reviewers: 'true'` on the reusable Action with incremental
reviews enabled to cache up to 1 MiB of reviewer exports on failure.
These may contain unverified findings and code excerpts. Enable this only
where readers of the repository's Actions caches may see that content.
No model transcripts, agent permissions or executable state are restored.
The bot comment holds a digest for the cache. Missing or mismatched data
causes fresh work. Only completed reviewers on the same revision, base,
diff range and settings count toward coverage on retry. Other validated
findings can guide a new reviewer. After a push, only findings on unchanged
files from an ancestor are offered as leads, and each reviewer runs again.

### Provider privacy

`privacy = "zdr"` is the default: with an `openrouter/` mind, only providers
that keep nothing and train on nothing get your code. A direct provider
(`anthropic/`, `openai/`, `fireworks/`) can't be asked per call: each
agent's log (in `logs/`) warns about it, and that provider's own policy
applies.

## Run existing tests in isolated VMs (experimental)

Reviews use static checks by default. To run a repository's existing test
commands, first run `habitat setup` on the machine doing the review. Commit
the following settings on the trusted **base** branch in
`.habitat/review/review.toml`. Adapt the commands to your project.

```toml
[verification]
level = "unit"
retries = 1

[environment]
cpu = 2
memory_mib = 1024
timeout_seconds = 300
setup = ["python3 -V"]
test = ["python3 -m unittest discover -s tests"]
```

The example uses Python's standard library. By default the guest has no
network access. Registry access and caching are opt-in below. On GitHub, set
the Action's `vm` input to `'true'` so it prepares the runner
([VMs on GitHub](#vms-on-github)).

After a complete static review, Habitat sends a tar archive of the head
commit to a fresh Linux VM. The archive uses Git export rules, excludes
untracked files and Git history, and is limited to 64 MiB. Submodules
are not populated. Commands run sequentially with separate shells in the
same guest workspace. They share files but do not share shell variables.
The timer covers extraction, patching, setup and tests per VM after boot.
Allowed values are 1–64 CPUs, 256–65536 MiB and 1–3600 seconds.

When a combined patch exists, Habitat boots a second clean VM with the
same archive, applies the patch and repeats the commands. Files never
sync back. Only bounded command output and status are included in
`review.json` under `unit`. Treat output as untrusted. Each command retains
up to 8 KiB per stream. See `unit.error` if a VM or command could not start.

| Outcome | Meaning |
| --- | --- |
| `passed` / `failed` | Only the head was tested because there was no combined patch. |
| `passed_both` | The suite passed before and after. No failure was reproduced. |
| `failed_then_passed` | The suite failed on the head and passed with the combined patch. |
| `regression` / `failed_both` | Tests failed on the patched tree. |
| `error` | A prerequisite, execution step or timeout prevented verification. |

A failed final suite or an execution error makes the report partial
and prevents automatic inline publication. The suite result applies to
the combined patch. It does not prove which individual finding caused a
failure.

### Recover an interrupted verification

If a VM connection breaks, Habitat retries just that side of the comparison
in a fresh guest. The default is one retry per side for both the configured
suite and generated tests. Set `retries = 0` under `[verification]` to
disable automatic retries, or `2` to allow two. Backoff is 250 ms and
then 500 ms. Each attempt has a fresh VM timeout and can repeat setup,
including permitted downloads. Automatic retries make no model calls.

A failed assertion is a result. Missing images, invalid commands, guest
errors and command timeouts do not trigger another automatic attempt.
If a VM error persists, the review stays partial and inline posting is
blocked. Fix the underlying issue and repeat the same review command
using the same Habitat home.

Habitat saves each completed side in the review's local history, including
a failing baseline needed to check a fix. Recovery requires matching
inputs, including the head archive, patch, test source, environment and
file metadata for the VM and runtime. Damaged checkpoints, entries older
than 24 hours and entries larger than 4 MiB are ignored. After the reports
are written without a VM execution error, Habitat clears the checkpoints.
This works independently of the dependency cache. A fresh GitHub Actions
runner cannot recover these files from the PR comment.

The Markdown report and GitHub evidence indicate retries and resumed checks.
In `review.json`, inspect `unit.attempts` or
`findings[].regression.evidence.attempts` for the side, attempt number,
outcome and error. Number zero means a saved result was reused. The
`before` and `after` arrays contain the final steps for each side.

### Generate regression tests per finding (experimental)

To opt in, keep unit verification and the verifier enabled and add this
section to the same base configuration.

```toml
[regression]
enabled = true
max_steps = 80
```

The agent inherits the review mind unless you set `mind` in this section.
Before the fixer starts, it receives up to three confirmed findings in
descending severity order. For each it writes one Python 3 `unittest`
case (16 KiB maximum) or explains why it skipped the finding. Give project
import and setup instructions in the review context. The runner uses
`python3 -I` with the repository root added to the import path.

Each test runs in a fresh VM on the head and, if available, in another
with **only that finding's patch**. This adds up to six VM boots per review.
The same setup and per-VM timeout apply. Generated code arrives on stdin
after network teardown and cache export. It runs separately from the
configured suite. Review generated source as untrusted code.

Read the result in `REVIEW.md` or inspect `findings[].regression` in
`review.json` for source, reason and execution evidence.

| Outcome | Meaning |
| --- | --- |
| `reproduced_fixed` | An assertion failed on the head and passed with the individual patch. |
| `reproduced` | An assertion failed on the head and there was no individual patch. |
| `not_reproduced` | The test passed on the head and on the patch if present. |
| `skipped` | The agent supplied a reason instead of a test. |
| `still_failing` / `regression` | The patch failed a test that previously failed / passed. |
| `error` / `not_run` | The run was inconclusive or a prerequisite prevented execution. |

A failing patched test, invalid export, execution error or unrun generated
test makes the review partial and blocks automatic posting. Missing imports,
uncaught exceptions, skipped tests at runtime and empty suites count as
errors. A passing baseline or a deliberate skip leaves the finding visible.
Results are observations from untrusted code, not proof of correctness.

### Install dependencies and reuse downloads

In the base branch settings, enable the registry preset only when necessary.
The stock image has Python, Git and curl. For pip, venv, npm, Node, Cargo and
a Rust compiler, build a separate image on Linux as root with
`HABITAT_PACKAGE_TOOLS=1 images/build.sh OUT_DIR`. Use a fresh output folder
and install the image under `$HABITAT_HOME/images/<arch>`. Check that the
toolchain in the Ubuntu image meets the project's version requirements.

Here is a Python example with a pinned dependency. The prefetch commands
run in an empty guest before Habitat sends any PR files. They write only
to `$HABITAT_CACHE_DIR`. Habitat saves the resulting archive and disconnects
the tunnel before unpacking the source. A cache hit skips prefetch entirely.
The installation and tests still run in each fresh VM.

```toml
[verification]
level = "unit"

[network]
preset = "package-registries"

[cache]
enabled = true
max_mib = 32
prepare = ['python3 -m pip download --only-binary=:all: --no-deps -d "$HABITAT_CACHE_DIR/wheels" six==1.17.0']

[environment]
memory_mib = 1024
timeout_seconds = 300
setup = [
  "python3 -m venv /tmp/venv",
  '/tmp/venv/bin/pip install --no-index --find-links="$HABITAT_CACHE_DIR/wheels" six==1.17.0',
]
test = ["/tmp/venv/bin/python -m unittest discover -s tests"]
```

Without `cache.prepare`, `environment.setup` may access registries while
the PR files are present. The cache then covers only the exact source
archive and patch. A different commit or patch may require new downloads.
Habitat snapshots the cache after successful setup, before tests. Prefer
prefetch for external PRs. Use pinned versions, package integrity checks
and package-manager options that disable install scripts where feasible.

The preset allows CONNECT on port 443 for `pypi.org`, `files.pythonhosted.org`,
`registry.npmjs.org`, `index.crates.io`, `static.crates.io` and `crates.io`.
The proxy restricts destinations. It cannot inspect encrypted requests or
limit them to downloads. It receives no registry credentials. Git dependencies
and private mirrors are outside this preset. Tests always run after the
tunnel is closed. The per-VM log directory holds `egress.jsonl` when used.

- **pip** uses `PIP_CACHE_DIR`. Prefer virtual environments.
- **npm** uses `npm_config_cache`. An example setup is
  `npm ci --ignore-scripts --no-audit --no-fund --prefer-offline`.
- **Cargo** uses `CARGO_HOME`. Use `cargo fetch --locked` during setup and
  `cargo test --locked --offline` for tests with a compatible toolchain.

Habitat retains up to eight compressed archives per clone under
`$HABITAT_HOME/cache/unit`. Each has a 32 MiB default limit (1–128 MiB).
The host checks the archive digest and restores bytes only inside a VM.
Archive keys include architecture, image size and modification time,
network preset and preparation commands. Never store secrets in these
directories. Only runners sharing the same Habitat home and repository path
can reuse archives. A fresh GitHub-hosted runner starts cold.

See the `cache` steps of `unit.before` and `unit.after` in `review.json` for
`hit`, `miss`, `saved`, `oversize` or `write_failed`. A failed save still
allows tests to run. The VM timeout includes cache transfers.

## Review status and exit codes

Check `status` in `review.json` before interpreting an empty list of findings.
The same status appears in the terminal and at the top of `REVIEW.md`.

| Status | Exit | Meaning |
| --- | --- | --- |
| `complete` | 0 | Every reviewer and every required follow-up stage returned usable output. Findings may still need attention. |
| `partial` | 3 | Some findings or coverage survived an incomplete review, or an automatic review paused after repeated failures. |
| `failed` | 1 | No reviewer returned usable output. |

`coverage.completed` and `coverage.total` count reviewers only. See
`agents[].outcome` for individual results, including the verifier and fixer.
Disabled stages and stages with nothing to process do not count as failures.
An explicit decision to skip a fix is valid. A proposed edit that cannot
be applied makes the review partial. A complete review does not guarantee
that all defects were found or that a patch passes tests.

Habitat rejects a reviewer's entire export if a finding points outside a
text file at the head commit or has an inverted range. Unchanged callers
are valid locations. The verifier must cover every candidate exactly once,
and duplicates must point to a kept finding. Invalid verdicts leave all
candidates visible as unverified. The fixer must account for every visible
ID exactly once, either with a fix or a reason to skip it.

An empty diff exits successfully without starting agents. Setup errors can
also exit before a report exists. Use a fresh output directory for each CI run.

## Findings

Each finding in `findings.json` and `review.json`:

| Field | |
| --- | --- |
| `rule` | the project rule's id, `bug` or `security` |
| `title` | one line |
| `severity` | `high`, `medium` or `low` (the verifier may change it) |
| `file`, `line_start`, `line_end` | where, at the head |
| `what` | what is wrong |
| `why` | for a bug, a concrete scenario; for a rule, how it is broken |
| `suggestion` | the smallest fix |
| `confidence` | `high`, `medium` or `low` |

In `review.json`, each also has its `id`, `found_by` (the reviewers) and the
`verdict` (`keep`, `reason` and, for a dropped duplicate, `duplicate_of`;
`null` when not verified) and the `fix` (`note`, and `patch` or the
`problem` that kept it out; `null` when there is none). A finding kept over its duplicates lists their
reviewers in `found_by` too.

## On GitHub pull requests

The reusable Action ships in the Habitat repository. Add an
`OPENROUTER_API_KEY` repository secret and a base branch review configuration
with a default `mind`, or pass the `model` input. After the v0.11.0 release,
save this workflow as `.github/workflows/review.yml`. Pin the Action to a
reviewed commit for production.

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
          incremental: 'true'
          inline-comments: 'true'
```

Use a trusted base checkout. Never check out or execute PR code in this
privileged workflow. Habitat fetches Git objects and verifies the event
commits before spending. External contributors need the `habitat-review`
label to be applied for that push. Check repository policies if the
`pull_request_target` event is disabled.

The Action runs `--actions-state` and keeps the latest report and a hidden
JSON spending record in a single GitHub Actions bot comment per PR.
Keep that comment intact. Deleting it resets the stored progress and
spending for that PR. Keep the same repository-wide concurrency group on
all workflows using the ledger so reservations cannot race. A new runner
skips a completed revision in incremental mode. Set `inline-comments` to
`false` for summary-only mode. The workflow also uploads the local reports
and applicable patch as an artifact.

### VMs on GitHub

When the base settings use `level = "unit"`, add `vm: 'true'` to the
Action's inputs:

```yaml
      - uses: habitat-ai-labs/habitat@v0.12.0
        with:
          github-token: ${{ github.token }}
          openrouter-api-key: ${{ secrets.OPENROUTER_API_KEY }}
          vm: 'true'
```

Before the review, the Action runs
[`images/prepare-runner.sh`](https://github.com/habitat-ai-labs/habitat/blob/main/images/prepare-runner.sh)
on the runner: it installs QEMU, opens `/dev/kvm` to the runner's user and
downloads the VM image with `habitat setup`, which checks each file against
the release's `SHA256SUMS`. It adds about a minute to a review. It needs a
Linux runner, x86-64 or ARM64. GitHub's hosted `ubuntu-latest` runners have
KVM; without KVM the VMs run in software emulation, several times slower.

In this workflow, the pull request's code runs only inside those VMs: they
have no network card, no secrets and no files from the runner but the
archive of the commit, and registry access, if the base enables it, ends
before the tests run. The model key and the GitHub token stay on the runner,
outside the VMs.

[Habitat's own workflow](https://github.com/habitat-ai-labs/habitat/blob/main/.github/workflows/review.yml)
uses `./` and `version: source` to build the trusted base with Cargo before
the tagged release exists. Other repositories can use the packaged Action
and its pinned binary version.

## Limits for now

- Static reviews check that fixes apply. Unit verification can run an
  existing suite offline. Service orchestration is still planned.
- The reviewers and the verifier run on this computer, with no shell: they
  can read the repository and write in their own workspace, nothing else.
