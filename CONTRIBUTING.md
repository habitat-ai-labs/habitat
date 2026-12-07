# Contributing to Habitat AI

Thanks for your interest. Habitat is a developer preview, so the most valuable
contributions right now are **feedback on the design** and **real use cases**.

## Ways to help

- **Tell us how you run agents today.** Open a [use case discussion](https://github.com/habitat-ai-labs/habitat/discussions).
- **Review the history format.** Comment on [docs/spec/history-v0.md](docs/spec/history-v0.md) through an issue or a pull request.
- **Request an integration.** Use the "Integration request" issue template.
- **Report bugs** once there is something to run.
- **Send code.** Look for issues labeled `good first issue`.

## Development setup

You need Rust (1.89 or newer; `rust-toolchain.toml` picks the version CI uses).

```bash
git clone https://github.com/habitat-ai-labs/habitat
cd habitat
cargo build
cargo test
```

Agents in VMs run `habitat-guest`, which is built for Linux whatever your
system. Build it after changing `crates/guest` or the protocol, and
`habitat` puts it in every VM it starts (`habitat bodies` shows it):

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release -p habitat-guest --target x86_64-unknown-linux-musl
```

Before opening a pull request:

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

## Releases

- **Habitat:** set `version` in `Cargo.toml`, merge, and push a tag `vX.Y.Z`
  with the same version. The `Release` workflow builds `habitat` for
  Windows, Linux and macOS, with `habitat-guest`, and publishes them on
  GitHub, as wheels on PyPI (`packages/python`) and as a Homebrew formula
  in `habitat-ai-labs/homebrew-tap` (`packaging/homebrew`); the install
  scripts in `docs/` download the latest release.
- **VM image:** only when the system changes (Ubuntu, tools, Lightpanda):
  raise `IMAGE_VERSION` in `crates/bodies/src/image.rs` and push a tag
  `image-vX.Y.Z`. The `VM image` workflow builds, boots and publishes it.

## Pull requests

- Keep pull requests small and focused on one change.
- Explain the *why* in the description; link the related issue.
- Add or update tests for behavior changes.
- Changes to the history format must update `spec/` in the same pull request.

## Developer Certificate of Origin (DCO)

We use the [Developer Certificate of Origin](https://developercertificate.org/)
instead of a CLA. By signing off a commit you certify that you wrote it or have
the right to submit it under the project's license. Sign off every commit:

```bash
git commit -s -m "Describe your change"
```

This adds a `Signed-off-by: Your Name <you@example.com>` line to the commit.

## Code of conduct

Participation in this project is governed by our [Code of Conduct](CODE_OF_CONDUCT.md).

## Documentation

The documentation site is built from [docs/](docs/) with MkDocs Material and
published from `main`. Preview it while you write:

```bash
pip install -r requirements-docs.txt
mkdocs serve
```

Update the docs in the same pull request as the code they describe.
