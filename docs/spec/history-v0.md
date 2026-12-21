# Habitat history format, version 0 (draft)

> **Status:** draft for discussion. Breaking changes are expected until v1.
> Comments are welcome as issues or pull requests against this file.

## 1. Purpose

An agent in Habitat **is its history**. The history is everything needed to
bring the agent back to life in a new body and continue from its last step:
what it is for, what it has done, what it remembers, and which secrets it may
use. Bodies (machines) are disposable; the history is the only thing that
persists and travels.

This document defines the history so that:

- any Habitat body can resume any agent, regardless of where it ran before;
- the history can be stored in any S3-compatible bucket or on local disk;
- other projects can read and write it without depending on Habitat's code.

### Non-goals for v0

- Live migration of memory or running processes. Moving an agent means
  starting a new body and resuming from the history.
- Running the same agent in two bodies at once. Forking is a future extension.
- Defining how a model should reason. The history records what happened, not
  how to think.

## 2. Terms

| Term | Meaning |
| --- | --- |
| Agent | A goal-driven program with an identity and a history. |
| Mind | The model the agent calls to think. Swappable. |
| Body | The environment where the agent executes: a microVM, a server, a device. |
| History | The portable state defined in this document. |
| Step | One unit of work: an intent followed by the recorded result of a model or tool call. |
| Committed step | A step whose result is recorded in the log. |
| Lease | Proof that exactly one body may act for an agent right now. |

## 3. Layout

A history is a directory (locally) or a key prefix (in object storage):

```text
<agent-id>/
  agent.json          manifest: identity, goal, limits, lifecycle state, format version
  log/
    000000.jsonl      append-only log segments, one JSON object per line
    000001.jsonl
  memory/
    working.md        short-term notes for the current task
    episodes/         summaries of past work, one file per episode
    facts.json        durable facts and preferences
    skills/           reusable procedures the agent learned
  workspace/
    manifest.json     map of path -> content hash for the agent's files
  chunks/
    <blake3-hash>     content-addressed file contents, shared across snapshots
  lease.json          current lease (see section 7)
  legacy.md           written on retirement
```

Memory is stored as plain Markdown and JSON on purpose: it must stay readable
and usable after the model that wrote it no longer exists.

## 4. Manifest (`agent.json`)

```json
{
  "format_version": 0,
  "agent_id": "agt_01JH4X...",
  "name": "watcher",
  "goal": {
    "objective": "Track prices of 40 suppliers and keep a weekly report",
    "done_when": "report delivered 8 weeks in a row"
  },
  "limits": { "budget_usd": 30.0, "ttl_days": 90 },
  "state": "working",
  "created_at": "2026-12-03T05:20:00Z",
  "secrets": ["secret://email/smtp", "secret://suppliers/portal-session"],
  "mind": "openrouter/<vendor>/<model>",
  "instructions_digest": "sha256:2be53e24...",
  "permissions": { "egress_allow": ["supplier-a.com", "supplier-b.com"] }
}
```

Rules:

- `goal.done_when` is required. An agent without a done condition is invalid.
- `secrets` lists **references only**. A value must never appear anywhere in the history.
- `state` is one of `born`, `working`, `sleeping`, `moving`, `retired`.
- `wake_at` (optional) is when a sleeping agent wakes, RFC 3339.
- `mind` (optional) is the default mind. `instructions_digest` (optional) is the
  digest of the current instructions; their text lives in the log.
- `parent` (optional) is the name of the agent that spawned this one. A child
  works for its parent: it stops when its parent stops, and its budget was set
  aside from its parent's.
- `waiting` (optional), while it sleeps for its children: `children` (names)
  and `any` (wake when the first ends instead of all). `wake_at` is when it
  stops waiting anyway.
- `halt` (optional), while it is not running after a run that stopped before
  the goal: `kind` (`retrying`: a runtime runs it again at `retry_at`;
  `blocked`: it waits for a person), `reason`, and `retry_at` (RFC 3339).
  `failures` (optional, default 0) counts such runs in a row.

## 5. Log

The log is append-only and stored as JSON Lines: one JSON object per line,
chosen over SQLite so that histories stay portable, readable and easy to audit.
A record is flushed to disk before the agent continues. A final line that
cannot be parsed is treated as a write interrupted by a crash and ignored.
Each line has a `kind` field. v0 kinds:

| `kind` | Written when | Key fields |
| --- | --- | --- |
| `born` | The agent is created | `goal`, `limits` |
| `step_intent` | Before a step runs | `step`, `description` |
| `model_call` | After a model responds | `step`, `mind`, `request_digest`, `response`, optional `purpose` (`compact` for a memory summary) |
| `tool_call` | After a tool returns | `step`, `tool`, `idempotency_key`, `result` |
| `moved` | After a successful move | `from_body`, `to_body` |
| `state` | When the lifecycle state changes | `state` |
| `instructions` | When instructions are set or replaced | `digest`, `text` |
| `mind` | When the default mind is set or changed | `mind` |
| `sleep` | When the agent goes to sleep | `until`, optional `reason` |
| `mutated` | When the agent is given a new goal | `goal`, `limits`, `first_step` |
| `legacy` | When the agent retires | `text` |
| `granted` | The owner gives a permission on a machine | `permission`, `body` |
| `revoked` | A permission is taken away (by the owner, on move, on retirement) | `permission`, `reason` |
| `spawned` | The agent spawns a child; `budget_usd` of its budget is set aside for it | `child`, `child_id`, `budget_usd` |
| `child_budget` | The parent sets aside more of its budget for an existing child | `child`, `added_usd` |
| `spawned_by` | The agent is created as a child of another | `parent`, `parent_id` |
| `wait` | The agent sleeps until its children end (all, or `any`), or until a time | `children`, `any`, `until` |
| `collected` | The agent receives what a child that ended left: the budget it did not spend, and its files under `children/<child>/` | `child`, `returned_usd`, `files` |
| `limits` | The budget or lifetime changes and the goal stays | `limits` |
| `halted` | A run stopped before the goal was met | `halt` (`retrying` or `blocked`), `reason`, optional `retry_at` |

The amount set aside for children is the sum of `spawned.budget_usd`
and `child_budget.added_usd` minus the sum of `collected.returned_usd`,
with a floor of zero. Each `added_usd` is a positive increment in USD,
not a replacement total. It can reserve an extension or account for a
provider response that already cost more than the reservation. It does
not record another model call. When the child's limit changes, the child
records `limits` in its own history.

In a `model_call` response, `cost_usd` is what the call cost; when the
provider reported none, it is an estimate at a default price and
`cost_estimated` is `true`. Either way it counts toward the budget.

A tool that changes its own agent's history (`agent.spawn`, `agent.result`)
does not write a separate entry: it puts the entries in its `tool_call`
result, under `recorded` (for example one `spawned` entry), so the step and
its effect are a single record. Readers treat those entries as if they
followed the `tool_call`.

Every entry also carries `seq` (a strictly increasing integer) and `at` (an
RFC 3339 timestamp). Example:

```json
{"seq":41,"at":"2026-12-03T05:31:02Z","kind":"step_intent","step":12,"description":"collect prices from supplier-a.com"}
{"seq":42,"at":"2026-12-03T05:31:09Z","kind":"tool_call","step":12,"tool":"browser.collect","idempotency_key":"agt_01JH4X:12:browser.collect","result":{"items":38}}
```

### Commit rule

1. Write `step_intent` before doing anything.
2. Run the step.
3. Write the result (`model_call` or `tool_call`).

A step is **committed** once its result is in the log. An intent without a
result means the step may or may not have happened.

## 6. Resuming

To resume an agent in a new body:

1. Acquire the lease (section 7).
2. Restore the workspace from `workspace/manifest.json` and `chunks/`.
3. Replay the log. For committed steps, use the recorded results: do **not**
   call the model or the tool again.
4. For the last uncommitted intent, if any:
   - if the tool is read-only, run it again;
   - if the tool has external effects, check with the tool using the
     `idempotency_key` whether it already happened before running it again.
5. Continue from the next step.

### External effects

Tools are classified as **read-only** (fetching a page) or **effectful**
(sending an email, paying, opening a pull request). Effectful tools must accept
an idempotency key so that a resumed agent never does the same thing twice.

## 7. Lease: one body at a time

Only one body may act for an agent. `lease.json` holds:

```json
{ "body": "my-server", "holder": "habitatd@my-server", "expires_at": "2026-12-03T05:41:00Z", "generation": 17 }
```

A body acquires or renews the lease with a **conditional write** (compare and
swap on `generation`). A body that cannot renew its lease must stop acting.
This works on local disk and on S3-compatible storage without a database.

## 8. Encryption

Everything under the agent prefix except `lease.json` is encrypted with a key
held by the owner, using XChaCha20-Poly1305. The storage provider never sees
plaintext. Key management details are an open question for v0.

## 9. Retirement

When the done condition is met or a limit is reached:

1. Write `legacy.md`: what the agent did, results, and lessons worth keeping.
2. Revoke every secret reference.
3. Write `{"kind":"state","state":"retired"}` to the log.
4. Keep or delete the rest of the history according to the owner's choice.

## 10. Versioning

`format_version` in `agent.json` identifies this format. Readers must refuse
versions they do not know. Each new version documents how to migrate from the
previous one.

## 11. Open questions

- When should a log segment roll over to the next file, and how are old segments compacted?
- Should memory compaction be part of the format, or left to the runtime?
- How should browser sessions (cookies) be stored: as secrets, or as a separate encrypted object?
- Key management: per-agent keys, per-owner keys, or both?
- What is the minimal set of tool metadata needed to classify effects?
