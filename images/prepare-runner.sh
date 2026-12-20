#!/usr/bin/env bash
# Prepares a Linux CI runner to run Habitat VMs: installs QEMU, lets the
# runner's user use KVM, and downloads the VM image this Habitat uses into
# $HABITAT_HOME/images/<arch> with `habitat setup`, which checks each file
# against SHA256SUMS.
#
#   HABITAT_HOME=/path/to/home images/prepare-runner.sh /path/to/habitat
#
# The GitHub Action runs it when `vm: 'true'`; CI runs it before the VM tests.
set -euo pipefail

habitat=${1:?usage: prepare-runner.sh /path/to/habitat}
: "${HABITAT_HOME:?set HABITAT_HOME to the Habitat home the review will use}"

if [[ "$(uname -s)" != Linux ]]; then
    echo "::error::Habitat VMs in CI need a Linux runner" >&2
    exit 1
fi
arch=$(uname -m)
case "$arch" in
    x86_64) qemu="qemu-system-x86" ;;
    aarch64) qemu="qemu-system-arm" ;;
    *)
        echo "::error::Habitat VMs need an x86-64 or ARM64 runner, not $arch" >&2
        exit 1
        ;;
esac

if ! command -v "qemu-system-$arch" >/dev/null; then
    sudo apt-get update -qq
    sudo apt-get install -y -qq "$qemu" >/dev/null
fi
if [[ -e /dev/kvm ]]; then
    # An ACL for this user only, not a mode that opens KVM to everyone.
    if [[ ! -r /dev/kvm || ! -w /dev/kvm ]]; then
        if ! command -v setfacl >/dev/null; then
            sudo apt-get update -qq
            sudo apt-get install -y -qq acl >/dev/null
        fi
        sudo setfacl -m "u:$(id -un):rw" /dev/kvm
    fi
else
    echo "::warning::No /dev/kvm on this runner: VMs run in software emulation, several times slower."
fi

"$habitat" setup --yes
images="$HABITAT_HOME/images/$arch"
for file in vmlinuz boot.cpio.gz rootfs.img; do
    if [[ ! -s "$images/$file" ]]; then
        echo "::error::The VM image did not download: $images/$file is missing" >&2
        exit 1
    fi
done
echo "VM image ready in $images ($(cat "$images/VERSION" 2>/dev/null || echo custom))"
