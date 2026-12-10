# VROS 0.1

VROS 0.1 is the first release: a complete desktop that runs in QEMU on
x86_64. Everything from the UEFI bootloader up is written in Rust; nothing
is taken from Linux, a BSD or Windows. The only code that is not Rust and
runs in the virtual machine is the UEFI firmware QEMU ships (listed in
`NON_RUST.md`).

It is for people who want to see and control everything their computer
does. Every process says who started it and why, every account's CPU,
memory, disk, network and wake-ups are counted and can be limited, and
every service can be inspected, stopped and turned off.

## What works

- **Boot**: UEFI bootloader, a microkernel with the hardware-facing code in
  one crate (`keel`), randomised load addresses, a supervisor that starts
  services and drivers from a manifest and restarts them under a policy.
- **Programs**: a Rust standard library port (threads, files, sockets,
  time, processes) without libc; the upstream test suites of `regex`,
  `serde_json`, `hashbrown` and `crossbeam-channel` pass on VROS.
- **Drivers** (each its own process, DMA confined by the IOMMU): virtio
  block, network, input, GPU (two outputs) and entropy; PS/2 keyboard;
  Intel HDA audio; USB through xHCI with keyboards, pointers and storage
  sticks.
- **Storage**: VRFS, a copy-on-write file system on the volume (crash-safe
  by an atomic root switch), and FAT32 on USB sticks under `/media`.
- **Networking**: IPv4, DHCP, DNS, TCP and UDP, through the `net` service.
- **Audio**: 48 kHz stereo mixing in the `audio` service with reserved CPU
  time, a master volume and per-stream volumes.
- **Desktop**: the compositor (`display`) with frame-time records; the
  shell with tasks (one per output), the Command surface (`Super+Space`),
  the Lens and the log drawer; several outputs with per-output scale and
  modes, hot-plug included.
- **Tools**: `term`, `monitor` (processes by task, CPU, memory, network,
  wake-ups, why each runs, logs, dependencies, services, network, audio and
  outputs panels), `settings`, the `vros` commands in the Command surface
  (`vros ps`, `run`, `task`, `svc`, `proc`, `net`, `audio`, `display`,
  `theme`, `settings`, `copy`) and `why <program>`.
- **Themes**: graphite (dark, the default) with Andre's colour icons and
  wallpaper; `vros theme check` applies every rule of DESIGN.md §9.4 and
  names each one a theme breaks; `vros theme install` and `use` switch
  the whole desktop, open apps included, without a restart.
- **Settings**: every setting is a command; the ones you run are kept in
  `/volume/etc/settings.toml` and run again at start.

## Running it

See `docs/DEV_SETUP.md`. On Windows or Linux with Rust and QEMU installed:

    cargo xtask run

boots the desktop in a QEMU window (KVM is used on Linux when it is there;
Windows uses software emulation). `Super+Space` opens the Command surface;
try `vros run monitor`, `vros run term`, `:` for the settings, and
`vros theme list`.

## Measured (CI, KVM, 4 vCPUs)

| ARCHITECTURE.md §12 metric | Target | 0.1 |
|---|---|---|
| Boot: bootloader to the desktop's first frame | 1 s | 0.42 s |
| Boot: kernel entry to `init` | 50 ms | 42 ms |
| RAM after boot to the idle desktop | 96 MiB | 70 MiB |
| Kernel RAM | 16 MiB | 15.4 MiB |
| Idle wake-ups, desktop idle | 5 /s | 0.03 /s |
| Compositor frame time, p99 | 4 ms | under 1 ms |
| Missed presents, 60 s | 0 | 0 |
| Audio under-runs, 10 min | 0 | 0 |
| IPC round trip, 64 bytes | 2 µs | **2.3–3.75 µs (not met)**, depending on the host CPU |

## Known limits

- The IPC round trip misses its 2 µs target (it is within the 5 µs
  ceiling).
- QEMU only: virtio-gpu 2D, `qemu-xhci`, QEMU's `intel-hda`; real hardware
  is the real-hardware phase of the roadmap.
- One keymap (US); no wall clock; no IPv6; one network card; one audio
  format; USB without isochronous endpoints or USB 3 hubs.
- Programs cannot run from the volume yet (only from the boot archive).
- The file service does not count disk bytes per program yet (the monitor's
  DISK column shows "–").
- Per-milestone limits are listed in `docs/PROGRESS.md` ("Planned, not yet
  done").

## Licence

Dual MIT and Apache-2.0.
