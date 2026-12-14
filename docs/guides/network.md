# Network and secrets

An agent in a VM is offline until you say where it may go. Its only way out
is the broker, which allows your domains, logs every request and uses your
secrets for it without the agent ever seeing them.

## Let it reach some domains

In the definition:

```yaml
allow_domains: [api.github.com, pypi.org, files.pythonhosted.org]
```

Or with flags, which save them in its definition:

```bash
habitat create my-agent --goal "..." --done "..." --allow-domain api.github.com
habitat set my-agent --allow-domain api.github.com --allow-domain pypi.org
```

The domains an agent needs are part of the agent: they are kept in its
history and travel with it to other machines, where `habitat import` and
`habitat status` show them. (Permissions such as a shell, folders or secrets
stay with each machine; see [Moving](moving.md).)

For one run only, without saving, `habitat run my-agent --allow-domain ...`
uses those domains instead.

Subdomains are included. `"*"` allows any domain (still logged). Inside the
VM, `HTTP_PROXY` and `HTTPS_PROXY` are already set, so tools that honor them
(`wget`, `curl`, `pip`, `npm`, `git` over HTTPS) just work.

What it did is in `~/.habitat/agents/<name>/egress.jsonl`, one line per
request, including the ones refused.

## Give it a secret

1. Register the secret on this machine: a name, the environment variable
   holding it, and where it may be sent.

    ```bash
    habitat secret set github --env GITHUB_TOKEN --domain api.github.com
    habitat secret list
    ```

2. Grant it to the agent:

    ```bash
    habitat grant my-agent --secret github
    ```

3. Set the variable in the terminal where you run the agent, then run it:

    ```powershell
    $env:GITHUB_TOKEN = Get-Secret -Name GitHub -AsPlainText
    habitat run my-agent
    ```

The agent is told which secrets it can use and how: it writes
`{{secret:github}}` in a header and sends the request to `http://...` through
the proxy. The broker fills in the value, sends it over HTTPS and only to
`api.github.com`. The value never enters the VM, the agent's log or its
history, and it is removed from responses that echo it.

Take it back at any time with `habitat revoke my-agent --secret github`, or
remove it for every agent with `habitat secret remove github`.

## Rules worth knowing

- No allowed domains and no secrets: the VM has no network at all.
- A secret's domains are reachable by the agents granted it.
- A secret is never sent to another domain, even if the agent tries.
- Secrets are per machine. When an agent moves, grant them again where it
  lands; its history does not carry them.
- On the host (`--body host`) the broker is not involved yet: commands use
  your own network.

How it works inside: [Broker](../architecture/broker.md).
