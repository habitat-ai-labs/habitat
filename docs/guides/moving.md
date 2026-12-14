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

## Between Windows, macOS and Linux

An agent moves between any of them, both ways: a Windows laptop, a Mac, a
Linux server. Its history and workspace travel; the rest belongs to each
machine. `habitat import` says what changed on the way:

```text
`notes` (agt_01...) arrived, Sleeping. History: C:\Users\ana\.habitat\agents\notes
It comes from macOS (aarch64) with Habitat 0.6.0.
Programs built there for aarch64 do not run on this x86_64 machine; if its workspace has any, it builds them again.
1 file name(s) cannot exist on this system and were renamed:
  workspace/report: v1.md -> workspace/report_ v1.md
It may reach api.open-meteo.com, as its definition says (change it with `habitat set notes --allow-domain`).
Permissions stay with each machine. It had these on the old one; give them again here if it still needs them:
  habitat grant notes --read <folder here>   (there: /Users/ana/docs)
Only its history and workspace travel: whatever it installed elsewhere in its old body is installed again when it needs it.
```

- **Travels:** the history (every step, its memory, its legacy, its
  definition with the domains it may reach) and the workspace.
- **Stays with the machine:** permissions, secrets and MCP servers. The
  import prints the commands to give them again.
- **Does not travel:** links in the workspace (they point at places on the old
  machine), and anything installed in the old body outside the workspace.
- **Renamed:** file names the new system cannot hold, such as a `:` on
  Windows, or two names that differ only in case on macOS or Windows.
- **Different processor:** a Mac with Apple silicon is `aarch64`, most
  Windows laptops and servers are `x86_64`. Text, data and scripts work on
  both; programs compiled in the workspace must be built again.
- Use the same Habitat version on both machines when you can; the import
  warns when the bundle comes from a newer one.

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
