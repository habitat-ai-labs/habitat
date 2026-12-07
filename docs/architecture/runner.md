# Runner

The runner executes an agent's steps and lets a new body continue after the
old one dies. Code: [`crates/runtime/src/lib.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/runtime/src/lib.rs).

## The rule

Every step follows three moves, in this order:

1. **Intent:** append a `step_intent` record to the log.
2. **Action:** run the tool or call the model.
3. **Result:** append a `tool_call` or `model_call` record with the result.

A step is **committed** once its result is in the log.

## What happens when a step is requested

```mermaid
flowchart TD
    A[step N requested] --> B{Result for step N<br/>in the log?}
    B -- yes --> C{Same tool as recorded?}
    C -- yes --> D[Replay: return the recorded result.<br/>The action does not run.]
    C -- no --> E[Error: divergence]
    B -- no --> F{Intent for step N<br/>already in the log?}
    F -- no --> G[Write intent]
    G --> H[Run action, resumed = false]
    F -- yes --> I[Run action, resumed = true]
    H --> J[Write result]
    I --> J
```

## Effects decide how an interrupted step resumes

| Effect | Examples | Interrupted step on resume |
| --- | --- | --- |
| `Read` | Fetch a page, read a file | Runs again. Reading twice is harmless. |
| `Model` | Ask a model to plan or summarize | Runs again if it never finished; once recorded, it is always replayed, so the same answer is never paid for twice. |
| `External` | Send an email, pay, open a pull request, write a report | Runs again with `resumed = true`. The tool must use its idempotency key to check whether the effect already happened. |

### Idempotency keys

Each step gets a stable key: `<agent_id>:<step>:<tool>`, for example
`agt_01M8X80V7J2W55M8YRGWCS8E8W:6:report.write`. It is the same on every body
and every retry. External tools attach it to what they do (an email header, a
payment's idempotency key, a marker in a file) so that a resumed step can ask
"did I already do this?" before doing it again.

### Divergence

If the agent asks for a different tool at a step that already has a recorded
result, replaying would hand it the wrong answer. The runner stops with a
`Divergence` error instead of guessing. This happens when an agent's code or
plan changed between runs.

### Failures

If an action returns an error, no result is written. The intent stays in the
log, so running the agent again retries that step (with `resumed = true`).

## Lifecycle

Opening a runner marks the agent `working` (a `state` record in the log and an
updated manifest). A retired agent cannot be run.

## Try it

```powershell
habitat create demo --goal "Weekly supplier price report" --done "report written"
habitat run demo --demo --crash-after 2     # dies right after step 2
habitat run demo --demo --crash-during 6    # runs 3 to 5, writes the report, dies before recording step 6
habitat run demo --demo                     # resumes step 6: finds the report already written, does not write it again
habitat run demo --demo                     # everything replays, nothing runs
habitat log demo
```

The demo plan has six steps: four price fetches (`Read`), one summary
(`Model`, simulated) and writing `workspace/report.md` (`External`, guarded by
its idempotency key).

The runner reports each step as `executed`, `replayed` or `resumed`. A simulated
crash exits with code 137, like a killed process; when run through `cargo run`,
cargo prints that as an error, which is expected.

## Not built yet

- Real tools (today only the demo's simulated ones). Model steps are covered
  in [minds.md](minds.md).
- Running steps inside a body (microVM); today they run in the CLI process.
