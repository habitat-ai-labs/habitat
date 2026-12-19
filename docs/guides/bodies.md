# Bodies: VM or host

| | `vm` (default) | `host` |
| --- | --- | --- |
| Where | Its own Linux VM | Your computer, as you |
| Sees | Only its workspace | What you grant |
| Network | Only through the broker, to `allow_domains`; none if empty | `shell` reaches whatever you can |
| `shell` | Always, isolated (Ubuntu with Python and its standard library, curl, git) | Only with your grant |
| Good for | Browsing, long tasks, code you do not trust | Automating your own work on your files |

```bash
habitat run notes               # in a VM
habitat run notes --body host   # on your computer
```

Or set `body: vm` or `body: host` in the definition.

## The VM

Each run starts a fresh VM with QEMU and your platform's hypervisor (WHPX on
Windows, KVM on Linux, HVF on macOS), with:

- **no network card**: its only way out is the broker, and only to the
  agent's allowed domains ([Network and secrets](network.md));
- **only the workspace**: before each command your copy of the workspace goes
  into the VM, and after it the VM's copy comes back, deletions included;
- **a throwaway life**: the VM is discarded at the end of the run; the
  history and the workspace remain.

It borrows memory from your computer while it runs: 384 MiB, or 1024 MiB
with the Lightpanda browser. Set more for heavy work with `memory: 2048` in
the definition or `--memory 2048` for one run (256 at least). The system is
read from a disk image as needed, so most of that memory is free for the
agent's programs and files.

The agent is told where it runs, so it knows it has a Linux shell without
network. If the VM does not start, read `vm-qemu.log` and `vm-console.log`
in the agent's folder. `habitat bodies` shows what your machine can use and
what is missing.

How it works inside: [Bodies architecture](../architecture/bodies.md).

## The host and its permissions

On the host the agent acts as you, so it needs your grant for anything
beyond its workspace:

```bash
habitat grant notes --shell --read ~/Documents/taxes --write ~/Documents/drafts
habitat status notes            # Grants: read:..., shell, write:...
habitat revoke notes --shell    # without options: all of them
```

| Permission | Allows |
| --- | --- |
| `--shell` | Running commands as you (`cmd /C` on Windows, `sh -c` elsewhere) |
| `--browser` | Opening pages in your browser |
| `--read DIR` | Reading files under `DIR` with absolute paths |
| `--write DIR` | Reading and changing files under `DIR` |

- Grants belong to this machine: they never travel with the agent, and are
  dropped when it moves away or retires.
- Tools check grants on every call: a `revoke` stops the agent at its next
  action, even mid-run.
- Every grant and revoke is recorded in the agent's log.
- Pages and files the agent reads can try to steer it. Grant only what the
  task needs, and prefer the VM when it is enough.

## Reading a git repository

Grant a repository's folder and the agent can read it **at any commit**,
without checking anything out, whatever its body (VM or host):

```bash
habitat grant reviewer --read ~/code/my-app
```

| Tool | What it does |
| --- | --- |
| `repo.read` | A file at a commit, with line numbers (`path`, `rev`, `start_line`, `end_line`) |
| `repo.grep` | Search a commit's files with a regular expression (`pattern`, `path`, `rev`) |
| `repo.ls` | A folder at a commit |
| `repo.diff` | What changed from `base` to `head` since the commit they share, as a pull request shows it; `files_only` for the list |
| `repo.log` | The latest commits up to `rev`, optionally only those that changed `path` |

- `rev` is any commit, branch or tag; the default is `HEAD`.
- The tools run `git` on this machine and only read: they never check out,
  fetch or change the repository, so the agent can look at another branch
  while you work in the same folder.
- The granted folder must be the repository's top folder. A repository
  inside a larger granted folder can be named with `repo` in each call.
- With several repositories granted, each call names one with `repo`.
