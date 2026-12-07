# Memory

An agent that runs for hours or weeks cannot send its whole past to the
model on every step: the cost grows with every step and eventually the model's
context is full. Habitat gives agents two layers of memory, both kept in the
log so they move with the agent.
Code: [`crates/runtime/src/memory.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/runtime/src/memory.rs).

## Working memory

The conversation sent to the model. When it passes a threshold, the loop
takes a **compact** step. The threshold follows the model:

| Source | Threshold |
| --- | --- |
| `run --compact-at` or `compact_at` in the definition | As set |
| The model's context window: published by OpenRouter (`GET /models`), or `context_window` in the definition | A quarter of it, between 8,000 and 128,000 tokens |
| Otherwise | 24,000 tokens |

Summarizing has a cost beyond the summary call: it changes the start of the
conversation, which defeats providers' prompt caching (OpenRouter bills
cached input at a small fraction of the normal price). A model with a large
window should summarize rarely. In a real run with a 1M-token model and the
old fixed 24,000 limit, the agent summarized twice and then fetched four pages
again because the summary had dropped details it needed; with the threshold
derived from the model it would not have summarized at all.

The compact step:

1. It cuts the conversation in two. It keeps at least the latest turn, plus as
   many recent messages as fit in half the threshold; the cut always falls
   before a model answer, so tool calls and their results stay together.
   Keeping the recent part small leaves the conversation well under the
   threshold after the summary, so the agent does not summarize again right
   away. (The first version kept the last 6 messages whatever their size; in a
   real run that left 24k tokens after a summary and triggered a second one
   three steps later.)
2. It asks the mind to summarize the older part: what was done, every finding
   with exact values, what failed, and what is left.
3. The conversation becomes: the opening message with the summary, followed by
   the newest messages.

It only summarizes when the older part is at least a quarter of the
threshold, so a summary is always worth its cost and the agent never
summarizes on every step. Sizes are estimated at four characters per token.
The system prompt is not counted, because a summary cannot make it smaller.

The compact step is a model call recorded with `"purpose": "compact"`:

```json
{"seq":21,"kind":"model_call","step":9,"mind":"openrouter/...","purpose":"compact",
 "request_digest":"sha256:...","response":{"text":"I fetched the prices page...", "cost_usd":0.0004}}
```

On resume, the loop sees that purpose at that step and replays the summary at
the same point, so the rebuilt conversation is exactly the one the agent had.
The summary counts toward the budget like any model call.

## Facts

Short notes the agent saves on purpose with two tools:

| Tool | Input | Effect |
| --- | --- | --- |
| `memory.save` | `key`, `value` (up to 1,000 characters) | Saves or replaces a fact |
| `memory.forget` | `key` | Removes a fact |

Facts appear in every prompt under "What you remember" and survive any number
of summaries. An agent keeps at most 100. They are rebuilt from the log by
replaying these tool calls in order.

`habitat memory NAME` shows an agent's facts and its latest summary.

## Try it

```powershell
habitat run prices --compact-at 2000   # a low threshold, to see summaries happen
habitat memory prices
habitat log prices                     # compact steps show as "(compact)"
```

## Not built yet

- Search over past episodes (today only the latest summary is in the prompt;
  older ones stay in the log).
- Memory that outlives one goal, for agents that are given new goals.
- Token counts from the provider instead of an estimate.
