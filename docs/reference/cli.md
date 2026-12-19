# Command reference

Generated from `habitat <command> --help`. Every command also takes
`--home DIR` (same as `HABITAT_HOME`, default `~/.habitat`).

## Create and configure

### `habitat init`

```text
Write a definition file to start from, `NAME.md` in this folder: edit it, then `habitat create --from NAME.md`. Keep it in git with your code

Usage: habitat init [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent (a-z, 0-9, `-`, `_`), also the file's name

Options:
      --mind <MIND>            Its mind, for example `openrouter/<vendor>/<model>`
      --allow-domain <DOMAIN>  A domain its work needs. Repeat for more
      --dir <DIR>              Write it in this folder instead of the current one
      --force                  Replace the file if it exists
```

### `habitat create`

```text
Create an agent from flags, from a definition file, or both (flags win)

Usage: habitat create [OPTIONS] [NAME]

Arguments:
  [NAME]  Name of the agent (a-z, 0-9, `-`, `_`). Can come from the file's `name`

Options:
      --from <FILE>            A Markdown definition: optional frontmatter (goal, done_when, mind, budget_usd, tools, ...) and a body with the agent's prompt. A plain AGENTS.md works too
      --goal <GOAL>            What the agent should achieve
      --done <DONE>            How its owner checks that the goal is met
      --budget <BUDGET>        Maximum spend in US dollars (default 10)
      --ttl-days <TTL_DAYS>    Maximum lifetime in days (default 30)
      --mind <MIND>            Default mind, for example `openrouter/<vendor>/<model>`
      --allow-domain <DOMAIN>  A domain its work needs (subdomains included); `*` for any. Repeat for more. Saved in its definition, so it travels with the agent
      --input <NAME=VALUE>     A value it is created with, `name=value`: filled in where its goal, done condition or definition say `{{name}}`, and shown to it. Repeat for more. One definition, many agents: one per ticket, per customer, per file
```

### `habitat set`

```text
Update an agent's definition, default mind or domains. Every change is kept in the log

Usage: habitat set [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
      --from <FILE>            A new definition file. Its goal, done condition, budget and lifetime, if set, must match the agent's: those are fixed at creation
      --mind <MIND>            New default mind
      --allow-domain <DOMAIN>  The domains its work needs, replacing the ones it had; `*` for any. Repeat for more. Saved in its definition, so they travel with it
```

## Run and watch

### `habitat run`

```text
Run an agent in a body with a given mind

Usage: habitat run [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
      --body <BODY>            Where it runs: `vm` (its own VM: no network card, sees only its workspace) or `host` (on this computer, as you, with your grants). Defaults to the definition's `body`, else `vm` [possible values: host, vm]
      --browser <BROWSER>      The browser it drives: `lightpanda` (inside its VM) or `cdp:wss://...` (any CDP endpoint; `{{secret:NAME}}` placeholders are filled from granted secrets). Defaults to the definition's
      --memory <MIB>           Memory for its VM, in MiB. Defaults to the definition's `memory`, else 384, or 1024 with `browser: lightpanda`
      --mind <MIND>            Model to think with, for this run: `anthropic/<model>`, `openai/<model>`, `openrouter/<vendor>/<model>`, `fireworks/<model>` or `ollama/<model>`. Defaults to the agent's own mind. With --demo, it writes the summary in step 5
      --max-steps <STEP>       Stop after this step number, counting steps already in the log (default 60)
      --reasoning <EFFORT>     Ask the mind to reason with this effort before each answer. Supported by OpenRouter and OpenAI-style providers [possible values: none, minimal, low, medium, high, xhigh, max]
      --compact-at <TOKENS>    Summarize older steps when the conversation passes this many tokens, estimated. Default: a quarter of the model's context window, from 8000 to 128000 (24000 when the window is unknown)
      --allow-domain <DOMAIN>  For this run only, the domains it may reach (subdomains included), instead of its saved ones. Repeat for more. To keep them, use `habitat set NAME --allow-domain`. Without either, any domain is allowed
      --price-in <USD>         Price of the mind's input, in US dollars per million tokens. Used for the budget
      --price-out <USD>        Price of the mind's output, in US dollars per million tokens. Used for the budget
      --demo                   Run the built-in demo plan (simulated, no model or network needed)
      --crash-after <STEP>     Demo only: exit right after this step is recorded
      --crash-during <STEP>    Demo only: exit in the middle of this step, after its intent and before its result
      --delay-ms <MS>          Demo only: pause before each executed step, in milliseconds [default: 400]
```

### `habitat list`

```text
List agents, children under the agent that spawned them

Usage: habitat list [OPTIONS]

Options:
```

### `habitat status`

```text
Show an agent's goal, state and progress

Usage: habitat status [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
```

### `habitat log`

```text
Show an agent's log

Usage: habitat log [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
      --json        Print raw JSON lines instead of a table
```

### `habitat memory`

```text
Show what an agent remembers: its facts and its latest summary

Usage: habitat memory [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
```

## Lifecycle

### `habitat sleep`

```text
Put an agent to sleep until a time. `run` continues it after that time

Usage: habitat sleep [OPTIONS] --until <UNTIL> <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
      --until <UNTIL>    When to wake: 2026-12-05T08:00:00Z, 2026-12-05, or a duration such as 2h, 3d, 1w
      --reason <REASON>  Why it sleeps, kept in the log
```

### `habitat wake`

```text
Wake a sleeping agent now, or let a blocked one go on

Usage: habitat wake [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
```

### `habitat mutate`

```text
Give an agent a new goal. Its history, memory and files stay; a retired agent comes back to work. The change is kept in the log. With only --add-budget or --ttl-days, it keeps its goal and gets more budget or time

Usage: habitat mutate [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
      --from <FILE>          A new definition for the new goal: its frontmatter `goal`, `done_when`, `budget_usd`, `ttl_days` and `mind` apply, and its body becomes the prompt
      --goal <GOAL>          The new goal (or `goal` in the definition)
      --done <DONE>          How its owner will check the new goal (or `done_when` in the definition)
      --add-budget <USD>     Dollars to add to its budget
      --ttl-days <TTL_DAYS>  New lifetime in days, counted from its birth
```

### `habitat retire`

```text
Retire an agent before it meets its goal, leaving its legacy in legacy.md. The agents it spawned stop too

Usage: habitat retire [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
      --reason <REASON>  Why it is retired, kept in its legacy
```

### `habitat daemon`

```text
Keep agents on schedule: wake sleeping agents when their time comes and run them, start the children agents spawn, and retire agents whose lifetime ended. Runs until stopped (Ctrl+C), checking every --interval seconds

Usage: habitat daemon [OPTIONS]

Options:
      --once                     Check once and exit, for a scheduler such as cron or Task Scheduler
      --interval <SECONDS>       Seconds between checks [default: 60]
      --max-parallel <N>         Run at most this many agents at once. Default: as many as fit in half of this machine's memory, each counted at its VM's size
      --stall-minutes <MINUTES>  Stop a run that writes nothing to its history or its output for this many minutes, and try it again later [default: 30]
      --detach                   Start in the background, with no window, and return at once (what the service does on Windows)
```

### `habitat service install`

```text
Register the daemon for this Habitat home and start it: a systemd user service on Linux, a launchd agent on macOS, a sign-in entry on Windows. No administrator needed

Usage: habitat service install [OPTIONS]

Options:
      --with-keys   Copy the model keys set in this terminal (OPENROUTER_API_KEY and the like) to `env` in Habitat's home, readable only by you, where the daemon reads them
```

### `habitat service uninstall`

```text
Stop the daemon and remove the registration

Usage: habitat service uninstall [OPTIONS]

Options:
```

### `habitat service status`

```text
Whether the daemon is registered and running

Usage: habitat service status [OPTIONS]

Options:
```

### `habitat notify`

```text
Be told when an agent meets its goal, is blocked or stops: a webhook (Slack, Discord, any JSON POST) or a command on this machine. Without options, shows what is set

Usage: habitat notify [OPTIONS]

Options:
      --webhook <URL>      An address that receives each event as a JSON POST (`text` and `content` hold the message, for Slack and Discord)
      --command <COMMAND>  A command to run for each event, with the event as JSON on its input and in HABITAT_EVENT, HABITAT_AGENT and HABITAT_TEXT
      --on <EVENTS>        Which events: finished, blocked, stopped, retrying. Default: finished, blocked and stopped
      --off                Stop telling anything
      --test               Send a test event now
```

## Agents that spawn agents

See [Agents that spawn agents](../guides/orchestration.md).

### `habitat spawn`

```text
Make a child agent that works for PARENT: from a definition or flags, with part of PARENT's budget, within PARENT's lifetime and domains, and no more permissions than PARENT holds. PARENT needs `habitat grant PARENT --spawn`. When PARENT stops, its children stop too

Usage: habitat spawn [OPTIONS] <PARENT> [NAME]

Arguments:
  <PARENT>  The agent the child works for
  [NAME]    Name of the child. Default: PARENT-<definition name>-N. Spawning a name that is already PARENT's child does nothing, so a script can run again safely

Options:
      --from <FILE>            A Markdown definition, as for `habitat create`
      --goal <GOAL>            What the child should achieve
      --done <DONE>            How its parent checks that the goal is met
      --budget <BUDGET>        Dollars set aside for it from PARENT's budget (default: the definition's `budget_usd`, else 1, at most what PARENT has left)
      --ttl-days <TTL_DAYS>    Lifetime in days (default and at most: what PARENT has left)
      --mind <MIND>            Its mind (default: the definition's, else PARENT's)
      --allow-domain <DOMAIN>  A domain its work needs; one PARENT reaches. Repeat for more. Default: the definition's, else PARENT's
      --input <NAME=VALUE>     A value it is created with, `name=value`, as for `habitat create`
      --shell                  Let it run programs in a shell, if PARENT may
      --browser                Let it open pages in your browser, if PARENT may
      --read <DIR>             Let it read this folder, inside one PARENT may read. Repeat for several
      --write <DIR>            Let it change this folder, inside one PARENT may change. Repeat for several
      --secret <NAME>          Let it use this secret, if PARENT may. Repeat for several
      --mcp <NAME>             Let it use this MCP server, if PARENT may. Repeat for several
      --file <PATH>            A file or folder of PARENT's workspace (relative to it), copied to the same place in the child's. Repeat for several
      --spawn                  Let it spawn its own children: as many as PARENT may and one level less, unless --max-children or --max-depth say fewer
      --max-children <N>       With --spawn: how many children it may spawn in all
      --max-depth <N>          With --spawn: how many levels below it
```

### `habitat wait`

```text
Wait until PARENT's children end: here, until they do (for a script or a terminal), or with --sleep, by putting PARENT to sleep without a body until they do; the daemon then wakes it, and it is told what they left

Usage: habitat wait [OPTIONS] <PARENT> [CHILDREN]...

Arguments:
  <PARENT>       The agent whose children to wait for
  [CHILDREN]...  Children to wait for. Default: all whose results it has not received

Options:
      --any             Stop waiting when the first of them ends, instead of all
      --timeout <WHEN>  Stop waiting after this long (`30m`, `2h`, `1d`) or at this time. Default: here, no limit; with --sleep, the end of PARENT's lifetime
      --sleep           Put PARENT to sleep until then instead of waiting here
```

### `habitat result`

```text
Show what PARENT's children left, and give it to PARENT once they end: the budget they did not spend, and their legacy and exported files (`exports` in their definition) under `children/<name>/` in its workspace

Usage: habitat result [OPTIONS] <PARENT> [CHILDREN]...

Arguments:
  <PARENT>       The agent the children work for
  [CHILDREN]...  Children to read. Default: all of them

Options:
      --json        Print JSON, one object per child, for scripts
```

## Review code

See [Reviewing code](../guides/reviewing-code.md).

### `habitat review`

```text
Review a change to a git repository with agents: reviewers side by side, a verifier that keeps or drops each finding, and a fixer that proposes a patch for each one kept. Settings come from .habitat/review/review.toml at the base commit. Running it again resumes it. Writes REVIEW.md, review.json and fixes.patch

Usage: habitat review [OPTIONS]

Options:
      --base <BASE>      The branch or commit the change goes into [default: main]
      --head <HEAD>      The change: a branch or commit [default: HEAD]
      --repo <REPO>      The repository (any folder inside it) [default: .]
      --mind <MIND>      The mind of every agent that does not name its own (default: the settings' `mind`)
      --budget <BUDGET>  Dollars for the whole review (default: the settings', else 1)
      --out <DIR>        Where to write REVIEW.md, review.json and fixes.patch (default: the review agent's workspace)
```

## Move between machines

### `habitat move`

```text
Move an agent to another machine. It stops living here and resumes there from its last step: over SSH in one command (`--to ssh://user@host`), or through a bundle file that `habitat import` brings in on the other side

Usage: habitat move [OPTIONS] --to <ssh://HOST|FILE> <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
      --to <ssh://HOST|FILE>  Where to: `ssh://[user@]host[:port]` (encrypted to that machine's key and imported there), or a bundle file to write, such as `agent.habitat`
      --install               Over SSH: install Habitat on the other machine first if it is missing
      --recipient <KEY|FILE>  Encrypt to this public key (`age1pq1...`, from `habitat key` on the receiving machine) or to the keys in this file. Repeat for several. Without it, the bundle is locked with a passphrase
      --no-encrypt            Write the bundle without encryption. Anyone with the file can read the agent
```

### `habitat import`

```text
Bring an agent in from a bundle file made by `habitat move`

Usage: habitat import [OPTIONS] <FILE>

Arguments:
  <FILE>  The bundle file, or `-` to read it from standard input

Options:
      --identity <FILE>  Identity file to open bundles encrypted to a key. Defaults to this machine's key (see `habitat key`)
```

### `habitat key`

```text
Print this machine's public key, creating its key the first time. Other machines encrypt bundles to it with `habitat move --recipient`

Usage: habitat key [OPTIONS]

Options:
```

## Bodies, permissions and secrets

### `habitat bodies`

```text
Show where agents can run on this machine: the host, and which VM backends are ready or what each one is missing

Usage: habitat bodies [OPTIONS]

Options:
```

### `habitat setup`

```text
Install what VMs need on this machine (QEMU, the hypervisor, KVM access) and download the VM image, asking before each step

Usage: habitat setup [OPTIONS]

Options:
  -y, --yes         Run every step without asking
```

### `habitat grant`

```text
Let an agent reach beyond its workspace on this machine, as you: run a shell, open pages in your browser, read or write a folder, use secrets and MCP servers. Recorded in its log; dropped when it moves away or retires

Usage: habitat grant [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
      --shell             Run programs in a shell, as you
      --browser           Open pages in your browser (`browser.show`)
      --read <DIR>        Read files in this folder. Repeat for several
      --write <DIR>       Read and write files in this folder. Repeat for several
      --secret <NAME>     Let the broker use this secret from `habitat secret` in the agent's requests to the secret's domains. Repeat for several
      --mcp <NAME>        Let it use the tools of this MCP server from `habitat mcp`. The server runs on this machine, as you. Repeat for several
      --spawn             Let it spawn child agents (`habitat spawn`), each with part of its budget and no more permissions than it holds
      --max-children <N>  With --spawn: how many children it may spawn in all (default 10)
      --max-depth <N>     With --spawn: how many levels below it (default 2: its children may spawn their own, and those may not)
```

### `habitat revoke`

```text
Take permissions back. Without options, takes them all

Usage: habitat revoke [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the agent

Options:
      --shell          The shell permission
      --browser        The browser permission
      --read <DIR>     A folder given with --read
      --write <DIR>    A folder given with --write
      --secret <NAME>  A secret given with --secret
      --mcp <NAME>     An MCP server given with --mcp
      --spawn          The permission to spawn agents
```

### `habitat secret set`

```text
Add or replace a secret, read from an environment variable when an agent runs

Usage: habitat secret set [OPTIONS] --env <VAR> --domain <DOMAIN> <NAME>

Arguments:
  <NAME>  Name agents use, for example `github`

Options:
      --env <VAR>        Environment variable holding the value, for example `GITHUB_TOKEN`
      --domain <DOMAIN>  Domain it may be sent to (and its subdomains). Repeat for several
```

### `habitat secret list`

```text
List secrets, whether their value is available now, and their domains

Usage: habitat secret list [OPTIONS]

Options:
```

### `habitat secret remove`

```text
Remove a secret from the registry

Usage: habitat secret remove [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the secret

Options:
```

## MCP servers

### `habitat mcp add`

```text
Add or replace a server: a local program after `--`, or a remote one with --url. `${VAR}` in values is read from the environment when an agent runs

Usage: habitat mcp add [OPTIONS] <NAME> [-- <COMMAND>...]

Arguments:
  <NAME>        Name agents and grants use, for example `github`
  [COMMAND]...  The program and its arguments, after `--`

Options:
      --url <URL>             A remote server's URL (Streamable HTTP)
      --header <NAME: VALUE>  A header for a remote server, such as `Authorization: Bearer ${TOKEN}`. Repeat for several
      --env <VAR=VALUE>       An environment variable for a local program. Repeat for several
```

### `habitat mcp import`

```text
Copy servers from a Claude Code `.mcp.json` (or `~/.claude.json`)

Usage: habitat mcp import [OPTIONS] <FILE>

Arguments:
  <FILE>  The file

Options:
```

### `habitat mcp list`

```text
List the servers

Usage: habitat mcp list [OPTIONS]

Options:
```

### `habitat mcp tools`

```text
Start a server and list its tools, to check that it works

Usage: habitat mcp tools [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the server

Options:
```

### `habitat mcp remove`

```text
Remove a server. Agents granted it can no longer use it

Usage: habitat mcp remove [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the server

Options:
```
