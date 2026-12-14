# Files on disk

```text
~/.habitat/                  or HABITAT_HOME, or --home
  agents/<name>/
    agent.json               who it is: id, goal, limits, state, mind
    log/000000.jsonl         every step, one JSON line each, append-only
    workspace/               what it works on and produces
    legacy.md                written when it retires
    vm-console.log           the VM's console, for troubleshooting
    vm-qemu.log              QEMU's own messages
    egress.jsonl             every request through the broker
    run.lock                 held while it runs, so it never runs twice
    run.log                  output of its runs started by the daemon
    stop                     asks it to stop before its next step (its parent stopped)
  identity.txt               this machine's private key (keep private, back up)
  grants.json                permissions on this machine
  secrets.json               secret names, sources and domains (never values)
  daemon.log                 what habitat daemon did
  images/x86_64/             the VM's Linux image (images/aarch64/ on ARM)
```

The format of `agent.json` and the log is a public, versioned
specification: [History format v0](../spec/history-v0.md).
