# Models

A mind is written `provider/model`:

| Provider | Key | Example |
| --- | --- | --- |
| `openrouter` | `OPENROUTER_API_KEY` | `openrouter/deepseek/deepseek-v4.1-flash-1017` |
| `anthropic` | `ANTHROPIC_API_KEY` | `anthropic/claude-sonnet-5-5` |
| `openai` | `OPENAI_API_KEY` | `openai/<model>`; any compatible API with `OPENAI_BASE_URL` |
| `fireworks` | `FIREWORKS_API_KEY` | `fireworks/<model>` (short names expand to `accounts/fireworks/models/<model>`) |
| `ollama` | none | `ollama/qwen3`; `OLLAMA_HOST` for another address |

Each provider's address can be changed with `<PROVIDER>_BASE_URL`.

## Choosing the mind

```bash
habitat create a --mind openrouter/deepseek/deepseek-v4.1-flash-1017   # at creation
habitat set a --mind anthropic/claude-sonnet-5-5                       # its default from now on
habitat run a --mind ollama/qwen3                                      # this run only
```

Switching models mid-life is safe: steps already recorded are replayed, not
asked again.

## Several minds, in order

Name more than one, first choice first. When one fails (its provider is down,
rate-limited or out of credit), the next answers. A mind whose key is not set
on this machine is left out, with a note:

```yaml
mind: [openrouter/deepseek/deepseek-v4.1-flash-1017, anthropic/claude-sonnet-5-5, ollama/qwen3]
```

```bash
habitat set a --mind "openrouter/deepseek/deepseek-v4.1-flash-1017, ollama/qwen3"
```

The run shows each hand-over, and the history keeps, with every answer, which
model gave it and why the ones before it did not. A mind that fails in a way
that does not pass by itself (a rejected key, no credit, no access, an unknown
model) is not asked again for the rest of the run; one that is down or
rate-limited is asked again at the next step. Context and answer length follow
the smallest of the minds, so the conversation fits whichever one answers. `--price-in` and
`--price-out` are the first mind's prices.

## Your models, not ours

Habitat talks to the providers directly with your keys; nothing goes through
us. Any server with an OpenAI-compatible API works through `openai/` and
`OPENAI_BASE_URL`: a gateway your company already runs (LiteLLM and the
like), vLLM, LM Studio, or a provider not listed here.

```bash
export OPENAI_BASE_URL=https://llm-gateway.internal.example.com/v1
export OPENAI_API_KEY=...
habitat set a --mind openai/our-model
```

## Cost and budget

The budget is checked before every model call, and again after each answer: an
answer that takes spending past the budget is kept in the history (it was paid
for), but its actions do not run, and the agent is blocked until you give it
more (`habitat mutate NAME --add-budget 2`, then `habitat wake NAME`). It then
runs those actions without asking the model again.

Habitat uses the cost the provider reports (OpenRouter does). For a provider
that reports none, give its prices per million tokens in the definition, or
when you run it:

```yaml
price_in: 0.27
price_out: 1.10
```

```bash
habitat run a --price-in 0.27 --price-out 1.10
```

Without a price, Habitat does not count those calls as free: it counts them at
$15 per million input tokens and $75 per million output tokens, so the budget
holds whatever the model costs, and `habitat status` says how many calls were
counted that way. Ollama costs nothing; for another free local model set both
prices to 0.

## When a provider fails

A call that fails for a reason that may pass (the provider is down or busy: a
timeout, 429 or 5xx) is tried again within the run after 5, 30 and 120 seconds.
If it still fails, the run stops and the agent waits to try again: `habitat
status` shows `Halted:` with the reason and when, and the daemon runs it again
then (after 1 minute, doubling with each failure in a row, at most an hour).
After 8 failed runs in a row, or a failure that will not pass by itself (a
rejected key, no credit, an unknown model), the agent is blocked: `habitat
status` shows `Blocked:` and what to do, and `habitat wake NAME` lets it go on
once that is fixed. Either way it resumes from its last finished step, so no
work is done twice. `HABITAT_RETRY_DELAYS=5,30,120` changes the waits within a
run (empty for none).

## Reasoning

```bash
habitat run a --reasoning high
```

Or `reasoning:` in the definition. Supported by OpenRouter and OpenAI-style
providers; the model's reasoning is kept in the log and sent back on the next
step.

## Privacy and routing

OpenRouter sends each call to one of the companies that serve the model.
Say which ones may get your agent's calls:

```yaml
privacy: zdr
```

| `privacy` | Sent as | Means |
| --- | --- | --- |
| `zdr` | `{"zdr": true, "data_collection": "deny"}` | only endpoints that keep nothing and train on nothing |
| `no-training` | `{"data_collection": "deny"}` | only providers that don't collect your data |

For more, `provider` takes OpenRouter's whole
[`provider` object](https://openrouter.ai/docs/features/provider-routing) as
JSON (`order`, `only`, `ignore`, `allow_fallbacks`, `sort`, `max_price`, ...):

```yaml
privacy: zdr
provider: {"order": ["deepinfra", "together"], "allow_fallbacks": false}
```

- Both go with every call to an `openrouter/` mind. When both set the same
  field, `privacy` wins, so `provider` can't weaken it.
- OpenRouter refuses a call that no provider can serve that way, rather
  than sending it elsewhere; `habitat status` shows its error. Pick another
  model, or loosen `provider`.
- They are in the definition, so they stay in the agent's history and travel
  with it. `habitat status` shows them on its `Provider:` line.
- A direct provider (`anthropic/`, `openai/`, `fireworks/`) can't be asked
  per call: its own data policy and your account's settings apply. With
  `privacy` set, the run warns about each such mind; `ollama/` runs on your
  computer and needs no warning.

## Answer length

Each answer may be as long as the model allows, up to 16,384 tokens (8,192
when the provider does not say). Set `max_tokens:` in the definition to change
it. An answer cut at the limit is explained to the agent, which then writes
long files in parts.

## Context and summaries

Habitat summarizes older steps when the conversation passes a quarter of the
model's context window (between 8,000 and 128,000 tokens; 24,000 when the
window is unknown). Override with `--compact-at` or `compact_at:`. Details:
[Memory](../architecture/memory.md).
