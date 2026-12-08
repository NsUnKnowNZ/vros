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

### Milestone 2: kernel core (in progress)

Steps of `docs/plans/M2.md` verified so far, by `cargo xtask test` locally
(Linux, QEMU 8.2, TCG). The suite image runs the kernel tests, then the user
test program `suite` in place of `init`, once with 1 and once with 4 vCPUs.
M1's checks keep passing on the normal test image. CI runs the same on
Linux (KVM) and Windows (TCG) and prints every `measure:` line in the job
log.

| Step | Evidence |
|---|---|
| 1. Test harness | `cargo xtask test` boots `vros-suite.img` on 1 and 4 vCPUs and requires `tests: kernel: … 0 failed` and `tests: user: … 0 failed` |
| 2. Buddy allocator (orders 0–18, 16-byte frame metadata) | kernel tests `frames::*` (6) and `heap::large_allocation_returns_frames` |
| 3. Handles and rights (generation-checked values, duplicate with fewer rights, denials ring) | kernel `handles::stale_value_rejected`; user `caps::*` (7): every refused call (bad handle, missing right, escalation, wrong type, closed handle) appears in the process's denials ring with matching call, handle and error (9 of 9) |
| 4. Threads and scheduler on one CPU (context switch, Fair class, tickless one-shot timer, idle `HLT`, events, wait sets, timers) | kernel `sched::*`, `wait::*`, `waitset::*` (5); user `threads::create_start_exit`, `time::timer_fires_on_time`, `wait::waitset_reports_ready`, `sched::fair_share_between_equal_threads`: two spinning threads on one CPU for 300 ms got 148 and 154 ms of CPU (ratio 1.04) |
| 5. SMP (MADT via the safe `vros-acpi` reader, INIT-SIPI-SIPI trampoline in `keel`, per-CPU queues, wake placement on the least loaded CPU, idle CPUs steal queued threads, wake IPIs) | `kernel: smp: 4 of 4 CPUs online` on the 4-vCPU run (checked by `cargo xtask test`); kernel `smp::threads_run_in_parallel`: one kernel thread per CPU spins until all have arrived, which only succeeds if they run at once. All other tests pass on 1 and 4 vCPUs, three runs in a row |
| 6. Memory objects and mappings (commit charged to the account at create/grow, demand-zero pages through the user page-fault hook, `vm_map` / `vm_unmap` / `vm_protect` on whole mappings, rights cap mapping permissions, W^X, TLB shootdown with IPI `0xF1` and deferred freeing) | user `memory::over_commit_refused` (60 GiB object refused with `OutOfMemory`, recorded as a denial), `memory::rights_limit_mappings`, `memory::mapped_writes_reach_object`, `memory::unmapped_access_ends_thread`: a thread on CPU 3 keeps reading a mapping that the main thread unmaps; its next read faults and the kernel ends only that thread (`page fault at rip … (address 0x100000000000, error 0x4); thread ended`). Passes on 1 and 4 vCPUs locally (TCG) |
| 7. Accounts and processes (account tree with subtree-wide limits on CPU weight, CPU quota, affinity, commit, handles, threads and processes; `account_create` / `account_set_limits` / `account_move`; `process_spawn` from an executable memory object with a provenance record; `process_kill`; `object_inspect` topics `ACCOUNT_STATS`, `PROCESSES`, `PROCESS`, `PROVENANCE`, `SYSTEM`) | user `accounts::*` (6) and `process::*` (3), each on 1 and 4 vCPUs (TCG, local): a child spawned from the suite's own image records parent, account, cause `SPAWNED`, the spawner's reason and the same BLAKE3 image id as the suite; spawning needs `EXECUTE` on the image and `MANAGE` on the account; `process_kill` ends a process with three spinning threads and one sleeping thread in 1–5 ms and its account's counts return to zero; thread and process limits refuse the call that would pass them (`LimitReached`, in the denials ring); a moved process's counts and CPU time follow it. **Exit criteria:** `accounts::cpu_quota_20pct`: an account limited to 20 ms per 100 ms, running two spinning threads, used **19.9%** of a CPU over 10.0 s (on 1 and on 4 vCPUs); `accounts::commit_limit_64mib`: a child committing 1 MiB at a time is refused with `OutOfMemory` exactly at the allocation that would cross 64 MiB (at 63.24 MiB committed, the rest being its code and stack), the refusal charges nothing, a 4 KiB allocation that still fits succeeds, the account is back to 0 bytes once the child exits, and the suite can still allocate. `caps::every_denial_recorded` now runs last: all 16 calls refused on purpose are in the ring |

Measured under TCG (not the KVM targets of the exit criterion): kernel
event round trip 34–49 µs; 5 ms sleep worst case 6.5–7.2 ms; user timer
lateness 0.6–2.6 ms over 5 ms deadlines; boot-time 10 ms sleep 12.8–13.8 ms.
On CI with KVM (commit `305437d`): kernel event round trip 32 µs (1 vCPU)
and 52 µs (4 vCPUs), 5 ms sleep worst case 6.1 ms, user timer lateness
0.1 ms, fair share 150/150 ms, longest console write 0.73 ms.

Changed along the way: M1 exit criterion 3 counted 100 Hz periodic ticks;
the timer is one-shot now, so that check measures a 10 ms sleep instead
(ROADMAP.md M1, item 3). `keel`'s `unsafe` budget went from 90 to 150 lines
(context switch, per-CPU state, SMP start-up, user page access); 128 are used.

First runs on CI found two problems that TCG hides. Under KVM the TSC-deadline
timer was re-armed for a deadline already past whenever the running thread's
slice had ended but the switch was still pending, which raised an endless
storm of timer interrupts and hung the 4-vCPU run; the timer is now armed
for the slice end only while no switch is pending. The fair-share test also
failed on both CI hosts (CPU ratio 1.4–1.6 between two equal spinners)
while it passed locally. Traces showed the main thread starved for 85 ms
after starting a spinner: a thread being queued was placed relative to the
running thread's virtual runtime as of its last charge, which was 80 ms
stale because the console had just scrolled with interrupts masked
(copying the whole screen through the write-through framebuffer took about
80 ms per line on KVM). Placement now counts the running thread's time up
to now, the framebuffer is mapped write-combining, drawing goes to a copy
in RAM that scrolling reads from, and the console scrolls by half a screen.
The longest console write on KVM went from about 80 ms to 0.73 ms, and the
fair-share test passes on both hosts (ratio 1.00 on KVM).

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

Deliberate simplifications still in place, each scheduled in the roadmap:

- **User executables** are static non-PIE at 0x400000; static PIE with ASLR
  (ARCHITECTURE.md §4.2) comes with M2/M3.
- **Boot image** is the single `INIT` file; the boot archive with the
  supervisor, drivers and manifest comes with M4.
- **Mappings** are removed or re-protected only whole (`vm_unmap` and
  `vm_protect` on part of a mapping are refused); splitting comes when a
  user needs it.
- **ACPI**: only the MADT is read (to find CPUs).
- **Exited processes** stay in the process table (with their address space
  and handles released); reaping comes with the supervisor (M4).
- **`account_move`** moves a process's threads, handle and process counts;
  memory objects stay charged to the account that created them.
- **A fault** in a thread ends that thread only (there is no user-level
  exception handling yet); the process ends when its last thread does.
- Kernel panic messages carry no file/line (`-Zlocation-detail=none` keeps
  images identical across build machines).
