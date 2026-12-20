# Bodies

A body is where an agent executes. Bodies are disposable; the history is the
agent. Code: [`crates/bodies`](https://github.com/habitat-ai-labs/habitat/tree/main/crates/bodies).

## Two kinds

| | `host` | `vm` |
| --- | --- | --- |
| Runs | Directly on the owner's computer, as the owner | In its own microVM with its own kernel |
| Reaches | The owner's files, shell, browser sessions and apps, as granted | Only its workspace; network through the broker |
| Isolation | None | One microVM per agent |
| For | Personal assistants, automating the owner's own work | Browsing, long tasks, untrusted code |
| Setup | None | Once per machine on Windows; none on macOS; KVM on Linux |

An agent picks its body in its definition (`body: host` or `body: vm`) or with
`--body`. The default will be `vm`; `host` needs the owner's explicit grant.

## Interface

Every body implements `Body`: `kind`, `isolation`, `label` (used in move
records), `capabilities`, `workspace`, `start`, `exec` and `stop`. Tools call
`exec`, so they work the same in both kinds.

`exec` runs a program in the workspace with arguments, environment, optional
standard input and a time limit. A program past its limit is killed. Each
output stream keeps its first 256 KiB; the rest is drained and dropped, so a
chatty program can neither fill memory nor block. Working directories cannot
leave the workspace.

## Grants

On the host, the agent acts as its owner, so everything beyond its workspace
is a grant:

```bash
habitat grant pa --shell --browser --read ~/Documents/taxes --write ~/Documents/drafts
habitat revoke pa --browser      # without options: all of them
habitat status pa                # Grants: browser, read:..., shell, write:...
```

| Permission | Allows |
| --- | --- |
| `shell` | Running programs in a shell, as the owner |
| `browser` | Driving the owner's browser, with their signed-in sessions |
| `read:DIR` | Reading files under `DIR` |
| `write:DIR` | Reading and changing files under `DIR` |

- Grants belong to the **machine**, not the agent: they live in
  `grants.json` in the Habitat home (next to `agents/` and `identity.txt`),
  keyed by agent id, and are never put in bundles.
- `move` and `retire` drop them. An agent that lands on another machine
  starts with only its workspace until that machine's owner grants more.
- Every change is a `granted` or `revoked` entry in the agent's log, so its
  history shows what it was allowed to do, where and when.
- Folder paths are stored absolute, with `..` resolved and links followed, so
  `docs/../secrets` does not pass as `docs`. `write` includes `read`.
- Granting warns that pages and files the agent reads can try to steer it:
  grant only what the task needs.
- Tools check grants on **every call**, reading `grants.json` again, so
  `habitat revoke` stops an agent at its next action, even mid-run.

### Tools on the host

| Tool | Grant | What it does |
| --- | --- | --- |
| `shell` | `shell` | Runs a command line (`cmd /C` on Windows, `sh -c` elsewhere) in the workspace, as the owner. 120 s by default, 600 s at most; returns exit code, stdout and stderr |
| `browser.show` | `browser` | Opens an http(s) page in the owner's default browser. Respects the agent's domain list. Does not read the page back |
| `file.read` | `read:DIR` or `write:DIR` | Also accepts absolute paths inside granted folders |
| `file.write` | `write:DIR` | Also accepts absolute paths inside folders granted for writing |

A tool appears to the model only if its grant is held when the run starts,
and the definition's `tools:` list can narrow them further. File tool
descriptions name the granted folders, so the agent knows where it may look.

`shell` is an external effect: if the body dies after a command started and
before its result was recorded, the resumed step does **not** run it again.
The agent is told it may or may not have run and must check first.

Not yet:

- **Driving the browser** (click, type, read the page with the owner's
  sessions). Chrome no longer allows remote debugging on the owner's default
  profile, so this needs either a browser extension or a separate Habitat
  profile the owner signs into once. A decision is pending.
- **Confirmation of irreversible actions** (sending, deleting, paying). A
  shell command cannot be classified reliably, so confirmation will come
  with tools that know what they do (email, browser actions), as an approval
  the owner answers before the step runs.
- Killing a command's whole process tree on timeout.

## The VM body

`habitat run NAME --body vm` (or `body: vm` in the definition) runs the agent
in its own VM, started with QEMU:

- **Image:** for the computer's processor, x86-64 or ARM64, in
  `images/x86_64` or `images/aarch64` in the Habitat home, three files:
  `vmlinuz` (Ubuntu's kernel); `rootfs.img`, the system as a read-only
  squashfs disk (a minimal Ubuntu with Python, curl, git, Docker with Compose, busybox, the
  Lightpanda browser ([Browser](browser.md)) and
  `habitat-guest` ([`crates/guest`](https://github.com/habitat-ai-labs/habitat/tree/main/crates/guest)));
  and `boot.cpio.gz`, a tiny initramfs that mounts the disk under a
  writable layer in memory (overlayfs) and switches to it. The system is
  read from the disk as needed, so a VM boots in 128 MiB; every VM shares
  the same read-only file. The `VM image` workflow builds it with
  [`images/build.sh`](https://github.com/habitat-ai-labs/habitat/blob/main/images/build.sh), boots it once as a test and
  publishes it as release assets under an `image-v*` tag, one set per
  architecture (`x86_64-rootfs.img`, `aarch64-rootfs.img`...). Habitat downloads
  that release on the first VM run and checks every file against
  `SHA256SUMS`; nothing is used unless all files match. A `VERSION` file
  records the release; an image without one was built by hand and is never
  replaced.
- **The guest comes with Habitat:** when `habitat-guest` built from the
  same sources can be found (`HABITAT_GUEST`, next to the `habitat`
  program, or a `<arch>-unknown-linux-musl` build in a source checkout's
  `target`), it is appended to the boot initramfs as a second archive and
  replaces the image's own, so the two sides always match and a change to
  the guest needs no new image. `habitat bodies` shows which one is used.
  At boot, the host checks the guest's protocol version (`ping`) and refuses
  one that speaks another.
- **Memory:** 384 MiB by default, 1024 MiB with Lightpanda, set with
  `memory:` or `--memory` (256 to 65536).
- **Scratch disk (Docker):** a VM can get an empty disk as `/dev/vdb`
  (`scratch_mib` in its configuration). The file lives next to the VM's
  logs, grows as it is written and is deleted when the VM stops. Docker
  keeps its images and containers there, because overlay2 can't use the
  in-memory layer. Inside the VM, `habitat-docker start` formats the disk,
  starts the daemon (through the broker's proxy when the VM has network)
  and `habitat-docker host-network -f compose.yaml` writes a Compose
  override that puts every service on the VM's own network: there is no
  bridge or firewall in the VM, so services reach each other through names
  added to `/etc/hosts`, and two services can't listen on the same port.
  Images from `image-v0.6.0` on.
- **No network card** (`-nic none`). With allowed domains or secrets, a
  virtio-serial port (`habitat.net`) carries a tunnel to the broker, the
  VM's only way out ([Broker](broker.md)).
- **Home is the workspace:** commands run in `/workspace` with `HOME` set to
  it, so `~` is the workspace too and what an agent keeps there comes back.
  Files elsewhere in the VM are lost when it stops.
- **The host's clock:** at boot the host sets the VM's date (`set_clock`);
  ARM64 VMs have no working clock of their own, and HTTPS needs the date.
- **Only the workspace:** before each command the host workspace is copied
  into the VM, after it the VM's workspace is copied back, deletions
  included. File tools on the host and commands in the VM see the same files.
  Only files that changed are written, with their modification time, so a
  file keeps the time it was made; on macOS and Linux a script made runnable
  (`chmod +x`) stays runnable. Windows has no such bit, so there it is lost
  on the way back: run scripts with `sh script.sh`.
- **Protocol:** `habitat-guest` reads one JSON request per line on a
  virtio-serial port (`habitat.control`) and answers with one line (`ping`,
  `exec`, `put`, `get`, `network`, `browser`, `shutdown`); bytes travel as
  base64 and the workspace as tar
  ([`protocol.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/bodies/src/protocol.rs)).
  virtio-serial works the same on both architectures (ARM's `virt` machine
  has a single serial port). The serial port is the kernel console, written
  to `vm-console.log` in the agent's folder, next to `vm-qemu.log`.
- **Accelerator:** WHPX on Windows, KVM on Linux (a Raspberry Pi 4 or 5
  with a 64-bit system has it), HVF on macOS (Intel and Apple silicon); on
  Linux without KVM, software emulation (slow, but it works). x86-64 VMs
  use QEMU's default PC machine; ARM64 VMs its `virt` machine.
- **`shell` needs no grant** in a VM: it is isolated. It runs `sh -c` with
  Ubuntu tools.
- The VM is thrown away when the run ends; only the history and the
  workspace remain.

Measured: booting, running a command and copying the workspace both ways
takes about 4 seconds even in software emulation.

`vm` is the default body. Without QEMU, `run` says how to install it, or to
pass `--body host` to run on the computer instead.

## VM backends

VMs are started by a backend behind the same interface, so the engine can
change without touching tools or the runner.

| Backend | Linux | macOS | Windows | Plan |
| --- | --- | --- | --- | --- |
| libkrun | KVM | Hypervisor.framework | Forks only | Linux and macOS |
| QEMU | KVM | HVF | WHPX | Windows first |
| OpenVMM | KVM | Hypervisor.framework | WHP | May replace QEMU on Windows |
| Firecracker | KVM | No | No | Cloud bodies |
| WSL2 | n/a | n/a | One shared VM | Fallback only: isolates from Windows, not between agents |

`habitat bodies` shows which backends this machine can use and the one step
that fixes each missing one. Detection only looks; it never installs or
enables anything.

Beyond the VM, isolation also needs: only the workspace mounted, network
denied by default and routed through the broker, secrets injected by the
broker outside the VM, and the VM thrown away after use.

## Status

| Piece | State |
| --- | --- |
| `Body` interface, host body with `exec` | Done |
| Backend detection, `habitat bodies` | Done |
| Grants for the host body, recorded in the log | Done |
| `shell` and `browser.show` on `Body`, checking grants on every call | Done |
| Driving the owner's browser | Paused: agents use APIs through the broker instead |
| VM body with QEMU (WHPX, KVM, HVF, TCG), guest agent, image script | Done |
| Published images, downloaded on first use and checked | Done (publish `image-v0.1.0` once) |
| Chromium in the image, browser tools in the VM | Planned |
| libkrun backend | Planned |
| VM body: QEMU + WHPX, libkrun | Planned |
| Killing a program's whole process tree on timeout | Planned (today only the program itself) |
