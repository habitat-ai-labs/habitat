# Moving agents

An agent can move to another machine with its whole history and continue
there.

```bash
# On the old machine: asks for a passphrase
habitat move notes --to notes.habitat
# Copy notes.habitat over. On the new machine: asks for the same passphrase
habitat import notes.habitat
habitat run notes
```

Moving is exclusive: the agent stops living on the old machine, so it never
runs in two places.

## To a server over SSH

If you can `ssh` into the other machine, one command moves the agent there:

```bash
habitat move notes --to ssh://luis@my-server
```

Then, on the server, `habitat run notes` continues it from its last step.

- It uses your `ssh`: your keys, `~/.ssh/config` aliases (`ssh://my-server`)
  and known hosts. A port goes after the host: `ssh://my-server:2222`.
- Habitat must be installed on the server; `--install` installs it there with
  the install script if it is missing.
- No passphrase and no key files to copy: Habitat asks the server for its
  public key (`habitat key`, created there the first time) and seals the
  agent to it, and to this machine.
- If sending fails, nothing is lost: the agent waits, sealed, in
  `outbox/` in the Habitat home. `habitat import` on that file brings it back
  here, or copy the file to the server and import it there.
- The server's own `habitat setup` prepares VMs there (QEMU, KVM).

## Encryption

Bundles are encrypted with [age](https://age-encryption.org). Two ways to
lock them:

| | Passphrase (default) | Machine key (`--recipient`) |
| --- | --- | --- |
| Setup | None | `habitat key` once on the receiving machine |
| On move | Asked twice, or `HABITAT_PASSPHRASE` | `--recipient server.pub` |
| On import | Asked, or `HABITAT_PASSPHRASE` | Nothing: the machine's key opens it |
| Good for | Occasional moves | Regular moves, scripts, servers |

```bash
habitat key > server.pub                                      # on the server, once
habitat move notes --to notes.habitat --recipient server.pub  # on the laptop
habitat import notes.habitat                                  # on the server
```

- Keys are post-quantum hybrid (ML-KEM-768 + X25519). The private key is
  `identity.txt` in the Habitat home: keep it private and back it up.
- Without the passphrase or the key, a bundle cannot be opened, by anyone.
- A wrong passphrase or key changes nothing on disk.
- `--no-encrypt` writes a plain bundle, for tests.
- Grants and secrets stay with the old machine; grant them again where the
  agent lands.

Details: [Lifecycle architecture](../architecture/lifecycle.md#encryption).
