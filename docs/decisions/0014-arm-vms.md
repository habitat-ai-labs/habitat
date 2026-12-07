# 0014: VMs on ARM64; host and guest talk over virtio-serial

- Status: Proposed
- Date: 2026-12-05

## Context

Apple silicon Macs and the Raspberry Pi are ARM64. Habitat ran on them, but
agents could only run on the host: the image was x86-64, and a hypervisor
runs only VMs of the host's own architecture. The VM also talked to the host
over three serial ports (console, control, network), and QEMU's ARM `virt`
machine has a single one.

## Decision

- The VM has the host's architecture. The image is built for x86-64 and for
  ARM64, natively on each kind of runner, and published as one release with
  `x86_64-*` and `aarch64-*` files; Habitat downloads the one for its
  processor into `images/<arch>`.
- ARM64 VMs use QEMU's `virt` machine, with `-cpu host` under KVM or HVF and
  `-cpu max` under emulation. x86-64 keeps QEMU's default PC machine.
- The control channel and the network tunnel move from serial ports to
  virtio-serial ports, `habitat.control` and `habitat.net`, on both
  architectures. The serial port stays as the kernel console. The VM's init
  names the ports under `/dev/virtio-ports` (there is no udev).

## Consequences

- VMs on Apple silicon (HVF) and on a Raspberry Pi 4 or 5 with a 64-bit
  system (KVM). Lightpanda publishes ARM64 Linux builds, so the browser works
  there too.
- One code path for both architectures, and the same channels libkrun uses
  (virtio-console), which keeps that backend within reach.
- Images before `image-v0.4.0` speak over serial ports and no longer boot
  with this Habitat; a released image is replaced automatically, a
  hand-built one must be rebuilt.
- Hosted ARM runners have no KVM, so the ARM image's boot test in CI runs in
  emulation: slower, but it boots the same image.
