# Lifecycle

An agent is born with a goal, works, can sleep, can be given a new goal, can
move to another machine, and retires leaving a legacy. Every transition is a
record in its log.
Code: [`crates/core/src/history.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/core/src/history.rs),
[`crates/core/src/bundle.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/core/src/bundle.rs),
[`crates/runtime/src/lifecycle.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/runtime/src/lifecycle.rs).

```mermaid
stateDiagram-v2
    [*] --> born: create
    born --> working: run
    working --> sleeping: sleep (owner or agent)
    sleeping --> working: wake, or run after wake time
    working --> retired: finish, or retire
    retired --> working: mutate (new goal)
    working --> moving: move
    sleeping --> moving: move
    retired --> moving: move
    moving --> [*]: lives where it is imported
```

## Commands

| Command | What it does | Recorded |
| --- | --- | --- |
| `habitat sleep NAME --until 2h\|3d\|2026-12-05T08:00:00Z [--reason]` | Sleeps until a time | `sleep`, `state` |
| `habitat wake NAME` | Wakes it now | `state` |
| `habitat mutate NAME --from FILE` or `--goal ... --done ...` `[--add-budget USD] [--ttl-days N]` | New goal; memory and files stay | `mutated`, `state` (and `instructions`, `mind` with `--from`) |
| `habitat retire NAME [--reason ...]` | Retires it before its goal is met; the agents it spawned stop too | `legacy`, `state` |
| `habitat spawn PARENT [NAME] --from FILE [--input k=v] [--budget USD]` | Makes a child that works for PARENT ([below](#children)) | `spawned` in the parent; `born`, `spawned_by` in the child |
| `habitat wait PARENT [CHILD...] [--any] [--timeout WHEN] [--sleep]` | Waits here until the children end, or puts PARENT to sleep until they do | `wait`, `state` with `--sleep` |
| `habitat result PARENT [CHILD...] [--json]` | Shows what the children left; once one ended, gives PARENT its unspent budget and files | `collected` |
| `habitat move NAME --to FILE [--recipient KEY\|FILE]... [--no-encrypt]` | Moves it out to an encrypted bundle | `moved`, `state` |
| `habitat move NAME --to ssh://HOST [--install]` | Moves it to another machine over SSH: sealed to both machines' keys and imported there | `moved`, `state` |
| `habitat import FILE\|- [--identity FILE]` | Moves it in on this machine; `-` reads the bundle from standard input | `moved`, `state` |
| `habitat daemon [--once] [--interval S] [--max-parallel N]` | Wakes due sleepers and starts spawned children, side by side; retires agents whose lifetime ended | `state`, `legacy` |
| `habitat key` | Prints this machine's public key, creating it the first time | nothing |
| `habitat grant NAME --shell --browser --read DIR --write DIR` / `habitat revoke NAME` | Permissions on this machine beyond the workspace ([bodies.md](bodies.md)) | `granted`, `revoked` |

`run` respects the state: a sleeping agent is not run before its wake time
(`run` after that time wakes it), a retired agent shows its summary and
legacy, and a moved agent says where it went.

## Sleep

An owner can put an agent to sleep, and so can the agent itself with the
`sleep` tool (`until`, `reason`). When the agent sleeps, the run ends and no
process or machine is held. Running it after the wake time continues the
conversation exactly where it was; the agent sees its own sleep call and its
result, and today's date in its prompt.

There is no scheduler yet: something must call `habitat run` after the wake
time (cron, Task Scheduler, or by hand). A daemon that wakes agents is
planned.

## New goals: chapters

`mutate` records the new goal with the step where it starts. From that step
the agent works in a new **chapter**: a fresh conversation whose first
message names its previous goal and what it left (its `finish` summary or
legacy). Facts saved with `memory.save` carry over; files in its workspace
stay. Budget can be increased with `--add-budget`; spend keeps counting.

Changing the goal of a working agent is allowed too; its unfinished
conversation stays in the log but is not carried into the new chapter.

The agent's definition was written for its old goal. `mutate --from FILE`
changes goal, done condition, prompt and, if set in the file, budget,
lifetime and mind together; flags win over the file. Changing only the goal
of an agent that has a definition prints a warning: in a real run, an agent
whose definition still asked for `report.md` and whose new goal asked for
`report-show.md` wrote both.

## Retirement and legacy

When an agent calls `finish`, or its owner runs `retire`, Habitat writes its
**legacy**: `legacy.md` in the agent folder and the same text in a `legacy`
record. It covers the goal and done condition, the outcome, steps, model
calls, spend, minds used, earlier goals, the facts it remembered and the files
it left.

## Lifetime and the daemon

An agent's lifetime is `ttl_days`, counted from its `born` entry or its last
`mutated` entry, so a new goal brings a new lifetime. When the lifetime ends
before the goal is met, the next `habitat run` or daemon check retires it,
with a legacy that says its lifetime ended, and drops its grants.

`habitat daemon` checks every agent once a minute (`--interval`), or once
(`--once`, for an external scheduler). It retires agents past their
lifetime, then wakes and runs sleeping agents whose `wake_at` has passed,
and starts children that were spawned and have a mind, each with its own
mind and body. Runs go side by side, each in its own
`habitat run` process writing to the agent's `run.log`, as many as fit in a
memory budget (half of the machine's memory; each VM counts its memory plus
64 MiB for QEMU; `--max-parallel` caps the count). The rest wait in a queue,
oldest `wake_at` first, and start as runs end; one always runs, however
large. Each run holds
`run.lock` in the agent's folder, an operating-system file lock released
even if the process dies, so the daemon and a manual run never drive the
same agent at once. It writes what it did to `daemon.log` in the Habitat
home. Agents that stopped mid-run (`working`) are not resumed by the daemon:
resuming may spend money, so it waits for the owner.

## Children

An agent with `habitat grant NAME --spawn` may have children: agents made with
`habitat spawn` that work for it. Each child is a full agent (its own
history, workspace, body and mind), and three rules hold however the tree is
driven:

- **Never more than its parent.** A child's permissions are its parent's or
  narrower: a folder inside a granted one, read instead of write, fewer
  children and at least one level less to spawn. Its domains are ones its
  parent reaches; with none of its own, it gets its parent's. Taking a
  permission from a parent takes it from its children too.
- **A budget set aside.** A child's budget is set aside from its parent's
  (a `spawned` record), and the parent can no longer spend it, so a tree
  never spends more than the first agent was given. A child's lifetime is at
  most what its parent has left.
- **No orphans.** When a parent retires, meets its goal or reaches the end of
  its lifetime, its children stop too, deepest first: those not running retire
  at once, with a legacy that says why; a running one finds a `stop` file in
  its folder and retires before its next step.

A parent **waits** for its children with `habitat wait PARENT --sleep`: it
sleeps holding no body (a `wait` record, and `waiting` in its manifest) until
all of them end, or the first with `--any`, or its timeout. The daemon checks
that condition with the wake times and wakes it. Before a parent runs, and
with `habitat result`, it **receives** what each child that ended left: the
budget it did not spend comes back (a `collected` record; what it spent stays
counted against the parent), and its legacy and the files its definition
`exports` are copied to `children/<child>/` in the parent's workspace. The
agent is told once, before its next step, who ended, how, and where their
files are.

The agent can do all this itself with the tools `agent.spawn`, `agent.wait`
and `agent.result`, offered when it holds the `spawn` grant. They follow the
same rules and run on this machine inside its run, whatever its body. What
they change in the agent's own history is recorded inside the tool's result
(under `recorded`), so a resumed agent replays the step and never spawns a
child, or gets a budget back, twice. An unnamed child is named after the
step (`PARENT-<definition>-<step>`), so even a step interrupted after the
child was made finds the same child again.

A tree moves as a whole or not at all, for now: a parent with children still
working does not move, nor does a child whose parent lives here.

## Moving

`habitat move NAME --to agent.habitat` writes a **bundle**: a `.tar.gz` with
`bundle.json` (format, agent id, name, time, the machine it left and the
links it left out) and the agent folder, encrypted by default (see below). Moving is
exclusive: before writing, the source records the move and switches to
`moving`, so it refuses to run, sleep or change. `habitat import` on the
other machine unpacks it, records the arrival and restores the state it had
before leaving (an agent that was sleeping keeps sleeping).

Only plain files and folders travel, and not the files that belong to the
machine (the VM's boot archive and logs, the run lock): they are made again
where the agent runs next. Links are left out when the bundle is written, because they point at places on the old machine, and listed in
`bundle.json`. On import, entries outside the agent folder, links and special
files are rejected, and names that cannot exist on this machine are renamed:
characters Windows forbids (`<>:"/\|?*`), a trailing dot or space, and
reserved names (`CON`, `nul.txt`) on Windows; a second name that differs from
another only in case on macOS and Windows gets a number (`report (2).md`).
`habitat import` lists every rename. An agent can come back to a machine it left: the old `moving` copy
with the same id is replaced, but only after the bundle unpacked cleanly, so
a wrong passphrase or a damaged file never loses the copy that stayed.
Any other agent with the same name blocks the import.

### Over SSH

`habitat move NAME --to ssh://[user@]host[:port]` does the same in one step,
through the system's `ssh` (OpenSSH; the user's keys, config and known
hosts apply):

1. `habitat --version` on the other machine (with `~/.local/bin` in `PATH`);
   if it is missing, `--install` runs the install script there.
2. `habitat key` there, which prints its public key (creating it the first
   time).
3. The bundle is written to `outbox/NAME.habitat`, sealed to that key and to
   this machine's, and the move is recorded here.
4. `habitat import -` there reads it from standard input.

On success the file is deleted. If sending or importing fails, the agent is
not running anywhere and the file stays in the outbox: being sealed to this
machine too, `habitat import` brings it back here (the `moving` copy with the
same id is replaced, as above), or it can be copied over and imported there.
Importing a bundle from the outbox deletes it.

### Encryption

A bundle holds the agent's full history: page contents, model answers, files
and memory. It leaves the machine, so it is encrypted with
[age](https://age-encryption.org), a small, specified file format with
existing tools. Habitat does not invent cryptography.

There are two ways to lock a bundle:

| | Passphrase (default) | Public key (`--recipient`) |
| --- | --- | --- |
| Setup | None | Run `habitat key` once on the receiving machine |
| On move | Asked twice, or `HABITAT_PASSPHRASE` | `--recipient age1pq1...` or `--recipient machine.pub` |
| On import | Asked, or `HABITAT_PASSPHRASE` | Nothing: this machine's key opens it |
| Good for | Occasional moves, any machine | Regular moves, scripts, servers |
| Risk | A weak passphrase can be guessed offline | Losing `identity.txt` loses access |

```bash
# On the server, once:
habitat key > server.pub              # send server.pub to whoever moves agents there
# On the laptop:
habitat move hn-digest --to hn.habitat --recipient server.pub
# On the server:
habitat import hn.habitat
```

Details:

- Keys are age **post-quantum hybrid** keys (ML-KEM-768 + X25519,
  `age1pq1...`), the type age recommends for new keys. Public keys are long
  (about 2 KB), so they are usually passed as a file. Several `--recipient`
  values make a bundle any of those machines can open.
- The machine's identity lives in `identity.txt` in the Habitat home
  (`~/.habitat` or `HABITAT_HOME`), next to `agents/`, readable only by its
  owner on Linux and macOS. It is never put in bundles. Back it up.
- Passphrases are stretched with scrypt (about one second per try on the
  machine that encrypts). Under 12 characters, Habitat warns.
- `habitat key > file` works in every shell: key files saved as UTF-16 by
  Windows PowerShell 5 are read correctly.
- Bundles are standard age files: `age -d -i identity.txt hn.habitat | tar xz`
  (age 1.3 or later) opens one without Habitat.
- `--no-encrypt` writes a plain bundle, for example for a test. `import`
  accepts plain bundles and says so.
- Not hidden: the file size, and the fact that it is an age file. The agent's
  name and id are inside the encrypted part.

## Not built yet

- Moving through S3 or SSH without a file.
- Waking on other events (a message, a webhook); today the daemon wakes
  agents on time and when the children they wait for end.
- Waking agents from a phone or the cloud; today `habitat daemon` wakes them
  on the machine where they live.
- Secrets revoked on retirement (secrets are not built yet).
