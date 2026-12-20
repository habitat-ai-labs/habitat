# Review a change with agents

A toy Python shop with a branch that plants seven problems on purpose, to try
[`habitat review`](../../docs/guides/reviewing-code.md) and compare models.

| File | |
| --- | --- |
| [`make_shop.py`](make_shop.py) | Builds the shop as a git repository with two branches |
| [`settings/`](settings) | Its `.habitat/review/`: three reviewers, the verifier, the fixer, and the shop's rules |
| [`expected.md`](expected.md) | What a good review finds |

## Try it

You need `habitat`, `git`, Python 3 and a model key (for example
`OPENROUTER_API_KEY` in `~/.habitat/env`).

1. Build the shop in a new folder:

   ```bash
   python make_shop.py shop
   ```

   ```text
   Made /home/you/shop: branch `main`, and `add-discounts` to review.
   ```

2. Review the branch. It takes a minute or two and costs a few cents at
   most (the settings cap it at $0.30):

   ```bash
   habitat review --repo shop --base main --head add-discounts --mind openrouter/deepseek/deepseek-v4.1-flash-1214
   ```

   It ends with how many findings were kept, one line per finding, and
   where the report is:

   ```text
   5 finding(s) to look at, of 8 found; 3 dropped by the verifier. Spent $0.0210.
     F1 high   shop/db.py:19 SQL built with an f-string from the email
     ...
   Report: ~/.habitat/agents/review-.../workspace/REVIEW.md
   ```

   Your numbers will differ: they depend on the model.

3. Open `REVIEW.md` and compare it with [`expected.md`](expected.md).

4. Take the fixes and look at them:

   ```bash
   cd shop
   git switch add-discounts
   git apply ~/.habitat/agents/review-.../workspace/fixes.patch
   git diff
   ```

Run step 2 again and it resumes: nothing is asked of the model twice. Run it
with another `--mind` to compare models: that is a new review, with its own
report, next to the first one.

## Run the shop's tests in VMs (experimental)

With `--unit`, the settings on `main` also run the shop's tests in isolated
VMs, on the branch and on the branch with the fixes, and turn up to three
findings into regression tests that run on their own. Nothing runs on your
computer: each run is a fresh VM with no network.

1. Download the VM image once, if you haven't:

   ```bash
   habitat setup
   ```

2. Build the shop in a new folder, with `--unit`:

   ```bash
   python make_shop.py shop-unit --unit
   ```

   ```text
   Made /home/you/shop-unit: branch `main`, and `add-discounts` to review, with its tests run in VMs.
   ```

3. Review it as in step 2 above, with `--repo shop-unit`. It takes a few
   minutes more: up to eight VMs boot, one after another.

   ```text
   Running unit checks in isolated VMs...
   Unit checks: passed_both
   Regression F1: reproduced_fixed
   ```

   `passed_both` means the shop's tests passed on the branch and with the
   fixes. `reproduced_fixed` means the test written for that finding failed
   on the branch and passed with its fix. The other outcomes are in
   [Run existing tests in isolated VMs](../../docs/guides/reviewing-code.md#run-existing-tests-in-isolated-vms-experimental).
