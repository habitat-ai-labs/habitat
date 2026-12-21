# Broker

The broker is the only way out of an agent's VM. It is an HTTP proxy that
runs on the host, checks every destination against the agent's allowed
domains, fills secrets into requests without the agent seeing them, and logs
every request. Code: [`crates/broker`](https://github.com/habitat-ai-labs/habitat/tree/main/crates/broker)
and [`netmux.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/bodies/src/netmux.rs).

## How traffic leaves the VM

```mermaid
flowchart LR
    subgraph VM[Agent VM, no network card]
        P[program: curl, wget, pip...] -->|HTTP_PROXY| G[habitat-guest<br/>127.0.0.1:3128]
    end
    G -->|streams over the habitat.net port| M[netmux on the host]
    M --> B[Broker proxy<br/>127.0.0.1:random]
    B -->|allowed domains only| I[(Internet)]
    B -.-> L[egress.jsonl]
```

1. The VM has **no network card**. Inside it, `habitat-guest` listens on
   `127.0.0.1:3128`, and `HTTP_PROXY`, `HTTPS_PROXY` (and their lowercase
   forms) point every command there.
2. Each connection becomes a numbered stream on the VM's `habitat.net`
   virtio-serial port.
   On the host, each stream is connected to the broker. Nothing else inside
   the VM can reach the network: there is no route to take.
3. The broker answers like any HTTP proxy:
   - `CONNECT host:port` (HTTPS and other TCP): it checks the host, then
     relays bytes. It cannot read or change encrypted traffic.
   - `GET http://host/...` and other methods with a full URL: it checks the
     host and forwards the request.

QEMU's own `guestfwd` would avoid the serial tunnel, but it carries one
connection at a time, and its multi-connection form does not work on
Windows. The tunnel works the same on every platform. It is slower than a
network card (fine for APIs, pages and packages; slow for gigabytes).

## When the VM has network

The VM gets a network only when the agent has somewhere to go:

| Agent has | Network |
| --- | --- |
| No `allow_domains` and no secrets | None: the VM is fully offline |
| `allow_domains: [api.github.com, pypi.org]` | Those domains and their subdomains |
| `allow_domains: ["*"]` | Any domain, still logged |
| Granted secrets | Also each secret's domains |

`--allow-domain` on `habitat run` overrides the definition's list.

The broker also has two fixed presets instead of a list. Each allows only
`CONNECT` on port 443 to exact host names, without subdomains. Reviews use
the package registries today (`[network] preset = "package-registries"`);
the container registries are for reviews that run services with Docker,
which come next and can't be chosen in a review yet:

| Preset | Hosts |
| --- | --- |
| Package registries | `pypi.org`, `files.pythonhosted.org`, `registry.npmjs.org`, `index.crates.io`, `static.crates.io`, `crates.io` |
| Container registries | Docker Hub (`registry-1.docker.io`, `auth.docker.io` and its layer storage: `production.cloudflare.docker.com`, `production.cloudfront.docker.com`, `docker-images-prod.6aa30f8b08e16409b46e0173d6de2f56.r2.cloudflarestorage.com`), `ghcr.io` and `pkg-containers.githubusercontent.com`, `quay.io` and `cdn01.quay.io` to `cdn06.quay.io` |

A registry that sends layers from another host, such as Docker Hub's
storage in some AWS regions, is refused there; the egress log shows the
host.

## Secrets

Secrets are registered per machine, by name, with where their value comes
from and the domains they may be sent to. Habitat never stores the value:

```bash
habitat secret set github --env GITHUB_TOKEN --domain api.github.com
habitat grant my-agent --secret github
```

When the agent runs, the broker reads `GITHUB_TOKEN` from the environment
of `habitat run`. The agent sees only the name. To use it, the agent writes a
placeholder in a header and sends the request to the proxy with a plain
`http://` URL:

```bash
curl -H 'Authorization: Bearer {{secret:github}}' http://api.github.com/user
```

The broker:

1. checks the agent was granted `github` and that `api.github.com` is one of
   the secret's domains (otherwise it answers 403 and nothing is sent);
2. replaces the placeholder with the value and sends the request over
   **HTTPS** (a secret never travels unencrypted);
3. replaces the value with `[secret:github]` if the server echoes it back,
   so it cannot reach the agent through a response;
4. logs the request with the secret's name, never its value.

The plain-`http://` form is what lets the broker see the header: with
`CONNECT` the traffic is encrypted end to end and the broker cannot add
anything. The agent's runtime facts explain this, so it knows how to use its
secrets.

Placeholders are filled only in headers, not in URLs or bodies.

## The egress log

Every request is one JSON line in `egress.jsonl`, in the agent's folder:

```json
{"at":"2026-12-04T23:55:01Z","method":"CONNECT","host":"pypi.org","port":443,"allowed":true}
{"at":"2026-12-04T23:55:02Z","method":"GET","host":"api.github.com","port":443,"allowed":true,"secrets":["github"],"status":200}
{"at":"2026-12-04T23:55:03Z","method":"GET","host":"example.com","port":80,"allowed":false,"reason":"example.com is not in this agent's allowed domains"}
```

## Not yet

- Secrets from the OS keychain (today: environment variables).
- Placeholders in request bodies, for APIs that take keys there.
- `web.fetch` through the broker, so its requests are in the same log.
- Rate and size limits per agent.
