# Minds

A mind is the model an agent thinks with. Minds are swappable: an agent can
start with Claude and continue with a local model, because what it needs to
continue lives in its history, not in the model.
Code: [`crates/minds`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/minds/src/lib.rs) and `Runner::model_step`
in [`crates/runtime`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/runtime/src/lib.rs).

## Providers

A mind is named `provider/model`.

| Spec | Endpoint (override) | Key |
| --- | --- | --- |
| `anthropic/<model>` | `https://api.anthropic.com` (`ANTHROPIC_BASE_URL`) | `ANTHROPIC_API_KEY`, required |
| `openai/<model>` | `https://api.openai.com/v1` (`OPENAI_BASE_URL`) | `OPENAI_API_KEY`, optional |
| `openrouter/<vendor>/<model>` | `https://openrouter.ai/api/v1` (`OPENROUTER_BASE_URL`) | `OPENROUTER_API_KEY`, required |
| `fireworks/<model>` | `https://api.fireworks.ai/inference/v1` (`FIREWORKS_BASE_URL`) | `FIREWORKS_API_KEY`, required |
| `ollama/<model>` | `http://localhost:11434/v1` (`OLLAMA_HOST`) | none |

- **OpenRouter** gives access to hundreds of models from many vendors with one
  key. The model keeps the name listed on
  [openrouter.ai/models](https://openrouter.ai/models), after `openrouter/`:
  `openrouter/<vendor>/<model>`.
- **Fireworks** serves open-weight models. Short names are expanded to its
  catalog: `fireworks/glm-5p3-flash` calls
  `accounts/fireworks/models/glm-5p3-flash`. Full names
  (`fireworks/accounts/<account>/models/<name>`) are kept as they are.
- `openai/` works with any other OpenAI-compatible server (vLLM, LM Studio and
  others) by pointing `OPENAI_BASE_URL` at it.

Keys are read from environment variables for now. They will move to the
broker, so that a key is never visible inside a body.

## A model step

`Runner::model_step` follows the same rule as every step (intent, action,
result) and adds three things:

1. **Request digest.** The request (system prompt, messages, `max_tokens`) is
   hashed with SHA-256 and recorded as `request_digest` in the `model_call`
   record.
2. **Replay by digest, not by mind.** If the step already has an answer and
   the digest matches, the answer is replayed, even if the agent now runs
   with a different mind. If the digest differs, the prompt changed and the
   runner stops with a `Divergence` error.
3. **Budget.** Before calling a model, the runner compares what the agent has
   spent with `limits.budget_usd`. If the budget is used up it stops with
   `BudgetExhausted`. Replays are free and always allowed.

What is recorded:

```json
{"seq":12,"kind":"model_call","step":5,"mind":"ollama/qwen3",
 "request_digest":"sha256:6d5903f8...",
 "response":{"text":"Acme is the cheapest...","model":"qwen3",
             "usage":{"input_tokens":80,"output_tokens":20},"cost_usd":0.0}}
```

## Cost

Cost is `input_tokens × input price + output_tokens × output price`, with
prices in US dollars per million tokens. Habitat does not ship a price table,
because prices change often and a wrong price silently breaks the budget:

- **OpenRouter reports the cost of every call** (`usage.cost`, in credits,
  which are US dollars). Habitat uses it, so the budget works with no flags.
- `ollama/` models cost `0`.
- For other providers (Anthropic, OpenAI, Fireworks), pass the price:
  `--price-in 3 --price-out 15`. A reported cost always wins over a computed one.
- Without a price, `cost_usd` is left out of the record, the answer does not
  count toward the budget, and the CLI says so.

Spend is rebuilt from the log on every start, so it survives crashes and moves.

## Try it

No local model needed. With [OpenRouter](https://openrouter.ai):

```powershell
$env:OPENROUTER_API_KEY = "sk-or-..."
habitat create report --goal "Weekly supplier price report" --done "report written"
habitat run report --demo --mind openrouter/<vendor>/<model>   # name from openrouter.ai/models
```

With [Fireworks](https://fireworks.ai):

```powershell
$env:FIREWORKS_API_KEY = "fw_..."
habitat create report2 --goal "Weekly supplier price report" --done "report written"
habitat run report2 --demo --mind fireworks/glm-5p3-flash --price-in <USD> --price-out <USD>
```

With [Ollama](https://ollama.com), if your machine can run models:

```powershell
ollama pull qwen3
habitat run report3 --demo --mind ollama/qwen3
```

With Claude:

```powershell
$env:ANTHROPIC_API_KEY = "sk-ant-..."
habitat run report --demo --mind anthropic/<model> --price-in <USD> --price-out <USD>
```

The demo uses the mind for step 5 (the summary); the other steps stay
simulated. Use a new agent: an agent whose step 5 was recorded by the
simulated mind will report a divergence, because the prompt is different.

## Tool use

Requests can carry tools (`ToolSpec`: name, description, JSON Schema) and
messages can carry tool calls and tool results. Both API shapes are mapped:
Anthropic `tool_use` / `tool_result` blocks, and OpenAI `tool_calls` / `tool`
messages. The agent loop that uses them is described in
[agent-loop.md](agent-loop.md).

## Reasoning

`HttpMind::with_reasoning_effort` asks reasoning models to think before
answering: `reasoning: {"effort": ...}` for OpenRouter, `reasoning_effort` for
other OpenAI-style providers. Reasoning returned by the provider (`reasoning`
or `reasoning_content`, and OpenRouter's `reasoning_details`) is kept in the
answer and sent back with the assistant message on later turns. Anthropic
extended thinking is not supported yet.

## Not built yet

- Streaming answers.
- Retries with backoff for rate limits and overloaded providers.
- Keys through the broker instead of environment variables.
