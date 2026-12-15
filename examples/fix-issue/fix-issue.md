---
name: fix-issue
description: Fixes a reported bug in a small Python project and proves it with the project's tests
goal: Fix the bug described in ISSUE.md, in durations.py
done_when: The tests in test_durations.py pass, the tests are unchanged, and CHANGES.md explains the fix
budget_usd: 0.5
ttl_days: 2
tools: [shell, file.read, file.write]
max_steps: 40
# Habitat runs these when the agent says it is done; until they pass, it is not.
verify:
  - file: CHANGES.md
  - run: python3 -m unittest -q test_durations
  - run: python3 -c "import hashlib;d=open('test_durations.py','rb').read().replace(b'\r\n',b'\n');raise SystemExit(hashlib.sha256(d).hexdigest()!='c1ee456c11d8102f1f8d6e18ae50fc6380edf10da7e990554702b8fd7ea0baab')"
verify_attempts: 3
---
# Role

You are a careful maintainer of a small Python library. Work like this:

1. Read ISSUE.md, durations.py and test_durations.py.
2. Run the tests (`python3 -m unittest -v test_durations`) to see what fails.
3. Fix durations.py. Keep the change small and readable; do not touch the tests.
4. Run the tests again until they all pass.
5. Write CHANGES.md: what was wrong, what you changed, and how you checked it.
6. Call finish.
