# Installation

## Install

=== "Windows"

    In PowerShell:

    ```powershell
    irm https://habitat-ai-labs.github.io/habitat/install.ps1 | iex
    ```

    It installs Habitat in `%LOCALAPPDATA%\Programs\habitat`, adds it to
    your PATH, and runs `habitat setup` (below).

=== "macOS"

    With [Homebrew](https://brew.sh):

    ```bash
    brew install habitat-ai-labs/tap/habitat
    habitat setup
    ```

    `habitat setup` installs QEMU with Homebrew and downloads the VM image.
    Without Homebrew:

    ```bash
    curl -fsSL https://habitat-ai-labs.github.io/habitat/install.sh | sh
    ```

    It installs Habitat in `~/.local/bin` and runs `habitat setup` (below).

=== "Linux"

    ```bash
    curl -fsSL https://habitat-ai-labs.github.io/habitat/install.sh | sh
    ```

    It installs Habitat in `~/.local/bin` and runs `habitat setup` (below).
    Works on x86-64 and ARM64 (Raspberry Pi 4 or 5 with a 64-bit system).

=== "pip"

    If you work in Python, install it as a tool:

    ```bash
    pipx install habitat-ai     # or: uv tool install habitat-ai, pip install habitat-ai
    habitat setup
    ```

    The package holds the `habitat` program for your platform and its guest;
    `habitat setup` installs QEMU and downloads the VM image.

VMs run on x86-64 and on ARM64: Apple silicon Macs, and a Raspberry Pi 4 or
5 with a 64-bit system (8 GB holds several agents at 384 MiB each).

Run the same command again to update. Every download is checked against the
release's `SHA256SUMS`. To pin a version, set `HABITAT_VERSION=v0.2.0` first.

Each release also has the archives, to install by hand: `habitat` (or
`habitat.exe`) and `habitat-guest`, the Linux program Habitat puts in every
VM, which goes next to `habitat` or in `../lib/habitat` from it.

### From source

You need [Rust](https://rustup.rs) and Git:

```bash
git clone https://github.com/habitat-ai-labs/habitat
cd habitat
cargo install --path crates/cli
rustup target add x86_64-unknown-linux-musl      # aarch64-unknown-linux-musl on ARM
cargo build --release -p habitat-guest --target x86_64-unknown-linux-musl
```

Without the guest build, VMs use the one in the downloaded image. Inside the
repository, `cargo run -q --` works in place of `habitat`.

## Choose a model

Habitat works with any of these providers. Set the key of the one you use in
the terminal where you run Habitat:

| Provider | Variable | A mind looks like |
| --- | --- | --- |
| OpenRouter (hundreds of models) | `OPENROUTER_API_KEY` | `openrouter/deepseek/deepseek-v4.1-flash-1017` |
| Anthropic | `ANTHROPIC_API_KEY` | `anthropic/claude-sonnet-5-5` |
| OpenAI or compatible | `OPENAI_API_KEY`, `OPENAI_BASE_URL` | `openai/<model>` |
| Fireworks | `FIREWORKS_API_KEY` | `fireworks/<model>` |
| Ollama (local, free) | none | `ollama/qwen3` |

On Windows, read the key from your secret vault instead of typing it:

```powershell
$env:OPENROUTER_API_KEY = Get-Secret -Name OpenRouter -AsPlainText
```

See [Models](../guides/models.md) for pricing and reasoning options.

## Prepare the VM

Agents run in a VM of their own by default. Habitat starts it with QEMU and
your platform's hypervisor. The install scripts end with this command; run it
yourself after installing with pip or from source:

```bash
habitat setup
```

It shows each step and asks before running it: install QEMU (winget,
Homebrew or your Linux package manager), turn on Windows Hypervisor Platform
(Windows asks for administrator approval, then restart), let you use KVM on
Linux; then it downloads the VM image. `habitat setup --yes` runs every step
without asking.

Check what your machine can do at any time:

```bash
habitat bodies
```

To build the VM image yourself, on Linux or WSL:
`sudo images/build.sh ~/.habitat/images/x86_64` (`images/aarch64` on ARM;
it builds for the machine it runs on).

You can skip the VM and run agents on your computer with `--body host`; see
[Bodies](../guides/bodies.md).

## Where Habitat keeps things

Everything lives in `~/.habitat`, or in `HABITAT_HOME` if set, or in
`--home DIR`. To experiment without touching your real agents:

```powershell
$env:HABITAT_HOME = "$HOME\habitat-test"
```

Next: [Quickstart](quickstart.md).
