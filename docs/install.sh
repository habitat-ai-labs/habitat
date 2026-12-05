#!/bin/sh
# Installs or updates Habitat on macOS and Linux:
#
#   curl -fsSL https://habitat-ai-labs.github.io/habitat/install.sh | sh
#
# Puts `habitat` in ~/.local/bin and the guest it runs in VMs in
# ~/.local/lib/habitat, checking both against the release's SHA256SUMS, then
# runs `habitat setup`, which offers to install QEMU and downloads the VM
# image.
#
# Environment:
#   HABITAT_VERSION      a release tag such as v0.1.0 (default: the latest)
#   HABITAT_INSTALL_DIR  where `habitat` goes (default: ~/.local/bin)
#   HABITAT_NO_SETUP=1   skip `habitat setup`
#   HABITAT_DOWNLOAD_URL where releases are downloaded from (for mirrors)
set -eu

repo=habitat-ai-labs/habitat
say() { printf '%s\n' "$*"; }
fail() { say "habitat install: $*" >&2; exit 1; }

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64 | Linux-amd64) target=x86_64-unknown-linux-gnu ;;
    Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
    Darwin-arm64 | Darwin-aarch64) target=aarch64-apple-darwin ;;
    Darwin-x86_64) target=x86_64-apple-darwin ;;
    *) fail "no build for $(uname -s) $(uname -m) yet; build from source: https://github.com/$repo" ;;
esac

base=${HABITAT_DOWNLOAD_URL:-https://github.com/$repo/releases}
if [ -n "${HABITAT_VERSION:-}" ]; then
    url="$base/download/$HABITAT_VERSION"
else
    url="$base/latest/download"
fi
bin_dir=${HABITAT_INSTALL_DIR:-$HOME/.local/bin}
lib_dir="$bin_dir/../lib/habitat"

if command -v curl >/dev/null 2>&1; then
    fetch() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
    fetch() { wget -qO "$2" "$1"; }
else
    fail "needs curl or wget"
fi
if command -v sha256sum >/dev/null 2>&1; then
    sha() { sha256sum "$1" | cut -d' ' -f1; }
else
    sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
archive="habitat-$target.tar.gz"
say "Downloading $archive..."
fetch "$url/$archive" "$tmp/$archive" || fail "cannot download $url/$archive"
fetch "$url/SHA256SUMS" "$tmp/SHA256SUMS" || fail "cannot download $url/SHA256SUMS"
expected=$(grep " $archive\$" "$tmp/SHA256SUMS" | cut -d' ' -f1)
[ -n "$expected" ] || fail "SHA256SUMS has no entry for $archive"
[ "$(sha "$tmp/$archive")" = "$expected" ] || fail "$archive does not match its checksum; nothing was installed"

mkdir -p "$tmp/x" "$bin_dir" "$lib_dir"
tar -xzf "$tmp/$archive" -C "$tmp/x"
# Replace by renaming, so a running habitat keeps its old file.
cp "$tmp/x/habitat" "$bin_dir/.habitat.new" && mv -f "$bin_dir/.habitat.new" "$bin_dir/habitat"
cp "$tmp/x/habitat-guest" "$lib_dir/.habitat-guest.new" && mv -f "$lib_dir/.habitat-guest.new" "$lib_dir/habitat-guest"
chmod 755 "$bin_dir/habitat" "$lib_dir/habitat-guest"
say "Installed $("$bin_dir/habitat" --version) in $bin_dir"

case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) say "Add it to your PATH: echo 'export PATH=\"$bin_dir:\$PATH\"' >> ~/.profile (then open a new terminal)" ;;
esac

# QEMU, the hypervisor and the VM image: `habitat setup` asks before each step.
say ""
if [ -n "${HABITAT_NO_SETUP:-}${HABITAT_NO_QEMU:-}" ]; then
    "$bin_dir/habitat" bodies || true
elif (: </dev/tty) 2>/dev/null; then
    # This script is piped into sh, so read the answers from the terminal.
    "$bin_dir/habitat" setup </dev/tty || true
else
    "$bin_dir/habitat" setup || true
fi
say ""
say "Next: https://habitat-ai-labs.github.io/habitat/getting-started/quickstart/"
