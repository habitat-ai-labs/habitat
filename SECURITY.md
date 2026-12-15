# Security Policy

Habitat runs agents in isolated VMs and handles their credentials, so we
take security reports seriously.

## Reporting a vulnerability

**Do not open a public issue.** Report vulnerabilities privately through
[GitHub Security Advisories](https://github.com/habitat-ai-labs/habitat/security/advisories/new).

Please include:

- A description of the issue and its impact.
- Steps to reproduce, or a proof of concept.
- The version or commit you tested.

We aim to acknowledge reports within 3 business days and to agree on a
disclosure timeline with you.

## Supported versions

Habitat is young and moves fast. Only the latest release receives security fixes.

## Areas of special interest

- Escapes from a body (microVM) to the host.
- Secret values appearing in the history, logs or snapshots.
- Bypasses of the egress broker's allow-list.
- Two bodies acting for the same agent at the same time.
- A `verify` check, a notification setting or a spawned agent reaching beyond the permissions its owner granted.
