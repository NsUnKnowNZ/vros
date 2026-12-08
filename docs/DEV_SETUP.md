# Development setup

VROS builds and runs on **Windows** (the main development machine) and on
Linux (CI). There is no Nix and no shell scripting: everything goes through
`cargo xtask`, a Rust program in `tools/xtask`.

## Windows

1. **Rust:** install [rustup](https://rustup.rs). The first `cargo` command in
   the repository installs the pinned nightly from `rust-toolchain.toml`
   (with `rust-src`, `clippy`, `rustfmt`, `llvm-tools` and the UEFI and
   bare-metal targets).
2. **QEMU:** install QEMU for Windows, either
   `winget install SoftwareFreedomConservancy.QEMU` or the installer from
   <https://qemu.weilnetz.de/w64/>. The default location
   `C:\Program Files\qemu` is found automatically; otherwise set `VROS_QEMU`
   to the full path of `qemu-system-x86_64.exe`. QEMU ships the OVMF firmware
   (`share\edk2-x86_64-code.fd`), which `xtask` finds next to the binary.
3. **Acceleration (optional, recommended):** enable the Windows feature
   "Windows Hypervisor Platform" and reboot. `xtask` asks QEMU for WHPX and
   falls back to software emulation (TCG) if it is unavailable. If QEMU
   refuses to start with WHPX, set `VROS_ACCEL=tcg`; if it rejects the CPU
   model, set `VROS_QEMU_CPU=qemu64`.
4. **git**, to clone the repository.

## Linux

Install rustup, `qemu-system-x86` and `ovmf` (Debian/Ubuntu package names).
KVM is used automatically when `/dev/kvm` is accessible.

## Commands

| Command | What it does |
|---|---|
| `cargo xtask build` | Builds `build/vros.img` (64 MiB GPT disk with a FAT32 EFI system partition) and prints its SHA-256. |
| `cargo xtask run` | Builds and boots VROS in a QEMU window. Serial output appears in the terminal. |
| `cargo xtask test` | Builds the test image and runs the current milestone's exit test headless. Writes `build/test-report.txt` and `build/screen.png`. |
| `cargo xtask test --bless` | Same, but replaces the golden screenshot in `tests/golden/` (look at it before committing). |
| `cargo xtask repro` | Builds the test image twice from empty target directories and checks the two are identical. |
| `cargo xtask lint` | The unsafe-code gate (`unsafe-allowlist.toml`) and clippy with warnings as errors on every target. |

Environment overrides: `VROS_QEMU`, `VROS_OVMF_CODE`, `VROS_OVMF_VARS`,
`VROS_ACCEL`, `VROS_QEMU_CPU`, `VROS_TEST_TIMEOUT` (seconds, default 30).

## Host tools that are not Rust

These run only on the development machine or in CI, never in VROS:
QEMU (C), git, and the LLVM inside the Rust toolchain. The firmware QEMU runs
inside the virtual machine is tracked in `NON_RUST.md`.
