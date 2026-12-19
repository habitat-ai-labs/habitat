Defects: code that does the wrong thing. Look for:

- logic errors: wrong conditions, inverted checks, off-by-one, wrong
  variable, a case the code forgets (empty, zero, negative, missing, many);
- errors handled wrong: swallowed, lost, retried forever, or leaving state
  half changed;
- resources: files, connections or locks not released; work repeated or
  never done;
- concurrency: shared state changed without a guard, check-then-act races,
  async calls not awaited;
- types and units: wrong conversions, time zones, money as floats, encodings;
- contracts: a changed function, API, schema or event that its callers or
  readers still use the old way;
- tests that don't test what they claim, or that the change breaks.

Use `rule: bug`.
