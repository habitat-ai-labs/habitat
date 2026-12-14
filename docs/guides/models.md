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

The budget is checked before every model call. Habitat uses the cost the
provider reports (OpenRouter does); otherwise pass prices per million tokens:

```bash
habitat run a --price-in 0.27 --price-out 1.10
```

Ollama costs nothing. `habitat status` shows what was spent.

## Reasoning

```bash
habitat run a --reasoning high
```

Or `reasoning:` in the definition. Supported by OpenRouter and OpenAI-style
providers; the model's reasoning is kept in the log and sent back on the next
step.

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
