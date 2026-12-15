# Fix an issue, with proof

An agent gets a small Python project with a bug report, fixes the code, and
finishes only when Habitat's own checks pass, not when the model says so:

- `CHANGES.md` exists;
- the project's tests pass (`python3 -m unittest`);
- the tests are the ones it was given (their SHA-256 is in the definition, so
  editing a test to make it pass does not count).

It runs in its own VM (Python is there; no network is needed) and costs a
few cents with a small model.

## Run it

From this folder, in PowerShell:

```powershell
habitat create --from fix-issue.md --mind openrouter/deepseek/deepseek-v4.1-flash-1214
New-Item -ItemType Directory -Force "$HOME\.habitat\agents\fix-issue\workspace" | Out-Null
Copy-Item project\* "$HOME\.habitat\agents\fix-issue\workspace\"
habitat run fix-issue
```

On macOS and Linux:

```bash
habitat create --from fix-issue.md --mind openrouter/deepseek/deepseek-v4.1-flash-1214
mkdir -p ~/.habitat/agents/fix-issue/workspace
cp project/* ~/.habitat/agents/fix-issue/workspace/
habitat run fix-issue
```

Then look at what it did:

```bash
habitat status fix-issue       # spent, steps, checks
habitat log fix-issue          # every step, including any `finish` the checks refused
```

Its fixed `durations.py` and `CHANGES.md` are in its workspace, and its
legacy in `legacy.md`. Compare with the original in `project/`.

## Things to try

- **Refused finish.** If it calls `finish` before the tests pass, the run
  shows `checks failed: ...` and it keeps working. After 3 refusals in a row
  it is blocked; `habitat wake fix-issue` gives it 3 more.
- **Cut off.** Close the terminal or press Ctrl+C in the middle of the run.
  `habitat status fix-issue` says its last run was cut off; `habitat run
  fix-issue` (or the daemon) resumes from its last step without repeating it.
- **Be told.** `habitat notify --webhook https://hooks.slack.com/services/...`
  before running it, and you hear when it finishes or needs you.
- **Another model.** Create it again with another `--mind`, or several
  (`--mind "openrouter/a, openrouter/b"`), and compare cost and steps.
