#!/bin/sh
# Builds the Linux image Habitat boots for VM bodies:
#
#   vmlinuz       Ubuntu's generic kernel
#   boot.cpio.gz  a tiny initramfs: busybox, the overlayfs module and a boot
#                 step that mounts the system disk with a writable layer in
#                 memory over it, then switches to it
#   rootfs.img    the system as a read-only squashfs disk: a minimal Ubuntu
#                 (Python with its standard library, curl, git, CA certificates),
#                 Docker with Compose, habitat-guest and, when given, the
#                 Lightpanda browser
#
# The system is read from the disk as needed instead of being unpacked into
# memory, so VMs need little memory. Habitat adds its own habitat-guest to
# the boot initramfs when it has one, replacing the image's.
#
# Runs on Linux as root (or with sudo), for example in CI or WSL, and builds
# for the machine it runs on: x86-64 or ARM64.
#
# Usage: images/build.sh OUT_DIR
#   OUT_DIR  where the files are written, usually ~/.habitat/images/x86_64
#
# Environment:
#   HABITAT_PACKAGE_TOOLS=1 adds pip, venv, Node/npm and a Rust toolchain.
#   LIGHTPANDA  path to a Lightpanda binary to include as the VM's browser
#
# Needs: cargo, debootstrap, busybox-static, squashfs-tools, zstd, gzip, apt.
set -eu

out=${1:?usage: images/build.sh OUT_DIR}
here=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$out"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 deb_arch=amd64 mirror=http://archive.ubuntu.com/ubuntu ;;
    aarch64 | arm64) arch=aarch64 deb_arch=arm64 mirror=http://ports.ubuntu.com/ubuntu-ports ;;
    *) echo "images/build.sh: unsupported machine $(uname -m)" >&2; exit 1 ;;
esac

# The guest agent. A static (musl) build when that target is installed.
target=${CARGO_TARGET_DIR:-$here/target}
if rustup target list --installed 2>/dev/null | grep -q "$arch-unknown-linux-musl"; then
    (cd "$here" && cargo build --release -p habitat-guest --target "$arch-unknown-linux-musl")
    guest="$target/$arch-unknown-linux-musl/release/habitat-guest"
else
    (cd "$here" && cargo build --release -p habitat-guest)
    guest="$target/release/habitat-guest"
fi

# A minimal Ubuntu: glibc (Lightpanda needs 2.35 or newer), a shell and
# the tools agents use most. No network card, no init system: our
# /sbin/habitat-init starts habitat-guest and nothing else.
root="$work/root"
# Docker and Compose run services for reviews (`habitat-docker`); e2fsprogs
# formats the scratch disk they keep images on.
packages=python3,curl,git,ca-certificates,busybox-static,docker.io,docker-compose-v2,e2fsprogs
components=main,universe
if [ "${HABITAT_PACKAGE_TOOLS:-0}" = 1 ]; then
    packages="$packages,python3-pip,python3-venv,nodejs,npm,cargo,rustc,build-essential"
fi
debootstrap --variant=minbase --arch="$deb_arch" --components="$components" \
    --include="$packages" \
    noble "$root" "$mirror" >/dev/null
for dir in var/cache/apt/archives var/lib/apt/lists usr/share/doc usr/share/man \
    usr/share/info usr/share/locale usr/share/i18n; do
    rm -rf "${root:?}/$dir"
done
mkdir -p "$root/workspace"

cp "$guest" "$root/usr/local/bin/habitat-guest"
install -m 755 "$here/images/habitat-docker" "$root/usr/local/bin/habitat-docker"
# A dynamic build needs libraries the image may lack.
for lib in $(ldd "$guest" 2>/dev/null | grep -o '/[^ ]*' || true); do
    [ -e "$root$lib" ] && continue
    mkdir -p "$root$(dirname "$lib")"
    cp -L "$lib" "$root$lib"
done
if [ -n "${LIGHTPANDA:-}" ]; then
    cp "$LIGHTPANDA" "$root/usr/local/bin/lightpanda"
    chmod a+x "$root/usr/local/bin/lightpanda"
    echo "Including Lightpanda: $("$root/usr/local/bin/lightpanda" version 2>/dev/null || echo unknown version)"
fi

# Second stage, inside the system: what used to be the whole /init.
cat > "$root/sbin/habitat-init" <<'INIT'
#!/bin/sh
export PATH=/usr/local/bin:/usr/bin:/usr/sbin:/bin:/sbin
export HOME=/root LANG=C.UTF-8 LIGHTPANDA_DISABLE_TELEMETRY=true
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev
mount -t tmpfs tmp /tmp
mount -t tmpfs -o mode=0755 run /run
mount -t cgroup2 cgroup2 /sys/fs/cgroup
busybox ip link set lo up 2>/dev/null
# The host's channels are virtio-serial ports; without udev, name them here.
mkdir -p /dev/virtio-ports
i=0
until grep -qs habitat.control /sys/class/virtio-ports/*/name || [ $i -ge 50 ]; do
    sleep 0.1
    i=$((i + 1))
done
for port in /sys/class/virtio-ports/*; do
    [ -r "$port/name" ] && ln -sf "/dev/${port##*/}" "/dev/virtio-ports/$(cat "$port/name")"
done
cd /workspace
habitat-guest /dev/virtio-ports/habitat.control /workspace
busybox poweroff -f
INIT
chmod +x "$root/sbin/habitat-init"

# The kernel and, from the same version, the overlayfs module (Ubuntu builds
# it as a module; squashfs and virtio disks are built in).
pkg=$(apt-cache depends linux-image-virtual | grep -o 'linux-image-[0-9][^ ]*' | head -1)
version=${pkg#linux-image-}
(cd "$work" && apt-get download "$pkg" "linux-modules-$version" >/dev/null)
for deb in "$work"/*.deb; do dpkg-deb -x "$deb" "$work/k"; done
if [ "$arch" = aarch64 ]; then
    # QEMU boots a plain ARM64 Image; Ubuntu ships it compressed, sometimes
    # wrapped in an EFI "zboot" header.
    python3 - "$work"/k/boot/vmlinuz-* "$out/vmlinuz" <<'PY'
import gzip, struct, subprocess, sys
data = open(sys.argv[1], "rb").read()
if data[:2] == b"\x1f\x8b":
    data = gzip.decompress(data)
elif data[:2] == b"MZ" and data[4:8] == b"zimg":
    offset, size = struct.unpack("<II", data[8:16])
    kind = data[24:32].rstrip(b"\0").decode()
    payload = data[offset:offset + size]
    data = gzip.decompress(payload) if kind == "gzip" else subprocess.run(
        ["zstd", "-dc"], input=payload, capture_output=True, check=True).stdout
open(sys.argv[2], "wb").write(data)
PY
else
    cp "$work"/k/boot/vmlinuz-* "$out/vmlinuz"
fi

# First stage: mount the disk with a writable layer in memory over it.
boot="$work/boot"
mkdir -p "$boot/bin" "$boot/proc" "$boot/dev" "$boot/lower" "$boot/rw" "$boot/system"
cp "$root/usr/bin/busybox" "$boot/bin/busybox"
zstd -dq "$work/k/lib/modules/$version/kernel/fs/overlayfs/overlay.ko.zst" -o "$boot/overlay.ko"
cat > "$boot/init" <<'INIT'
#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc proc /proc
mount -t devtmpfs dev /dev
fail() {
    echo "habitat boot: $1" >/dev/console
    poweroff -f
}
i=0
while [ ! -b /dev/vda ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
[ -b /dev/vda ] || fail "no system disk"
insmod /overlay.ko || fail "cannot load overlayfs"
mount -t squashfs -o ro /dev/vda /lower || fail "cannot mount the system disk"
mount -t tmpfs -o mode=0755 rw /rw
mkdir -p /rw/upper /rw/work
mount -t overlay overlay -o lowerdir=/lower,upperdir=/rw/upper,workdir=/rw/work /system ||
    fail "cannot mount the system"
# Habitat's own guest, when it added one, replaces the image's.
if [ -f /habitat-guest ]; then
    cp /habitat-guest /system/usr/local/bin/habitat-guest
    chmod 755 /system/usr/local/bin/habitat-guest
fi
umount /proc
umount /dev
exec switch_root /system /sbin/habitat-init
INIT
chmod +x "$boot/init"
(cd "$boot" && find . | busybox cpio -o -H newc 2>/dev/null | gzip -9) > "$out/boot.cpio.gz"

mksquashfs "$root" "$out/rootfs.img" -comp zstd -Xcompression-level 19 -noappend -quiet -no-progress
rm -f "$out/initramfs.cpio.gz"
echo "$arch VM image written to $out (rootfs $(du -h "$out/rootfs.img" | cut -f1), boot $(du -h "$out/boot.cpio.gz" | cut -f1))"
