# Contributing to Habitat

Thanks for your interest. Habitat is free and open source, built in the open
for everyone who runs AI agents, and it will stay that way. It is young, so
every kind of help shapes it.

## Ways to help

- **Use it and tell us what breaks.** Run an agent you care about, on the
  model you use, and [open an issue](https://github.com/habitat-ai-labs/habitat/issues)
  with the command, its output and `habitat --version`.
- **Share an agent.** A definition that does something real, with `verify`
  checks, is the best documentation there is. Add it under `examples/` with a
  short README, like [`examples/fix-issue`](examples/fix-issue).
- **Tell us how you run agents today.** Open a [discussion](https://github.com/habitat-ai-labs/habitat/discussions):
  which models, where, what goes wrong.
- **Add a provider or a body.** Minds live in `crates/minds`, bodies in
  `crates/bodies`; open an issue first to agree on the shape.
- **Improve the docs.** If something was unclear to you, it is unclear to
  others; fix the page in the same pull request as you learn it.
- **Review the history format.** Comment on [docs/spec/history-v0.md](docs/spec/history-v0.md).
- **Send code.** Issues labeled `good first issue` are a good start.

## How Habitat is built

A few rules keep it what it is; pull requests are reviewed against them:

- **Infrastructure, not an agent.** Habitat gives agents five parts (mind,
  body, history, policy, verification) and enforces rules. It does not add
  behavior to the agent's prompt or decide how it works.
- **Any model, any machine.** No account, no service of ours in the middle,
  no telemetry. Keys stay on the owner's machine.
- **Nothing twice.** Every step is recorded before and after it happens;
  replaying a history never calls the model or repeats an action again.
- **The owner decides.** Permissions only shrink as they are passed on, and
  an agent's definition cannot widen what its owner granted.
- **Say what happened.** Every stop has a reason the user can read and an
  action they can take.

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
cargo build -p habitat-ai
python tests/reliability/check_reliability.py   # end to end, against a fake provider
```

To have agents review your branch before you open it, with your own model
key ([reviewing code](docs/guides/reviewing-code.md)):

```bash
habitat review --base main --head my-branch
```

It uses the settings in [`.habitat/review/`](.habitat/review): the rules
above, written out for the reviewers in `rules.md`, plus a correctness and a
security reviewer. Pass `--mind` to use another model.

The reliability checks run Habitat against a local fake model provider and
check what it promises when things go wrong: the budget, retries, cut-off and
blocked runs, `verify`, notifications. A change to any of these needs a check
there.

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

`main` only changes through pull requests, maintainers' included. Work on a
branch, push it and open a pull request against `main`:

```bash
git switch -c fix/short-name
git commit -s -m "Say what the change does"
git push -u origin fix/short-name
```

- Keep pull requests small and focused on one change.
- Explain the *why* in the description; link the related issue.
- Add or update tests for behavior changes.
- Changes to the history format must update `docs/spec/` in the same pull request.
- A pull request merges once these checks pass: `Format and lint`, `Test` on
  Linux, macOS and Windows, `VM checks` and `DCO sign-off`.
- Habitat reviews every pull request with its own settings in
  [`.habitat/review/`](.habitat/review) and posts what it finds as a comment.
  It runs on its own for maintainers and collaborators; for anyone else, a
  maintainer adds the `habitat-review` label after reading the change. Its
  findings are advice: answer them in the pull request, and fix what is real.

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
