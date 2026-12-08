# Progress

What is **verified working** (with the evidence), kept separate from what is
**planned**. Updated at the end of every milestone and whenever a verified
result changes.

## Verified

### Milestone 1: first boot and first process

Verified 2026-12-08 by `cargo xtask test`: locally on Linux under QEMU 8.2
with TCG (software emulation), and in CI run 6 (commit `138cd8d`) on both
the Linux runner (KVM, Ubuntu 24.04 OVMF) and the Windows runner (TCG, QEMU
11.1.3 from MSYS2 with its edk2 firmware). Every check below passed in all
three places; the table gives the local values, CI values are under CI
history.

| Exit criterion (ROADMAP.md M1) | Result |
|---|---|
| 1. Boot markers in order (`boot: loaded` → `kernel: paging on` → `kernel: idt on` → `kernel: timer on` → `kernel: init spawned`) | PASS |
| 2. `init` at CPL 3 prints a process table containing `1  init  running` | PASS: `  1  init  running  kernel` |
| 3. 1 s of kernel time measured as 0.8–1.6 s of host time; timer at 100 Hz ± 25% | PASS: 1.002 s; 100 ticks in 1005 ms |
| 4. Framebuffer region with the process table matches the golden image exactly | PASS (`tests/golden/process-table.png`, checked by eye before committing) |
| 5. QEMU exits through `isa-debug-exit` with the success status (33) | PASS |
| Within 30 s | PASS: 3.6–5.5 s for the whole QEMU run |
| Two clean builds produce a bit-identical image (`cargo xtask repro`, different target directories) | PASS: `db32b31c…f7b0` both times |
| Same image from the Windows and Linux CI jobs | PASS (CI run 6): `db32b31c…f7b0` from both; bootloader, kernel and init each byte-identical |

### CI history

- **Run 1** (commit `01a61b1`): Linux/KVM failed. On the AMD host, `sysret`
  left user code with SS = 0x18 (RPL 0) because STAR's base had RPL 0; the
  first timer interrupt from user mode then faulted on `iretq`
  (`#GP(0x18)`). TCG forces RPL 3 like Intel CPUs, so local runs passed.
  Fixed by putting RPL 3 in STAR. Windows/TCG produced no serial output at
  all within 90 s; the harness now uses a TCP serial socket instead of
  stdio pipes and records the QEMU command line and stderr.
- **Run 2** (commit `c5c9431`): **Linux with KVM passed every M1 check**
  (1.001 s clock interval, 101 ticks in 1014 ms, golden image exact, exit
  33, 3.9 s). Windows: QEMU never opened its serial socket within 30 s, and
  no OVMF variable store was found next to `edk2-x86_64-code.fd`. All three
  boot files differed from Linux. Cause: cargo hashes `rustc -vV`, which
  names the host, into `-C metadata`; that value seeds symbol hashes, which
  decide function order. `xtask` now acts as cargo's `RUSTC_WRAPPER` and
  replaces `-C metadata` for target crates with a hash of name, version,
  target, crate type and cfgs. Checked locally: perturbing cargo's metadata
  no longer changes the image (it did before).
- **Run 3** (commit `e73c0b9`): Linux passed again with the new image
  `10345ed5…b1ba`. On Windows, the Chocolatey QEMU (package 2026.12.5) hung
  on `qemu-system-x86_64 --version` for 14 minutes, which explains runs 1
  and 2 (QEMU never started the machine). Run cancelled; the Windows job now
  installs QEMU from MSYS2 (UCRT64) with a time-limited start-up check.
- **Run 4** (commit `4eeca68`): **Windows passed every M1 check** (QEMU
  11.1.3 from MSYS2, TCG: 1.001 s clock interval, 90 ticks in 1010 ms,
  golden image exact, exit 33, 4.1 s). Linux passed again. Bootloader and
  kernel are now byte-identical across Windows and Linux; `init` still
  differs (`76dc80c4…` on Windows, `3ae8f29e…` on Linux), so the same-image
  job failed. CI now uploads the three files and prints where they differ.
- **Run 5** (commit `7d7c79c`): both exit tests passed again. The only
  difference left in `init` was its `.comment` section: lld records the
  repository path it was built from, which differs between the Windows and
  Linux toolchains (`/checkout/src/llvm-project/llvm` vs the GitHub URL).
  The code was identical. `targets/user.ld` now discards `.comment` for user
  programs, as the kernel's linker script already did.
- **Run 6** (commit `138cd8d`): **all jobs green.** Linux/KVM: 1.001 s,
  101 ticks in 1013 ms, golden exact, exit 33, 3.0 s. Windows/TCG: 1.000 s,
  101 ticks in 1013 ms, golden exact, exit 33, 5.1 s. Same image from both
  OSes: `db32b31cda2e36ce5ecae199a62d06127bcac4d8e3b9e3bc0c09a189ca8ef7b0`.
  Not yet run: WHPX acceleration on a real Windows machine (CI runners
  have no WHPX).

### On the Windows dev PC (2026-12-08)

Ryzen 7 8700G, Windows 11 build 26300, QEMU 10.1.0 (MSYS2). The image built
there is identical to CI's (`db32b31c…f7b0`). With TCG all 8 checks pass
(1.001 s, 100 ticks in 1007 ms, golden exact, 3.6 s). With WHPX, QEMU
crashes inside OVMF before the bootloader runs ("WHPX: Failed to emulate
MMIO access"), with `-cpu max`, `-cpu qemu64`, and `kernel-irqchip=off`.
That is a QEMU/WHPX problem on this host, not VROS code, but it means WHPX is
unverified: `xtask` now defaults to TCG on Windows and WHPX is opt-in.

What runs, concretely:

- `vros-boot` (UEFI application) reads `\VROS\KERNEL`, `\VROS\INIT` and
  `\VROS\BOOT.CFG`, sets 1280×800, builds page tables (identity + direct map +
  higher-half kernel), exits boot services and jumps to the kernel.
- The kernel loads its own GDT/TSS/IDT, enables NX, SMEP, SMAP and UMIP (all
  four reported on), builds its own page tables (kernel text RX, rodata R,
  data RW+NX, direct map of RAM only, framebuffer write-through, LAPIC
  uncached), starts the frame allocator and heap, calibrates TSC and LAPIC
  against the PIT, runs the LAPIC timer at 100 Hz, and draws its log on the
  framebuffer in the DESIGN.md colours.
- `init` runs at CPL 3 in its own address space (W^X enforced), using four
  system calls through `syscall`: `log_write`, `clock_get`, `process_list`,
  `process_exit`. Kernel access to user memory is checked page by page and
  bracketed with `stac`/`clac`.
- Boot timeline under TCG (varies by run): bootloader 50–90 ms, kernel entry to `init` about 60 ms.

Measurements at M1:

| Metric | Value |
|---|---|
| Disk image | 64 MiB (fixed size); files: bootloader 51 KiB, kernel 49 KiB, init 17 KiB |
| `unsafe` lines (keyword count, `cargo xtask lint`) | keel 83 / 90, boot 7 / 12, rt 3 / 8, kernel 1 / 1 (entry symbol), all other crates forbid unsafe |
| `keel` size | 1,635 non-blank lines (budget at the desktop milestone: 6,000) |
| Clippy, warnings as errors, every target | clean |

## Planned, not yet done

Deliberate M1 simplifications, each scheduled in the roadmap:

- **Frame allocator** is bump + free list; the buddy allocator and frame
  metadata come in M2.
- **User executables** are static non-PIE at 0x400000; static PIE with ASLR
  (ARCHITECTURE.md §4.2) comes with M2/M3.
- **Boot image** is the single `INIT` file; the boot archive with the
  supervisor, drivers and manifest comes with M4.
- **One CPU, one process**: no scheduler, no SMP, periodic 100 Hz timer
  (tickless comes in M2). Page tables of exited processes are not freed.
- **ACPI** is not parsed yet (RSDP is passed through `BootInfo`).
- `process_list` is a temporary system call, replaced by `object_inspect` in M2.
- Kernel panic messages carry no file/line (`-Zlocation-detail=none` keeps
  images identical across build machines).
