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

### Milestone 2: kernel core

Exit criterion run on 2026-12-08 by `cargo xtask test` in CI run
48103893109 (commit `c846dbb`, branch `m2-core`, not yet merged to `main`):
Linux runner with KVM and Windows runner with TCG, every check green, images
identical from both OSes. Values are from the KVM runner unless marked.

| Exit criterion (ROADMAP.md M2) | 1 vCPU | 4 vCPUs |
|---|---|---|
| Kernel and user test suites pass | PASS: kernel 14/14, user 29/29 | PASS: kernel 14/14, user 29/29 |
| Capability test: unheld handles and ungranted rights refused, each refusal in the denials ring | PASS: 18 of 18 refusals recorded | PASS: 18 of 18 |
| Quota test: spinners in an account limited to 20% measure 19–21% over 10 s | PASS: 19.9% (Windows/TCG 20.0%) | PASS: 19.9% (TCG 19.9%) |
| Commit test: 64 MiB limit, `OutOfMemory` at the crossing allocation, nothing else affected | PASS: refused at 66,322,432 of 67,108,864 bytes | PASS: same |
| IPC round-trip benchmark recorded (target ≤ 2 µs on KVM) | **2.51 µs: recorded, target not met** | **2.54 µs: target not met** |
| With only `init` idle, whole-system wake-ups ≤ 5/s over 60 s (KVM) | PASS: 0.01/s (1 interrupt in 60 s) | PASS: 0.03/s (2 interrupts in 60 s) |

The IPC figure varies with the CI host: the same code measured 3.1–3.3 µs
in the previous run (with 8-byte messages). The harness enforces the 5 µs
hard ceiling of ARCHITECTURE.md §12 on KVM and reports the target as met or
not; see "IPC round trip" below.

Steps of `docs/plans/M2.md`, verified by `cargo xtask test` locally
(Linux, QEMU 8.2, TCG) and in CI. The suite image runs the kernel tests, then the user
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
| 8. IPC and waiting (channels carrying bytes and handles, at most 64 messages / 256 KiB queued per endpoint and charged to the sender's account; kernel-stamped sender pid and account; `channel_call` with scheduling-context donation; `channel_recv` that can reply first; `object_wait_one`, events, wait sets; futex keyed by memory object and offset) | user `ipc::*` (4) and `futex::wait_and_wake`, each on 1 and 4 vCPUs: a handle sent with a message leaves the sender's table and works in the receiver's; neither end of a channel can be sent through it; queued bytes appear in the sender's commit and leave it when the receiver closes; a 65th message gets `ShouldWait` and `WRITABLE` drops until a receive; a closed peer gives `PeerClosed`; a too-small buffer gets `BufferTooSmall` and the message stays queued; replying while receiving needs `WRITE`; 20 calls that each spin 2 ms in the server bill 0 ms to the server's account (all to the caller's); a futex sleeper wakes on `futex_wake` |
| 9. Exit criterion (idle image whose `init` sleeps 60 s and reads the kernel's counters; harness checks on KVM for idle wake-ups and the IPC ceiling; footprint report) | the table above; CI job summaries carry the footprint table |

Measured under TCG (not the KVM targets of the exit criterion): kernel
event round trip 34–49 µs; 5 ms sleep worst case 6.5–7.2 ms; user timer
lateness 0.6–2.6 ms over 5 ms deadlines; boot-time 10 ms sleep 12.8–13.8 ms.
On CI with KVM (commit `c846dbb`): kernel event round trip 1.4 µs (1 vCPU)
and 58 µs (4 vCPUs, where the woken thread runs on another, halted CPU), 5 ms
sleep worst case 6.0 ms, user timer lateness 0.05 ms, fair share 150/151 ms,
`process_kill` to exit 1 ms, null system call 0.09 µs, longest console write
0.32 ms.

Footprint (KVM, idle image, 4 vCPUs): 4.3 MiB of RAM in use after boot
(112 KiB committed by user processes), idle CPU use 0.000%, boot timeline
bootloader 44 ms and kernel entry to `init` 103 ms (that includes the 10 ms
timer check of test images and starting three APs). `keel` is 3,114
non-blank lines.

**IPC round trip.** The first KVM measurement after step 8 was 21–22 µs.
Most of it was the TSC-deadline timer being rewritten on every switch (each
write is a VM exit): the timer is now re-armed only to fire earlier. A
profile on KVM then showed the scheduler's accounting doing about thirty
128-bit divisions per switch to convert between TSC ticks and nanoseconds;
those are now a multiply and a shift. Accounts without a CPU quota skip the
quota bookkeeping, setting a signal no longer allocates, a message's commit
no longer allocates, copies to and from user memory walk the page tables
once, and a server replies and receives in one call. Result: 2.5–3.3 µs
depending on the CI host. What remains, measured on KVM: two address-space
switches per round trip at about 110 ns each plus the TLB refills after
them (no PCID yet), the scheduler's locking and accounting, and three
system calls. Reaching 2 µs likely needs PCIDs (with matching changes to
TLB shootdown) and a direct call path that skips the run queue.

Changed along the way: M1 exit criterion 3 counted 100 Hz periodic ticks;
the timer is one-shot now, so that check measures a 10 ms sleep instead
(ROADMAP.md M1, item 3). `keel`'s `unsafe` budget went from 90 to 150 lines
(context switch, per-CPU state, SMP start-up, user page access); 129 are used
at M2's exit run (one more for the write-combining PAT setup).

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

### Milestone 3: Rust std port

Exit criterion run on 2026-12-08 by `cargo xtask test --m3` in CI run
48134990370 (commit `aa35f94`, branch `m3-std`, not yet merged to `main`)
on the Linux runner with KVM and on the Windows runner with TCG (QEMU from
MSYS2), and locally on Linux under TCG (QEMU 8.2): the same results in all
three places. Times below are from KVM; on Windows/TCG `m3exit` took
638-639 ms and the runs 373 s (4 vCPUs) and 317 s (1 vCPU).

| Exit criterion (ROADMAP.md M3) | 1 vCPU (KVM) | 4 vCPUs (KVM) |
|---|---|---|
| A std program using 64 threads, `mpsc`, `Instant` and `std::fs` reads (`m3exit`: 64 threads each read a 200 KiB file 4 times whole and in pieces, check every byte, report over `mpsc`) | PASS: 51 MiB read in 87 ms | PASS: 92 ms |
| regex 1.13.2: unit and integration tests | PASS: 73 passed, 1 ignored (by regex itself) | PASS: same |
| serde_json 1.0.157 | PASS: 146 passed, 2 skipped | PASS: same |
| hashbrown 0.16.1 | PASS: 108 passed, 3 skipped | PASS: same |
| crossbeam-channel 0.5.17 | PASS: 390 passed, 1 skipped | PASS: same |
| Whole run in QEMU | 175.6 s | 145.7 s |

717 tests passed, 0 failed, in 31 test binaries, each test in a child
process (libtest's panic=abort mode, `-Zpanic-abort-tests`), so the run
also exercised `std::process`, pipes and the `fs` service about 750 times
per CPU count. The test code is unmodified; the six skipped tests and the
other adjustments (regex from its git tag, small VROS ports of six
test-only dependencies) are listed with reasons in
`tools/crate-tests/README.md`. Skipped: four tests use `catch_unwind`
(VROS programs abort on panic), one uses TCP (no `std::net` yet), and one
runs the compiler (trybuild). Doctests are not run.

Steps of `docs/plans/M3.md`, verified locally and in CI by `cargo xtask
test` (the std image runs `runner`, which runs `stdcheck` from the boot
archive, on 1 and 4 vCPUs) and `cargo xtask test --m3`:

| Step | Evidence |
|---|---|
| 1. `random_get` (ChaCha20 seeded from RDSEED/RDRAND) | user test `random::random_bytes`; RFC 8439 vectors in `vros-chacha20`'s host tests |
| 2. Static PIE at random addresses | user test `process::layout_is_randomised` (three spawns, three code bases) |
| 3. Thread-local storage | user test `threads::tls_keys_are_per_thread` |
| 4. `vros-rt` for std (heap, threads, start-up block, stdio) | user tests `threads::rt_spawn_and_join`, `threads::rt_detached_stacks_are_freed`; `stdcheck` |
| 5. std for `x86_64-unknown-vros` | `stdcheck`: threads, Mutex, mpsc, Condvar, RwLock, Barrier, `thread_local!`, Instant, HashMap, 32 MiB Vec |
| 6. Boot archive, `fs`, read-only `std::fs` | `stdcheck` file checks (reads, seek, metadata, read_dir, errors, 8 concurrent readers) |
| 7. `std::process` and pipes | `stdcheck` process checks (exit codes, piped stdio, 1 MiB through a pipe, chained children, env, kill, a child's child) |
| 8. Exit criterion | the table above |

One observation for later: crossbeam-channel's `zero` binary took 64 s
on 4 KVM vCPUs against 13 s under TCG and 29 s on 1 KVM vCPU. It passes;
the cause (likely spinning and yielding under contention) is not yet
known.

### Milestone 4: devices and drivers

Exit criterion run on 2026-12-08 by `cargo xtask test --m4` (image
`build/vros-m4.img`: `init` → `supervisor` with `tools/m4/manifest.toml`)
locally on Linux under TCG (QEMU 8.2), 4 and 1 vCPUs, branch
`m4-devices`; CI results (Linux KVM, Windows TCG) are recorded under
"CI history" once the run is done.

| Exit criterion (ROADMAP.md M4) | 4 vCPUs (TCG) | 1 vCPU (TCG) |
|---|---|---|
| Read 256 MiB through `blk-virtio`, checksum matches (BLAKE3 of the data disk, computed by the harness when it wrote it; each sector's number checked too) | PASS: 5.2 s (48 MiB/s) | PASS: 5.7 s (45 MiB/s) |
| Kill `blk-virtio` in the middle of that read: `devmgr` restarts it within 500 ms, the client reconnects and resumes, checksum matches | PASS: back 19 ms after the kill (host clock), same hash | PASS: 13 ms, same hash |
| A test driver that programs DMA outside its domain is blocked by the IOMMU, the fault is logged with its pid, the system keeps running | PASS: `kernel: iommu: blocked DMA write to 0x70000000 by 02:00.0 (reason 0x5); domain 3 of pid 16`, pid 16 = `test-driver`; every later check ran | PASS: same |
| The process table holds exactly the manifest's entries and the drivers for present devices | PASS: supervisor, fs, devmgr, m4check, flaky, chatty, blk-virtio, input-virtio, input-ps2, test-driver; no `absent-driver` (its device is not present); `once` had exited by design | PASS: same (`flaky` between restarts) |

The same run also checks: start order by dependencies; a service gets
exactly its capabilities (and no other handles) and its account's memory
limit; service output reaches the log; restart at once after a failure,
then back-off 100, 200, 400 ms … up to 10 s; `on-failure` leaves a clean
exit stopped; a 1 KiB log ring keeps 1024 bytes; `devmgr` kills a driver,
resets its function (FLR, 100 ms) and restarts it, and the client
reconnects (116-135 ms); keys typed through QMP arrive as HID usages from
`input-virtio`, then, with it stopped, from `input-ps2`.

CI on Linux with KVM (run 48164005751, commit `3bc57e4`), every M4 check
PASS on 1 and 4 vCPUs: 256 MiB read in 850 / 823 ms (301 / 311 MiB/s),
same BLAKE3 as the harness; `blk-virtio` killed mid-read back in 13 / 16 ms
(host clock), same hash; DMA from `test-driver` (pid 14 / 16) blocked and
logged; process table exactly as above; `devmgr` kill and reconnect 111 /
109 ms (the 100 ms function level reset included).

CI on Windows (TCG, QEMU 11.1 from MSYS2; commit `72af28c`), every M4 check
PASS on 1 and 4 vCPUs: 256 MiB in 7.6 / 6.8 s, restart 14 / 32 ms, same hash;
stray DMA blocked and logged (pid 14 / 17). The first Windows runs failed
that check: the test driver gave virtio-rng a 16-entry queue where the
device offers 8. QEMU 8.2 accepted it; QEMU 11 marks the device broken, so
no DMA was attempted. `vros-virtio` now refuses a queue larger than the
device's maximum. In the M3 job on Windows, crossbeam-channel tests with
timing asserts (a 500 ms timer within 50 ms; spinning threads meeting
in time) failed now and then under TCG; `runner` now runs a failed crate
test binary a second time, and the harness accepts a pass on the retry
only without hardware acceleration (on KVM a retry still fails the run).

Observation: the M2 IPC round trip on CI's KVM hosts has ranged from 2.5 to
4.7 µs across the M4 runs (main itself measured 3.6 µs), with no kernel IPC
change in between, so it follows the CI host. It stays under the 5 µs hard
ceiling but is far from the 2 µs target (still the later PCID / direct-call
task). CI now prints the host CPU model so runs can be compared.

Steps of `docs/plans/M4.md` (each with its evidence there): harness and
QEMU devices; ACPI MCFG/DMAR and PCI objects; MMIO and port objects;
interrupt objects (MSI-X, I/O APIC); VT-d with interrupt remapping and
fault reporting; `supervisor` and the TOML manifest; `devmgr`;
`blk-virtio` and the block protocol; `input-virtio` and `input-ps2`. The
suite gained `devices::pci_config_access`, `bars_and_ports`,
`interrupts`, `dma_through_iommu` and `function_reset` (40 user tests).
`keel` unsafe lines: 146 of 150. The normal image (`cargo xtask run`) now
boots `init` → `supervisor` → `fs`, `devmgr` and the three drivers.

### Milestone 5: display and compositor

Exit criterion run by `cargo xtask test --m5` (three boots: the shell alone
at scale 1.0 and 1.5, then `build/vros-m5.img` with `tools/m5/manifest.toml`)
on CI with KVM (run 48177391723, commit `8d714fa`, AMD EPYC 7763), 4 vCPUs,
1920×1080, branch `m5-display`:

| Exit criterion (ROADMAP.md M5, docs/plans/M5.md step 10) | Result |
|---|---|
| The shell's golden screenshots match at scale 1.0 and 1.5 | PASS: `tests/golden/shell-1.0.png` and `shell-1.5.png`, exact match (shell ready 8 ms after start) |
| 60 s animation (`m5check`: three surfaces, one moved by the clock): p99 compositor frame time ≤ 4 ms, 0 missed presents (enforced on KVM) | PASS: 3600 frames, 0 missed; frame time p50 379 µs, p99 507 µs, max 4.5 ms; 26,775 px damaged per frame |
| No image crate's dependency tree contains `platform-host`, `winit`, `softbuffer` (or another host-only crate) | PASS (`cargo xtask lint`, `cargo tree --target all`) |

The same run also checks: `display` drives the virtio-gpu function at
1920×1080 inside its CPU reservation (4 ms per 16.67 ms, granted by the
manifest); five sample pixels of the static scene (background, opaque
surface, 50% white over the background and over the opaque surface, a
surface at 75% opacity) equal what `vros-ui`'s blending gives on the host;
a commit into the second buffer is shown and signalled (15 ms, the next
vblank included). Under TCG locally (QEMU 8.2, 4 vCPUs) the same checks
pass with 3600 frames, 0-1 missed and p99 3.5-4.3 ms (reported only).
`cargo xtask shell-host` shows the same shell in a window (checked under
Xvfb); its test composes the frame headless and finds it equal to both
golden screenshots, so the window and VROS draw the same pixels.

Reserved class (suite, KVM): a reserved thread next to four Fair spinners
wakes at worst 28 µs late on 1 vCPU and 694 µs on 4 (Fair, same load: 3.0
and 1.7 ms; AMD EPYC host), and 17 / 26 µs on an Intel Xeon 6975P host
(run 48184117966, every one of the 30 wake-ups under 1 ms). Two other runs
on Intel hosts saw a worst wake-up of 2.0 and 2.8 ms on 4 vCPUs while the
Fair thread's was 4.8 and 5.9 ms (about 3 ms more than usual for both), so
the whole virtual machine stalled; the harness now allows one of the 30
wake-ups over 1 ms and reports the rest; an overrunning reserved thread is held to its budget plus its
Fair share (60% against the Fair spinner's 39%). Under TCG on the Windows
CI host the wake-up was up to 70 ms late and the Fair share 29%; the
guest's own bounds there are now "wakes at all" and "at least 20%", and the
1 ms bound is the harness's, with KVM only.

Steps of `docs/plans/M5.md`: `virtio-vga` in the harness (the M1-M4
goldens still match); the Reserved class (`SchedControl`, `Reservation`,
`reservation_create`, `thread_reserve`); `vros-tokens` with the §9.4
checks (`cargo xtask theme-check`); IBM Plex fonts with `vros-text`
(`rustybuzz`, `swash`); `vros-ui` (canvas, composition, `Platform`);
`display` (virtio-gpu 2D, compositor, 60 Hz virtual vblank, frame-time
record); `shell` on `platform-vros`; `platform-host` and `shell-host`. The
normal image (`cargo xtask run`) now boots to the rail and the Command
surface. `keel` unsafe lines: 146 of 150 (M5 added none).

Seen once locally under TCG and not again (also not on CI): the M4 run's
first block request got no completion within 10 s; the M4 checks passed
on the next run.

### Milestone 6: input, tasks and the Command surface

Exit criterion run by `cargo xtask test --m6` (two boots: `build/vros-m6.img`
with `m6check`, then `build/vros-m6-shell.img` with the real shell driven by
keys through QMP) on CI with KVM (run 48205537307, commit `44542e7`, Intel
Xeon 6975P-C), 4 vCPUs, 1920×1080, branch `m6-input`:

| Exit criterion (ROADMAP.md M6, docs/plans/M6.md step 9) | Result |
|---|---|
| `Super+Space`, type `term`, `Enter`: a terminal appears in the current task | PASS: the Command surface lists `term` under APP; `shell: started term as window 1 in task 1 (pid 11)` |
| `ps` lists `term` | PASS: `11 term UserIntent 8 ms 128 KiB` |
| `term`'s provenance shows `UserIntent` (`why` on its own pid, read from the serial log) | PASS: `cause UserIntent (intent 7), account 11` |
| `Super+N` makes a task and `Super+Shift+2` moves the window there | PASS: after `Super+N`, `Super+1`, `Super+Shift+2`, `Super+2`: task 2 of 2 holds the window |
| Golden screenshots match at each step | PASS: `tests/golden/m6-command.png`, `m6-term.png`, `m6-moved.png`, exact (the title strip's live CPU and memory blanked) |
| Key-to-glyph latency ≤ 1 frame + 2 ms (18.7 ms) on KVM | PASS: medians per command line 9.8, 10.4 and 11.9 ms (`ps`, `why`, `clear`) |

The first boot also checks, on the same run: Shift+A through QMP types `A`
with Shift held and brings an intent (134 µs from the driver to the
client); that intent makes a spawn `UserIntent`; a held key repeats 30
times without intents; a tablet click brings an intent; one window
manager (client `shell`) places and moves any surface and apps cannot
place; `term` runs `echo`, `ps` and `why` from keys. Windows CI (TCG,
QEMU 11.1.3) passes the same checks with key-to-glyph reported (medians
29, 12 and 14 ms). Locally under TCG (QEMU 8.2): all pass, medians 10-35
ms.

Steps of `docs/plans/M6.md`: kernel intents (`IntentMint`, `Intent`, ABI
7); the virtio tablet; the `input` service with the US keymap, modifiers,
auto-repeat and an intent per press; window management in `display`;
`term`; the shell as window manager (tasks as accounts, the 12-column
grid, hairline frames with title strips and live statistics, focus marks,
eased moves, the Command surface over `system/apps.toml`, the switcher,
the pointer and click to focus). Departures in `docs/plans/M6.md`.

Fixed on the way: the kernel could give one interrupt vector to two
drivers binding at the same moment (a vector whose interrupt object was
still being built counted as free), so one driver never saw its
interrupts. This was the "QEMU dropped the keys" flake seen since M4
(about one run in three locally before the fix, none in nine since).

### Milestone 7: transparency tools

Exit criterion run by `cargo xtask test --m7` (two boots of
`build/vros-m7.img`, the system with the real shell and a test app `hog`,
driven by keys through QMP) on CI with KVM (run 48222459252, commit
`9483f8d`, Intel Xeon 6975P-C), 4 vCPUs, 1920×1080, branch
`m7-transparency`:

| Exit criterion (ROADMAP.md M7, docs/plans/M7.md step 10) | Result |
|---|---|
| A scripted scenario starts a CPU hog in a task | PASS: `hog` from Command in task 2 (it starts one child that waits) |
| Through the Lens (`Super+I`, hint letter, `m`) it is limited to 10% | PASS: `Super+I`, `a`, `m`, `10`, `Enter` runs `vros proc limit task2/hog --cpu 10%` |
| Measured 9-11% over 10 s | PASS: 10.0% over 10.97 s (two `vros ps` in `term`) |
| The log drawer shows its output with one keystroke | PASS: `` Super+` `` slides up the hog's log (16 lines, last `hog: second 14, spinning`); golden `tests/golden/m7-drawer.png` exact, its lines blanked |
| Stopping the task ends every process it started | PASS: the Lens's `k` on task 2 runs `vros task stop 2`; the hog and its child exit, `vros ps` shows no task 2 process |
| The stopped task leaves the rail and the Lens (fix, 2026-12-10) | PASS: after `vros task stop 2` the shell shows `task 1 of 1`; later tasks move down one, "task N" names follow; the last task stays |
| Each UI action logged its command form | PASS: `vros run term --task 1`, `vros task new`, `vros run hog --task 2`, `vros proc limit task2/hog --cpu 10%`, `vros task switch 1`, `vros task switch 2`, `vros task stop 2`, `vros task switch 1` |
| Those commands through the `vros` CLI on a fresh boot reproduce the same state | PASS: typed into `term` in two lines (`a; b; ...`, each ending back in task 1, then `vros ps`); both `vros ps` tables equal the first boot's (task 2 with `hog` at 10.0%, then no task 2 process) |

Windows CI (TCG, QEMU 11.1.3) passes the same checks (hog 10.0% over
10.96 s, reported). Locally under TCG (QEMU 8.2): all pass, 10.0%.

The suite checks the kernel parts on 1 and 4 vCPUs (KVM): a Background
spinner gets 0‰ next to a Fair one and 999‰ alone; a paused account uses
0‰ and gets 999‰ back on resume; `account_kill` ends a subtree; 200 ms
billed through a charge shows as 200 ms in the client's account and as
done for others in the worker's, and the worker is not held by the
client's 10% quota; the accounts topic lists every account with live
processes, parents first.

Built (steps of `docs/plans/M7.md`): ABI 8 (`account_suspend`,
`account_kill`, `charge_create`, `thread_bill_to`, the Background class,
billed time and wake-ups in the statistics, the accounts topic); the
command grammar (`shared/command`) with `bin/vros`, both run by one
executor in the shell, which logs every action as `shell: command: ...`;
a log per app (64 KiB ring) and the supervisor's control requests
(`vros svc list|on|off|log`); the Lens (peek on `Super` held, `Super+I`
latched, hint letters, `k p m c` and the log and monitor verbs); the log
drawer; `vros` lines, `why` and `:services` in Command; `monitor`
(processes by task then tree, kernel-measured CPU, memory, wake-ups,
provenance, services with on/off, work done for others and billed);
`display` bills frames made for one client to that client's charge.
Departures in `docs/plans/M7.md`.

### Milestone 8: persistent storage

Exit criterion run by `cargo xtask test --m8` on CI with KVM (run
48258038701, commit `d9a09da`, AMD EPYC 9V45), 4 vCPUs, branch
`m8-storage`, each part on a fresh disk the harness owns:

| Exit criterion (ROADMAP.md M8, docs/plans/M8.md step 8) | Result |
|---|---|
| A filesystem stress test (parallel create/write/rename/delete, 1 GiB total) passes | PASS: 4 threads wrote 1034 MiB in 5179 operations in 12.2 s (84.5 MiB/s; TCG locally 20.5 MiB/s); all 641 surviving files (234 MiB) and every directory listing equal the model; the volume check (every block read and its checksum verified) finds no problem, in the guest and again on the host |
| A crash test kills QEMU at 50 random points during writes | PASS: 50 boots, each killed (QEMU's process, no warning) 0.3-4.3 s after the writer started; 28305 rounds written and synced in all |
| After each reboot the filesystem mounts clean | PASS: every boot mounts the volume; the guest's check and the host's check of the volume file between boots find no problem |
| Every file synced before the kill is intact | PASS: every round the log records as synced (the last 16 kept) has its exact bytes, and no round a boot reported synced is missing at the next |

Also checked by the same run: `mkfs --blank-only` formats the blank disk
at boot; a FAT32 disk made on the host (by the `fatfs` crate) is mounted
as `media/m8media`, VROS reads the host's files (a long name, 300 KB)
and writes a directory, 2.5 MB and a rename, and the host reads them
back exactly; a service turned off on the first boot (`sleeper`) is
saved on the volume and not started by any later boot.

Windows CI (TCG, QEMU 11.1.3) passes the same checks with 10 kills
(1 GiB at 20.4 MiB/s; 1352 rounds intact). Locally under TCG (QEMU 8.2):
all pass (10 kills, 1251 rounds). One Windows run of the commit before
failed the M5 shell screenshot under TCG and passed on the next commit
(nothing in the shell's drawing changed between them).

Host tests (`cargo xtask lint`): `vros-vrfs` (a crash at every write of
a commit sequence with random subsets of unflushed writes lost, random
operations against a model, corruption detection, a full volume, 128 MiB
of churn) and `vros-fat` (volumes made by `fatfs` read, volumes written
here read by `fatfs`, random operations against a model, a full volume,
FAT16 refused).

Built (steps of `docs/plans/M8.md`): VRFS (`shared/vrfs`: copy-on-write
B+tree, two superblocks switched atomically, 24-byte block references
with BLAKE3-128 checksums, a space map, inline data and extents, a
checker); `fs` serves the root volume as `volume` (sessions, write,
truncate, rename, remove, mkdir, sync, check, paged listing, directory
capabilities; a commit every 5 s, after 64 MiB, and on sync) and FAT32
media as `media/<label>` (`shared/fat`, long names); `std::fs` writes;
`mkfs` (`cargo xtask mkfs`, `fsck`, and `bin/mkfs`); `cargo xtask run`
attaches `build/volume.img`; the `namespace:<service>` capability; apps
given `home` get `volume/home` as their namespace; services turned off
stay off. Departures, and what is not done from the design's §6
(per-account disk I/O, a data cache charged to clients), in
`docs/plans/M8.md`.

Fixed after the exit run (verified by booting the default image locally:
the shell starts): a process start passes up to 16 handles (was 8; ABI
9), since the shell now needs 9; manifests asking for more are refused.

### Milestone 9: networking

Exit criterion run by `cargo xtask test --m9` on CI with KVM (run
48269324601, commit `7cd8fc3`, AMD EPYC 7763), 4 vCPUs, branch
`m9-network`, the guest on QEMU's user networking (virtio-net) and the
harness serving HTTP, DNS and UDP echo on the host:

| Exit criterion (ROADMAP.md M9, docs/plans/M9.md) | Result |
|---|---|
| An std program fetches a file over HTTP from the host | PASS: `net` got a DHCP lease (10.0.2.15/24, router and DNS 10.0.2.2); `files.vros.test` resolved through `net`'s resolver from a DNS server the harness runs (27 ms, 1 query); `std::net::TcpStream` fetched 64 MiB and its BLAKE3 equals the host's |
| At least 200 Mbit/s | PASS: 935.3 Mbit/s (64 MiB in 573 ms); TCG: 195.7 Mbit/s on Windows CI, 181-206 Mbit/s locally (not enforced without acceleration) |
| Bytes are billed to the client's account | PASS: 67108909 bytes in and 44 out billed to `m9check`'s account, equal to the bytes it moved (0.000% apart); 57.5 ms of CPU billed to it by services |
| A program without the network capability is refused, visibly | PASS: `connect`, `bind` and `lookup_host` fail with "access denied", and the program's denials ring holds the 3 refused calls |

Also checked by the same run: a UDP datagram to the host and its echo;
the network panel (`vros net` for the shell; a client sees its own
sockets) lists the link, the address, the client with its bytes and its
TCP connection; the program ends cleanly. Windows CI (TCG, QEMU 11.1.3)
passes all nine checks.

Built (steps of `docs/plans/M9.md`): the frame protocol
(`vros_abi::netproto::frame`, the block ring carrying Ethernet frames);
`net-virtio` (virtio-net driver, `deny(unsafe_code)`); `net`
(`smoltcp` 0.13: DHCPv4, a DNS resolver, TCP and UDP sockets, the
socket protocol `sock`, per-client billing); `std::net` (TcpStream,
TcpListener, UdpSocket, lookup_host; IPv4) in the std port; the manifest
and app capability `network`; `AccountStats` net bytes and
`charge_report` (ABI 10); the monitor's network view (key `n`) and
`vros net`. Departures in `docs/plans/M9.md`.

### Milestone 10: audio

Exit criterion run by `cargo xtask test --m10` on CI with KVM (run
48284127236, commit `c79aacc`, AMD EPYC 9V74), 4 vCPUs, branch
`m10-audio`: QEMU's `intel-hda` with `hda-duplex` writes the sound card's
output to a WAV file (48 kHz, 16-bit, stereo); `m10check` plays 1 kHz at
half scale for 600 s through `audio`, and a second program (as the
client named `shell`) sets its volume to 50% after 300 s.

| Exit criterion (ROADMAP.md M10, docs/plans/M10.md) | Result |
|---|---|
| 1 kHz ± 1 Hz in the captured output | PASS: 1000.0000 Hz from the phase drift over 600.0 s |
| No gaps | PASS: the captured tone is exactly the 28,800,000 frames played (nothing dropped or repeated); all 60,000 windows of 10 ms are the sine (worst residual 0.003% of the level); both channels equal |
| 0 under-runs with a 10 ms period | PASS: 0 device and 0 stream under-runs; period 10 ms, lead 40 ms; `audio` in a 2 ms / 10 ms reservation, latest wake-up 535 µs after its period began |
| A scripted volume change appears in the captured amplitude | PASS: amplitude 16384 before and 8192 after, one fall, 299.99 s into the tone |

Windows CI (TCG, QEMU 11.1.3) passes the same checks with a 120 ms lead
(period still 10 ms; TCG delays wake-ups by tens of milliseconds at
times): exact length, 1000.0000 Hz, 0 windows off the sine, 0 under-runs,
change at 300.30 s; QEMU dropped none of its own buffer. Locally under TCG
(QEMU 8.2) the same with a 120 ms lead; with a 40 ms lead one local run
counted one device under-run (a wake-up 48 ms late).

Built (steps of `docs/plans/M10.md`): `audioproto` (PCM between driver and
`audio`, streams between programs and `audio`); `audio-hda` (controller
reset, codec walk through the immediate command registers, output path,
one stream over a buffer descriptor list, the DMA position buffer shared
with its client; no interrupts); `audio` (mixer with per-stream and master
volume, 10 ms period, device and stream under-run counters, the device
stopped when idle); CPU reservations for services in the manifest;
`rt::audio`; `vros audio` and `vros audio volume <target> N%`; the
monitor's audio view (key `a`). Departures in `docs/plans/M10.md`.

### Milestone 11: USB

Exit criterion run by `cargo xtask test --m11` on CI with KVM (run 48304361858,
commit `0259793`, Intel Xeon 6975P-C),
4 vCPUs, branch `m11-usb`. The machine has `qemu-xhci` with a `usb-hub`
holding `usb-kbd` and `usb-tablet` (no virtio input), a VRFS root volume
on virtio-blk, and a 64 MiB FAT32 image for a `usb-storage` stick.

| Exit criterion (ROADMAP.md M11, docs/plans/M11.md) | Result |
|---|---|
| The M6 scenario passes using USB input only | PASS: all M6 checks; golden images `m6-command`, `m6-term`, `m6-moved` exact; key-to-glyph medians 16.1, 10.4 and 7.6 ms (limit 18.7 ms) |
| A hot-plugged FAT32 stick (QMP `device_add`) appears in Command under `/` | PASS: enumerated at SuperSpeed root port 2, `usb-storage@01:00.0-2:0` started by `devmgr`, mounted as `media/stick`; typing `/media/stick/` lists `/media/stick/data.bin` |
| A file copied from it matches its checksum | PASS: `vros copy /media/stick/data.bin /volume/data.bin` typed in Command; after shutdown the host reads the copy from the volume image: 4,194,304 bytes, BLAKE3 equal to the original's |
| `device_del` during idle is handled without errors | PASS: `usb-xhci` sees the port go, `devmgr` marks the instance gone (not restarted), `fs` drops `media/stick`; no error line from `usb-xhci`, `usb-storage`, `fs` or `devmgr` |

The first run of that commit failed only the plain M6 test's key-to-glyph
latency on KVM (median 19.1 ms against 18.7 ms, the same miss seen once at
M8), before the M11 step; the re-run passed everything. An earlier
commit failed the M11 input phase on KVM because the first key came
before the USB keyboard was found; the test now waits for it.

Windows CI (TCG) passes the same checks (QEMU 11.1.3; the input phase in 16.9 s, the storage phase in
35.4 s). Locally under TCG
(QEMU 8.2) all checks pass; the input phase takes 15 s and the storage
phase 33 s.

Built (steps of `docs/plans/M11.md`): `usbproto` (sessions between
`usb-xhci` and class drivers: descriptors, DMA buffers, control and bulk
or interrupt transfers as tagged messages); `usb-xhci` (controller start,
command and event rings, root ports and hubs, enumeration and
configuration, hot-plug and unplug, MSI-X); `devmgr` USB instances matched
by interface class, removal of gone devices, and `watch` for programs that
follow devices (`input`, `fs`); `vros-hid` (report descriptor parser and
decoder; keyboards, buttons, absolute and relative pointers) and
`usb-hid`; `usb-storage` (Bulk-Only Transport, SCSI) serving the block
protocol; `fs` mounting and dropping FAT media as devices come and go; the
Command surface's `/` scope for files; `vros copy`. Departures in
`docs/plans/M11.md`.

### Milestone 12: displays complete

Exit criterion run by `cargo xtask test --m12` on CI with KVM (run
48345894829, commit `58a0178`, Intel Xeon 6975P-C), 4 vCPUs, branch
`m12-displays`. The machine has `virtio-vga` with two outputs: head 0 at
1920×1080, head 1 enabled by the harness through QEMU's VNC server at
2560×1440 (hot-plug), `display --scale 1.0,1.5`.

| Exit criterion (ROADMAP.md M12, docs/plans/M12.md) | Result |
|---|---|
| Golden screenshots match per output (1920×1080 at 1.0, 2560×1440 at 1.5) | PASS: `m12-out0-1.0` and `m12-out1-1.5` exact (head 1 shows `term` in task 2, its title strip's live statistics blanked) |
| The 60 s animation meets the frame targets on both outputs at once | PASS: output 0 3584 frames, 0 missed, p99 0.62 ms, max 0.76 ms; output 1 3600 frames, 0 missed, p99 0.95 ms, max 1.15 ms (limit p99 4 ms, 0 missed) |
| Changing output 1's scale to 1.25 through the display panel by scripted input re-lays out within one frame | PASS: monitor, `d`, Down, `-` five times (1.5 → 1.25, each through `vros display 1 scale ...`); each change shown 0 or 1 frames after the vblank it took effect at (0, 1, 0, 1, 1); the shell's redraw took 9.3–12.0 ms; request to present 25–43 ms |
| ... and matches its golden image | PASS: `m12-out1-1.25` exact |
| Hot-plug and unplug without errors | PASS: output 1 arrives on the host's resize (13 modes from its EDID), the shell gives it task 2; unplugged (`0×0`), `display: output 1 left`, the shell keeps one output; no error lines |

"Within one frame" counts from the vblank at which the change takes effect
(the first after the request); see the departure in `docs/plans/M12.md`.
Counted from the request, 2 of 5 changes in an earlier run showed one
frame later, when the request came just before a vblank.

Windows CI (TCG, QEMU from MSYS2) passes the same checks; golden images exact;
re-layout frames are reported only (5–12 frames under TCG, the shell's
redraw 85–200 ms). Locally under TCG (QEMU 8.2) all checks pass.

Since this milestone, CI runs the milestone checks in parallel jobs (M4–M7,
M8, M9+M11+M12, M10 on each OS); the whole run took 16 minutes instead of
about 50. The M6 key-to-glyph check takes the median of every key typed
(it took the median per command line, and the first line, `ps`, has two
keys); on this run 10.8 ms (M11, USB input) and 8.0 ms (M6).

Built (steps of `docs/plans/M12.md`): `vros-edid` (EDID base block:
detailed, standard and established timings); `display` driving every
virtio-gpu scanout (resource and DMA frame per output, mode setting,
per-output vblank, damage and frame-time record with a histogram,
configuration-change interrupt for hot-plug, re-layout hold and
measurement); `dispproto` ABI 11 (`OUTPUTS`, `MODES`, `CONFIGURE`,
per-output `STATS`); `Platform::outputs`, `modes`, `configure`,
`frame_stats`; the shell on several outputs (a task and a rail per output,
focus with `Super+O` or a click, Command, Lens and drawer on the focused
output, apps sized at their output's scale, hot-plug); `vros display`,
`vros display <n> scale <s>`, `vros display <n> mode WxH[@hz]`; the
monitor's display view (`d`); the harness's RFB client and per-head
screenshots. Departures in `docs/plans/M12.md`.

### Milestone 13: complete desktop, release 0.1

Acceptance run `cargo xtask test --all` on CI with KVM (workflow
`release.yml`, run 48401125041, commit `38fd424`, Intel Xeon 6975P-C),
branch `release/0.1`: **13 of 13 parts passed in 35.5 min** (M1/M2 suite
and idle, std, default image, M3-M13, metrics). Merged to main
2026-12-09 (`38fd424`).

| Exit criterion (ROADMAP.md M13, docs/plans/M13.md) | Result |
|---|---|
| The full acceptance suite passes in one run | PASS: 13 of 13 parts, 35.5 min |
| Every ARCHITECTURE.md §12 metric meets its target on KVM | PASS except one: RAM after boot 70.0 MiB (target 96), kernel RAM 15.4 MiB (16), boot to first frame 0.426 s (1 s), kernel entry to init 43.8 ms (50), idle wake-ups 0.01/s (5), idle CPU 0.000 % (0.1), image 64 MiB (64). **IPC round trip 3.72 µs: target 2 µs not met** (ceiling 5 µs enforced; 2.32 µs on AMD EPYC hosts) |
| An external theme (palette + wallpaper + glyphs) installs, passes `vros theme check` and every bundled tool renders with it | PASS: theme `paper` (Andre's palette and wallpaper) installs, term, settings and monitor take it; goldens `m13-paper-tools` and `m13-graphite-tools` exact; Andre's original glyphs (stroke `#000000`) are the failing fixture |
| Scripted soak, no crashes, RAM growth < 1 % after the first hour | NOT RUN yet: postponed by Andre (3 hours instead of 8 when it runs, his call); `cargo xtask soak --hours 3` |

Built (steps of `docs/plans/M13.md`): `cargo xtask test --metrics`;
`vros-svg`, `vros-qoi`, `vros-theme` (theme packages, colour PNG icons
converted at install); wallpaper surface per output and live theme
reload; `vros theme check/install/use/list`; settings
(`/volume/etc/settings.toml`, `vros settings`, `:` in Command, the
settings app); the tools to DESIGN.md §6.5; footprint work (PCIDs,
stated TSC/LAPIC rates, VT-d start on its own thread); `test --all`,
`soak`, `soak.yml` and `release.yml`. Departures in `docs/plans/M13.md`.

### Milestone 14: installing software

Exit criterion run by `cargo xtask test --m14` on CI with KVM (run
48418588887, commit `df96df9`, AMD EPYC 9V74), 4 vCPUs, branch
`m14-packages`; Windows CI (TCG) passes the same checks with 10 kills.
The machine boots the M14 image (the test repository key trusted) with a
volume and a FAT32 USB stick holding four repositories: `repo` (hello
1.0.0, notes 0.3.2), `repo2` (hello 1.1.0, which asks for `network`),
`badsig` and `tampered`.

| Exit criterion (ROADMAP.md M14, docs/plans/M14.md) | Result |
|---|---|
| Install two packages from a USB repository and run both from the store; `why` names package, version, generation | PASS: `vros install hello notes --from /media/stick/repo` plans both (149 KiB) and asks to approve `home` for notes; `vros approve` in Command makes generation 1; `vros exec hello` answers `why: pid 21: hello 1.0.0 from the store (generation 1)`; `notes add buy milk` keeps the note in the home directory |
| Upgrade one and roll back, surviving reboots | PASS: upgrade from `repo2` makes generation 2 (marked good after the shell is shown); `vros rollback` makes 1 current and hello runs as 1.0.0; 1 is still current after a reboot; `vros rollback 2` goes forward again |
| 30 kills during changes each leave the old or the new generation, complete | PASS: 30 of 30 (12 new, 18 old), QMP `quit` 0-2.5 s after the Enter of `vros remove notes` or `vros approve`; after each, host fsck clean and every pinned package's bytes match the lock; no change refused afterwards |
| A package with one changed byte and an index with a bad signature are refused | PASS: `the file does not match the index (blake3 c2a854fe…, expected 44c9da7b…); nothing changed` and `index.sig is not a trusted key's signature of index.toml; nothing changed` |
| An app using a permission it was not given gets a recorded denial | PASS: `vros exec hello net` (1.0.0, no `network`): `hello: network: refused`, and its denials ring shows `refused: call 63 without network` |
| An upgrade asking for a new permission waits for a key press; a program's line cannot approve it | PASS: the upgrade answers with `hello asks for: network` and waits; `vros approve` from `term` is refused (`approving needs a key press`), typed in Command it makes the generation |
| A generation that never starts well falls back on the next boot | PASS: with the shell never reporting a good start, the store counts starts 1 and 2 of generation 2, and at the third switches back to generation 1 |
| Packages from Windows and Linux CI are byte-identical | PASS: `hello-1.0.0.vpkg` and `notes-0.3.2.vpkg` identical (same-image job, run 48415615834) |

The first CI run (48415615834) passed too but showed a bug: on Linux, 18
kills in a row left the old generation. A kill after `etc/system.toml`
was written but before the switch left `notes` out of the config while
the current generation still had it, so every later `vros remove notes`
was refused. Removing a name the current generation has now finishes
that change, and the kill test fails if the store refuses the typed
change (`df96df9`).

Built (steps of `docs/plans/M14.md`): `exec_grant` (syscall 107, the
`exec-grant` capability, held only by the store) and `intent_use`
(syscall 108); `vros-pkg` (package and index format, Ed25519 signatures
with `ed25519-dalek`, `system.toml`, `system.lock`, the resolver);
`cargo xtask package`, `sign-index`, `serve`; test packages `hello` and
`notes`; the `store` boot service (folder, USB and plain HTTP sources,
store entries checked by BLAKE3 on every run, generations switched in
one commit, start counting and fall-back, `gc`); `storeproto`; the
shell's `vros install/remove/apply/upgrade/approve/generations/rollback/
gc/exec`. Departures in `docs/plans/M14.md`. Not done yet: the release
signing key (Andre's; `system/store-keys` is empty, so a normal image
trusts no repository), installed apps in the Command list, services
from packages.

### Milestone 15: whole-system generations

Exit criterion run by `cargo xtask test --m15` on CI with KVM (run
48437735909, commit `35a869e`, AMD EPYC), 4 vCPUs, branch
`m15-rollback`; Windows CI (TCG) passes the same checks with 10 kills.
The base system (kernel, init, boot archive) is the package `vros-base`
in the store; the bootloader reads the volume read-only through UEFI
block I/O, checks the base against the lock (BLAKE3) and starts it.

| Exit criterion (docs/plans/M15.md) | Result |
|---|---|
| Upgrade `vros-base` from a USB repository; after a restart the kernel reports it and a bundled app runs | PASS: `vros install vros-base@0.2` makes generation 2 at once (nothing new to approve); after the restart `kernel: vros-base 0.2.0, generation 2`; `vros exec hello` runs from the store under it |
| `vros rollback` and a restart bring back 0.1.0, surviving one more restart | PASS: `generation 1 is current (was 2); restart to start it (vros-base 0.2.0 -> 0.1.0)`, 0.1.0 starts twice; `vros rollback 2` goes forward again |
| A base whose init fails: after two failed starts the bootloader starts the last good generation, the store reports it | PASS: 0.3.0 (broken init) counted as start 1 and 2, then `boot: generation 3 did not start twice; starting generation 2` and `store: ... back to generation 2` |
| A base whose shell never reports a good start falls back the same way | PASS: 0.3.1 counted twice, then generation 2 again |
| Space held at power-on shows the menu; 0 starts the boot partition's system for one boot | PASS: the menu lists every generation and 0; `vros generations` then says `running now: the boot partition's system`; the next boot starts generation 2 again |
| One changed byte in the stored base: generation 0 starts, saying why | PASS: `vros-base 0.2.0 does not match its lock (blake3 d9fff275..., expected e69ca52c...); starting the boot partition's system (generation 0)` |
| 30 kills during a base upgrade each leave the old or the new generation, and the next boot starts it | PASS: 30 of 30 on Linux (QMP `quit` 27-2351 ms after Enter), 10 of 10 on Windows |
| Boot to first frame within 1 s on KVM with the base from the store | PASS: 0.413 s (the bootloader reads and checks 26 MiB in 206-242 ms) |
| `vros-base` packages from Windows and Linux CI are byte-identical | PASS (same-image job compares `cargo xtask package-base` output) |

The first KVM runs missed the boot-menu check: the harness started
pressing Space after the firmware had already looked for it. It now
presses from the firmware's first line. The Windows M10 audio-gap flake
showed again in this run (QEMU dropped frames itself); its re-run is
separate from M15.

Built (steps of `docs/plans/M15.md`): the bootloader reads VRFS
read-only and unpacks `vros-base` from the current generation, counts
starts in the UEFI variable `VrosBootTries` and falls back after two;
`BootInfo` carries generation, fall-back and base (ABI 15, topic BOOT);
`cargo xtask package-base`; the boot menu (Space held); the store reads
the bootloader's record instead of counting itself; firmware variables
kept across the boots of one test. Departures in `docs/plans/M15.md`.
Not done: upgrading the bootloader itself, signature checks at boot
(H1), splitting the base.

### Milestone 16: everyday apps

Exit criterion run by `cargo xtask test --m16` (branch `m16-apps`):
locally under TCG, all 19 checks pass; CI group M16 runs it on Linux KVM
and Windows. One boot installs five packages from a signed USB
repository and drives each with keys.

| Exit criterion (docs/plans/M16.md) | Result |
|---|---|
| The apps install from the store and Command offers the windowed ones | PASS: `vros install edit files tools view web` (8.4 MiB), approved in Command; `shell: apps from the store: edit files view web` |
| `edit` writes a file and quits | PASS: `i`, two lines, `Esc`, `:w hello.txt` -> `edit: wrote hello.txt (29 bytes)`, `:q` |
| The tools run in a terminal by name | PASS: `ls -l`, `cat`, `grep -n`, `mkdir`, `cp`, `find -name`, `wc` each answer from `tools 1.0.0 from the store (generation 1)` |
| `files` makes a folder and opens a file in `edit` | PASS: `files: made folder docs`, Enter on `hello.txt` -> `vros run edit -- /hello.txt` -> `edit: opened /hello.txt (2 lines)` |
| `view` shows a picture | PASS: `view: /pic.png 640x400` |
| `web` loads a page over HTTP, follows a link by its letters (a redirect to a chunked page), goes back, refuses HTTPS with the reason | PASS: `loaded http://10.0.2.2:P/ (title VROS test page, 3 links, 563 bytes)`; `f a` -> `/moved` -> 302 -> `page2.html` (chunked); `H` loads `/` again; `https://example.com/: HTTPS pages need TLS, which VROS does not have yet` |
| The default image's metrics stay within target | PASS (metrics job, CI 48442110674): RAM 72.4 MiB, kernel 15.5 MiB, first frame 0.372 s, kernel to init 29.7 ms |

Built: windowed package apps (store `apps` with permissions, shell lists
and starts them with `display`, `app` and the boot archive; `vros run APP
[--task N] [-- ARGS]`); `platform-vros` `std` feature; `vros-app`
(window, keys, painter, `control_line`); `vros-editor` (10 host tests);
`vros-html` (tokenizer, reader, URLs, HTTP answers; 6 host tests);
packages `edit`, `files`, `tools`, `view`, `web`; `term` runs installed
commands by name. No new crates. Screens in `build/m16-*.png`. Not done:
pictures in `web`. Merged 2026-12-10 (main `e6b3ac0`).

#### M16 continued: HTTPS and a wall clock (branch `web-tls`)

| Check (`cargo xtask test --m16`) | Result (local TCG) |
|---|---|
| `web` reads a page over HTTPS from `openssl s_server` on the host: TLS 1.3, test chain (RSA root, P-384 intermediate, P-256 leaf for 10.0.2.2) trusted through `certs/` in the home directory, dates checked | PASS: `web: loaded https://10.0.2.2:P/index.html (title Secure page, 0 links, 125 bytes)` |
| `date` tells the time from the firmware clock, within 10 minutes of the host's | PASS: `2026-12-10 06:56:57 UTC` (host 06:57:52) |
| A real site over the internet with Mozilla's roots (Linux CI only, `VROS_M16_INTERNET=1`) | PASS (CI 48492795294, Linux KVM): `web: loaded https://example.com/ (title Example Domain, 0 links, 577 bytes)`, dates checked |

Host checks (`cargo test -p vros-tls`): RFC 8439 Poly1305 and
ChaCha20-Poly1305 vectors, RFC 5869 HKDF, RSA PKCS #1 and PSS (2048,
3072) and ECDSA P-256/P-384 signatures made with Python `cryptography`,
a certificate chain with names, wildcards, IP names, expiry and a changed
byte, and every root in `roots.bin` (116 of 117 usable; all with SHA-2
self-signatures verify). By hand: the client against `openssl s_server`
with ECDSA P-256, P-384 and RSA-3072 (PSS) servers.

#### Fixes after M16 (2026-12-10, branch `run-apps`)

- **term would not open** (Andre's PC): `term: cannot make a surface`.
  The display service's memory ceiling (96 MiB) held every surface:
  at 2560x1440 the wallpaper, the Lens (kept after closing), the drawer
  and two windows used it up. Ceiling 512 MiB (only surfaces in use take
  memory); the Lens gives its surface back when it closes; term says
  what the display answered. `cargo xtask test --default` now runs at
  2560x1440, opens the Lens and the drawer, then three terms and the
  monitor in one task (PASS locally, TCG; failed before the fix).
- **Everyday apps on a person's run**: `cargo xtask run --apps` attaches
  a stick with the five app packages (`vros install ... --unsigned`,
  then `vros approve`). Checked by hand under TCG: the install answers
  after about a minute, during which the shell waits for the store, so a
  `vros approve` typed meanwhile comes too late for its key press.
  Not done: asking the store without making the shell wait.
- **The install "seems to freeze"** (Andre's PC, fixed on
  `m17-everyday`): it was slow and silent, not stopped. FAT asked the
  stick for one cluster (512 bytes) per request, so 2 MiB took 12 s under
  TCG, and an unsigned install read every package twice. FAT now moves
  clusters that follow each other on disk in one request (host test
  `clusters_in_a_row_are_moved_in_one_request`), the store keeps what it
  read for the index and prints what it reads and how long each part
  took, and Command shows `working: the store is reading and checking
  packages` before the shell waits. Five apps (8.9 MiB), local TCG
  (`VROS_M17_ONLY=install cargo xtask test --m17`): 48.5 s with one read
  per package, 3.1 s with both changes (2 MiB read in 0.33 s).

### Milestone 17: everyday basics

Exit criterion run by `cargo xtask test --m17` (branch `m17-everyday`):
locally under TCG, all 22 checks pass in two boots (152 s and 16 s); CI
group M17 runs it on Linux KVM and Windows. English (US) only: the
roadmap's layout check is not part of M17 (Andre, 2026-12-10).

| Exit criterion (docs/plans/M17.md) | Result (local TCG) |
|---|---|
| Copy in one app, paste in another, through the shell only | PASS: `yy` in `edit` -> `shell: window 1 copied 33 byte(s)`; `vros clip` shows it; `Ctrl+V` in Command and in `web`'s address line (the page then loads from the host); `y` in `web`; `Ctrl+Shift+V` in `term` |
| A paste needs a key press in the focused window | PASS: no paste refused in the run; refusals are covered by the shell's host tests |
| `vros clock` tells the host's time plus the offset | PASS: `12:30  Thu 10 Dec 2026  UTC+02:00`, within 90 s of the host; the offset is kept over a reboot |
| A notification shows as a card and goes | PASS: `vros notify` card shown for 5.0 s; the store's "generation 1 is current" card shown |
| An app notifies; the list keeps them | PASS: `shell: window 4 notified: Loaded: Slow page` (a page that took 4 s); `vros notifications` lists the three |
| `vros password` keeps a salted hash | PASS: `shell: password kept in /volume/etc/password (Argon2id, hashed in 339 ms)` |
| `Super+Escape` locks; a wrong password stays locked | PASS: `password checked in 268 ms: wrong`, `locked (0 typed, 1 wrong)`; the screen matches golden `m17-lock` exactly (no window, the card, the wait line) |
| The right password unlocks | PASS: `password checked in 315 ms: right` |
| A minute without a key locks | PASS: `vros lock after 1` -> locked 60 s later, unlocked again |
| Nothing typed at the lock is shown or reaches an app | PASS: no password in the serial log, no key line from an app while locked |
| With a password set, the machine starts locked | PASS (boot 2): `shell: a password is set: starting locked`; the first settled screen is the lock; wrong then right password |

Built: the clipboard (appproto COPY, PASTE, CLIPBOARD, REFUSED; one
value up to 1 MiB held by the shell); the clock (wall clock plus the
`utc_offset` setting, at the foot of the Lens spine and on the lock
card); notifications (appproto NOTIFY, card, rail mark, Lens list, the
last 50 kept, one a second per source); the lock (`vros-password`:
Argon2id 19 MiB, 2 passes, 3 host tests with the reference vector;
windows hidden plus a card on every output; wrong tries wait 1 s
doubling to 30 s; `lock_after_minutes`). Host tests: `vros-shell` 33,
`vros-command`, `vros-password`. New crates: `argon2` 0.6 with `blake2`,
`base64ct`, `ctutils`, `cmov` (DEPENDENCIES.md). Screens in
`build/m17-*.png`. Not done: keyboard layouts (dropped), time zones and
summer time (a fixed offset), `rtc = "local"` (H0).

### Friendlier apps and browser (docs/plans/apps-friendly.md)

Asked for by Andre on 2026-12-10 ("easier and more user friendly to reach
them and interact with them and even improve the browser"); pulls
preinstalled apps (R12) and mouse use forward from M18 and pictures,
forms and cookies from M25. No new service, no kernel change, no new
crate in `Cargo.lock`. Checked by the new `cargo xtask test --apps` (CI
group Apps) and by `--m16`, `--m17`, `--m6`, `--m11` as before.

| Check (`cargo xtask test --apps`, four boots, 20 checks) | Result (local TCG) |
|---|---|
| The store installs the system's own packages at its first start, without a command or a key press | PASS: `store: the system's own packages: + edit 1.1.0; + files 1.1.0; + tools 1.0.0; + view 1.1.0; + web 1.1.0`, generation 1; the five (10.1 MB) are read, checked and stored in 1.3 s |
| The shell offers them from the first start | PASS: `shell: apps from the store: edit files view web` |
| `web` runs with no install or approve command | PASS |
| A click follows the link under the pointer (virtio tablet) | PASS: `web: following link 1` |
| The wheel scrolls (the same click then meets the second link) | PASS with the virtio tablet and, in the second boot, with a USB tablet |
| A page's picture is fetched and shown, over the connection the page came on | PASS: `1 shown, 0 not`; 1 connection for 6 requests |
| A form is filled and sent; the answer comes as gzip; the cookie set earlier is sent back | PASS: title `Echo hello hidden sent cookie back` |
| Back shows the kept page; a link within the page goes to its place | PASS: `web: went to #end` |
| `vros remove view` takes a bundled app out, and it stays out after a restart | PASS: generation 2; second boot offers `edit files web` and installs nothing |
| A volume with older apps installed by hand (`--unsigned`, approved) gets the bundle | PASS: `store: the system's own packages: ~ edit 1.0.0 -> 1.1.0; ~ files 1.0.0 -> 1.1.0; = tools 1.0.0; ~ view 1.0.0 -> 1.1.0; ~ web 1.0.0 -> 1.1.0`, generation 2, no key press; `hello`, not one of the system's, stays `hello@1.0.0(unsigned)` |

Built:

- **Mouse in apps.** Wheel events through the input stack
  (`vros_input::USAGE_WHEEL`, `Record.delta`; virtio and USB HID);
  `appproto::POINTER = 8` from the shell to the window under the pointer
  (not while locked, nor under the Lens, Command or a drawer); `vros-app`
  gives apps `Input::Pointer` with double clicks, plus `Buttons`, `Field`,
  `help_card` and `scrollbar`.
- **Apps 1.1.0.** `view`, `files`, `edit` and `web` have a toolbar, take
  clicks and the wheel, and show their keys with F1. `edit` keeps its
  Vim-style keys and adds Ctrl+S, Ctrl+Z/Y, Ctrl+F, Ctrl+C/X/V, Ctrl+Q.
  Every key the M16 and M17 tests use does what it did (`--m16`: 20 of 20
  checks, 52 of 52 steps with the new apps).
- **Browser.** Address field (words search the web), start page with
  bookmarks, Back/Forward that keep the last pages, find on the page,
  tables, pictures (PNG, JPEG, GIF, loaded after the text), forms (GET
  and POST), cookies for the run, kept connections, gzip, downloads of
  what it cannot show. Loading runs in a thread.
- **Apps from the first start.** `cargo xtask run` writes the five
  packages into `system/bundled` on the volume (not the boot archive,
  which stays in memory); the store adopts them at its start as one new
  generation. By Andre's decision (2026-12-10) they have their
  permissions without the key press; every other package still needs it.
  Test images get no bundle, so the M14 to M17 tests see the generations
  they did.

Host tests (`cargo xtask lint`: clippy, dependency and `unsafe` gates,
all clean): `vros-shell` 34, `vros-editor` 13, `vros-html` 12, `vros-hid`
4 (the wheel among them).

Local runs (TCG, 2026-12-10): `--apps` 20 of 20, `--m16` 20 of 20,
`--m17` 22 of 22, `--m6` and `--m11` pass. CI was not run on this work
(Andre, 2026-12-10: skip CI, he tests by hand), so nothing here was
checked on KVM or on Windows.

Not checked: real sites and the search page (the test machine's guest
has no internet). Not done: scripts (R3), CSS
beyond hiding, cookies on disk, tabs, file uploads, a drop-down list for
`<select>` (it steps through its options), a relative mouse.

### Browser from scratch, stage B1: tree, CSS, layout (docs/plans/browser.md)

Asked for by Andre on 2026-12-10 ("Lets work on it fully from scratch",
"Even javascript fully developed not just a small interpreter"). B1 is
the first of nine stages: the page becomes a tree, pages' style sheets
are read and obeyed, and layout is done from the styled tree. No new
outside crate, no service, no kernel change. Three crates of VROS's own,
none with a dependency outside the repository:

| Crate | Lines | Holds |
|---|---|---|
| `vros-html` (grown) | +1,200 | the standard's tree builder (insertion modes, implied tags, formatting elements opened again, tables, foster parenting) over the tokenizer there was; a DOM arena; 342 named character references |
| `vros-css` (new) | 4,700 | tokens, values (lengths, colours, `calc()`, `var()`), selectors (compound, combinators, attribute tests, `:not`, `:is`, `:where`, `:nth-child` and the rest of the tree ones), style sheets with `@media`, `@supports`, `@import`, the cascade (origin, `!important`, specificity, order), inheritance, the browser's own sheet, the old presentational attributes |
| `vros-layout` (new) | 3,500 | a box tree (anonymous boxes, list marks, `::before`/`::after`), blocks with margins that join, lines with breaking, inline boxes, inline blocks, pictures and controls in lines, tables with columns sized by their content, and a list of things to paint |

`web` 1.1.0 fetches a page's linked style sheets and their `@import`s
(24 sheets, 2 MiB each at most), styles and lays the page out with its
window's fonts, and paints the list. Under a dark theme a page stands on
the theme's ground only if it says it is content with either
(`color-scheme`); else it is black on white as its author saw it, and
its form controls are drawn light.

| Check (`cargo xtask test --browser`, one boot, 14 checks) | Result (local TCG) |
|---|---|
| Ten pages, served by the host, each match a golden screen (`tests/golden/b1-*.png`; the toolbar and status rows are live and blanked) | PASS, exact matches: an article, documentation with code, a data table with joined cells, an encyclopedia page with an info box, a link list built of tables, a form, nested lists, a type specimen, a box-model page, a dark page |
| A linked style sheet is fetched and read | PASS: `web: 1 style sheets, 17 rules, read in 66 ms` |
| `@import` inside it is fetched and comes first | PASS: `web: 3 style sheets, 17 rules` |
| Every page is styled and laid out | PASS: the slowest took 67 ms (styles and layout together, under TCG) |

The ten pages are in `tests/pages/`. They were written for this test in
the manner of the kinds of page named above; they are not copies of real
sites (those cannot be put in the repository, and the test machine's
guest has no internet). So "matches golden" says the engine draws these
pages the same every time and that I looked at each screen and found it
right; it does not say real sites look right. That needs Andre's machine.

Host tests: `vros-html` 15, `vros-css` 11, `vros-layout` 21 (with a font
in which every letter is half its size wide, so places can be checked to
the pixel). `cargo xtask fuzz html` now also styles and lays out what it
parses; it found two inputs that took over 5 s (a selector such as `ol ul
ul` tried on a page a thousand lists deep took time cubed in the depth;
unclosed `<b>` and `<i>` were opened again in every later paragraph, one
deeper each time) and both are fixed, the second with the standard's
rule of three alike plus a limit of 24 of our own. After that 63,841
inputs in 120 s found nothing.

Local runs on the merged code (TCG, 2026-12-10, main 5be3705 merged
in): `--browser` 14 of 14, `--apps` 20 of 20 (its wheel step went from
two notches to six: a heading is now its real size, so the first link is
taller), `--m16` 20 of 20 (52 of 52 steps), `--m17` 22 of 22, `cargo
xtask lint` clean (clippy, the dependency and `unsafe` gates, host
tests). CI was not run (Andre, 2026-12-10: he tests by hand), so nothing
here was checked on KVM or on Windows, and the golden screens were made
under TCG on Linux only. Real sites were not tried: the test machine's
guest has no internet.

What B1 does not do, and what a page gets instead (B3 does these
properly):

- Floats stand in the line like inline blocks (a right float at the
  line's right end); text does not run round them.
- Absolutely and fixed positioned boxes stay in the flow where they are
  written; boxes parked far off the page are left out.
- A flex row is a line of inline blocks, a flex column a stack, a grid a
  stack.
- Nothing is clipped or scrolls inside the page; `pre` lines that are
  too long wrap; a picture is never wider than its place.
- No italic face (the system has none yet), no `letter-spacing`, no
  web fonts; borders are solid; a rounded border is drawn only when all
  four sides are alike and the box has a ground of its own.
- `:hover` changes nothing but the link line; no transitions, no
  animations.
- No scripts yet (stages J1 to J3).

### Browser from scratch, stage B2: our own decoders and crypto

Plan docs/plans/browser.md. Two parts: the crypto under HTTPS, and the
decoders for pictures and packed answers. With both, `cargo tree -p web`
names no decoder and no crypto crate.

**Crypto.** `vros-tls` builds no outside crate any more.

| Part (`shared/tls`) | Checked by (host tests, 14 in all) |
|---|---|
| SHA-256, SHA-384, SHA-512 (`sha2.rs`) in place of the `sha2` crate | FIPS 180-4's examples; every length from 0 to 300 bytes in three parts, against Python's `hashlib` |
| X25519 (`x25519.rs`) in place of `curve25519-dalek` | RFC 7748 §5.2 (both vectors, one round and a thousand of the loop) and §6.1; small-order points give zero, which the client refuses |
| AES-128, AES-256 and AES-GCM (`aes.rs`), new | each step against a plain byte-by-byte version; FIPS 197 C.1 and C.3; the GCM specification's cases 1, 2, 4 and 16; 400 messages of every length to 199 against the Python `cryptography` package; a changed bit anywhere is refused |
| Cipher suites `TLS_AES_128_GCM_SHA256` and `TLS_AES_256_GCM_SHA384` beside ChaCha20-Poly1305 (offered after it) | a whole connection under each against the test server |

No secret decides a branch or a table index in any of the three: the
X25519 ladder swaps with a mask, and AES is done on bit planes (four
blocks at a time, the S-box as an inverse in GF(2^8) worked out with
AND and XOR) instead of a table. That AES is several times slower than
the processor's own instructions would be; using those needs `unsafe`
and is left for a later stage, so ChaCha20 stays the client's first
choice.

Against real OpenSSL (`cargo xtask test --m16`, 21 checks, local TCG):
from the host `vros-tls` reads a page under each of the three suites
(`TLS_CHACHA20_POLY1305_SHA256: 169 bytes; TLS_AES_128_GCM_SHA256: 169
bytes; TLS_AES_256_GCM_SHA384: 169 bytes`); inside VROS `web` loads a
page from a server that speaks only AES-256-GCM (`web: 10.0.2.2 speaks
TLS_AES_256_GCM_SHA384`), which was refused before. `cargo xtask lint`
is clean, and it now also runs clippy and the host tests of `vros-css`
and `vros-layout`, which its lists lacked. Not run for this part:
`--apps`, `--m17` (neither uses TLS). CI not run.

**Decoders.** A new crate, `vros-codec` (`shared/codec`, `no_std`,
`forbid(unsafe_code)`, no dependency): about 2,100 lines, and 830 of
tests. `view`, `files` and `web` read PNG and JPEG through it
(`vros-app`'s `picture.rs`), and `web` undoes `gzip` answers with it;
`png`, `zune-jpeg` and `miniz_oxide` are gone from the apps. They stay
in two places: as `vros-codec`'s test partners (dev-dependencies, built
into no program), and in `vros-theme` for `vros theme install`, which
this stage did not touch.

| Part (`shared/codec`) | What it reads | Checked by (host tests, 13 in all) |
|---|---|---|
| `inflate.rs` | deflate (stored, fixed and dynamic blocks), the zlib and gzip wrappers with Adler-32 and CRC-32, all at once up to a limit or a piece at a time | seven inputs (empty, text, noise, long runs, a mix) packed by `miniz_oxide` at each of its eleven levels come back the same, also read in pieces of changing size; gzip, gzip with a file name, zlib and fixed-codes-only streams from Python's zlib; a megabyte of zeros in a kilobyte is stopped at the limit; a gzip file cut at every length, with a wrong CRC or length, and 12,000 streams with changed bytes: an error, never a panic |
| `png.rs` | all five colour types at every bit depth they allow, palettes, `tRNS` (a see-through colour, or alphas for a palette), the five row filters, interlaced or not; 16-bit samples keep their high byte | 468 pictures the test writes (52 kinds, nine sizes from 1 by 1 to 70 by 70, random samples, every filter, the data in one to four parts) and nine files from Pillow and ImageMagick: **every pixel equal to the `png` crate's**; two of 900 by 700; a file cut at every length; a changed bit in any part caught by its CRC; 3,000 damaged pictures with the CRCs made right again: an error or a picture, never a panic |
| `jpeg.rs` | baseline, extended and progressive; grey, YCbCr, RGB, CMYK and YCCK; any sampling factors; restart markers; the turn a camera notes in Exif | 36 files from Pillow (libjpeg-turbo 3.2) and ImageMagick: **the same pixels as libjpeg-turbo, bit for bit** (the CRC-32 of each file's pixels as Pillow reads them is in the test); against `zune-jpeg` on 27 of them the largest difference in a colour value is 14 and the mean at most 0.38 (the two smooth halved colour differently; one file with colour two samples wide is left out, and one with sampling 3x1 `zune-jpeg` does not read); the eight Exif turns; a file cut at every length gives the part that was read; a restart marker picks the picture up after lost data; 10,800 files with changed bytes: an error or a picture of the size the header gives, never a panic |

Not read, and refused with a reason: JPEG with arithmetic coding,
lossless and 12-bit JPEG, zlib data that needs a dictionary. Not done:
colour correction from `gAMA` or colour profiles (the old decoders did
none either), animated PNG (the still picture is shown), a faster
inverse transform (it is the accurate integer one, a row at a time).

Beyond the plan's table, since the pieces were at hand: a photo is shown
the way up its camera noted (the old decoder showed it as stored), and
`web` now also asks for and undoes `Content-Encoding: deflate` (zlib
data, or bare deflate as some servers send it). gzip's CRC-32, which
`web` used to skip, is checked.

`cargo xtask fuzz codec` is new: the test files with bytes changed (a
PNG's CRCs made right again so the change reaches the decoder), read as
a picture, as gzip, zlib and bare deflate, and in pieces against all at
once. 60 s: 178,593 inputs, 85,953 of them past the first check, nothing
found.

Speed on the host (release build, one core; `cargo test --release -p
vros-codec -- --ignored speed --nocapture`). The old decoders use the
processor's vector instructions through `unsafe`; ours are plain safe
Rust, so they are slower, most on baseline JPEG:

| Input | Ours | The old decoder |
|---|---|---|
| JPEG 240 by 180, baseline 4:2:0 | 0.62 to 0.86 ms | `zune-jpeg` 0.26 to 0.35 ms |
| JPEG 240 by 180, progressive | 0.96 to 1.0 ms | 0.74 to 1.0 ms |
| PNG 1200 by 900 RGBA | 9.8 ms | `png` 5.1 ms |
| inflate, text / a mix | 1.6 / 3.2 GB/s | `miniz_oxide` 3.1 / 3.6 GB/s |

Inside VROS (local, TCG; CI not run, nothing on KVM or Windows):

| Check | Result |
|---|---|
| `cargo xtask test --browser`, with a new eleventh page that shows 19 pictures from `shared/codec/tests/data` (JPEG: baseline, progressive, full colour, grey, colour at half height and at a quarter width, YCCK, turned by Exif; PNG: colour, interlaced, palette, 16-bit grey, one bit, three kinds of see-through on two grounds) | PASS, 15 of 15: `web: pictures of .../11-pictures.html: 19 shown, 0 not`; the screen is golden `b1-11-pictures` (looked at: every picture right, alpha blended onto its ground); the ten earlier pages still match their golden screens exactly, two of them with PNG pictures |
| `cargo xtask test --apps` | PASS, 20 of 20: the form page's PNG over the kept connection, the `gzip` answer (now with its CRC checked) |
| `cargo xtask test --m16` | PASS, 21 of 21: `view` opens `pic.png` from the stick, the three TLS suites |
| `cargo xtask test --m17` | PASS, 22 of 22 |
| `cargo xtask test --m18` | PASS, 17 of 17: every app starts by name and closes |
| `cargo xtask fuzz codec --seconds 240` | 731,022 inputs, 344,403 past the first check, nothing found |
| `cargo xtask lint` | clean; it now also runs clippy and the host tests of `vros-codec` |

Browser, apps and M16 were run again on the final code; M17 and M18
ran before the last changes to the decoders' inner loops (neither shows
a picture). Not tried: a JPEG or PNG from a real site (the guest has no internet here),
`view` with a JPEG file (it shares `web`'s decoder call), `deflate`
answers in QEMU (host test only, through the inflate tests).

#### After B2: the network code is a crate of its own (`vros-fetch`)

`web`'s HTTP and HTTPS client moved to `ui/fetch` (`vros-fetch`, a std
crate) so the video player (`docs/plans/media.md`) can read from the
network the same way: `Net::new(who)`, `fetch(url, form, picture, max)`
and the new `fetch_range(url, first, last, max)`, which asks for a part
of a file (`Range: bytes=a-b`) and says in `Got::range` which bytes came
back (set only when the server answered 206). The trusted roots
(`roots.bin`) and the reading of `certs/` moved with it. `web` keeps
only the page counter beside it.

| Check | Result |
|---|---|
| `cargo test -p vros-fetch` (new, on the host against a server on 127.0.0.1) | PASS, 5 tests: redirects, cookies and a POST answered by 303 on one kept connection; gzip, zlib and bare deflate answers, one too large, one in an unknown packing; byte ranges, also through a redirect and from a server that ignores `Range`; HTTPS refused outside VROS (the random numbers come from the kernel); base64 |
| `cargo xtask test --m16` | PASS, 21 of 21, HTTPS under all three suites through the moved code |
| `cargo xtask test --apps` | PASS, 20 of 20 |
| `cargo xtask test --browser` | PASS, 15 of 15 |
| `cargo xtask lint` | clean; it now also runs clippy and the host tests of `vros-fetch` |

Local, TCG. Not tried: a range request inside VROS (no program asks for
one yet), HTTPS on the host.

#### The browser as a normal desktop program (2026-12-10)

Andre: "Lets switch towards the browser and lets test it locally". `web`
now also builds for Windows, Linux and macOS and opens a normal window:
`cargo run --release -p web -- https://example.com`
(docs/DEV_SETUP.md, "The browser as a normal program"). It is the same
program; three things learned what a desktop is:

- `vros-app` has two back ends behind one `Window`: `vros.rs` (the
  shell's window, as before) and `host.rs` (a `winit` window shown with
  `softbuffer`; keys as HID usages, mouse, wheel, double click, resize,
  scale; the two fonts built in; the clipboard through the desktop's own
  programs). `winit` and `softbuffer` are dependencies for
  `cfg(not(target_os = "vros"))` only; lint checks that no package app
  has them when built for VROS.
- `vros-fetch` does HTTPS outside VROS (`place.rs`): random numbers
  from `/dev/urandom` and from the keys std draws from the system's
  generator for `RandomState`, through SHA-512 (no dependency, no
  `unsafe`); `HTTPS_PROXY` and `NO_PROXY`; the browser's folder for
  `certs/`.
- `web` keeps bookmarks and the search setting in that folder, saves to
  the user's Downloads, and reads Windows paths (`D:\pages\a.html`).

| Check | Result |
|---|---|
| Runs on Linux (X11, a virtual display, driven with xdotool) | The window opens at 1200x820; wheel, `F1`, a click in the address, a typed address and Enter, resize to 800x600 (laid out again at 790 wide), copy (`y`) and paste (`Ctrl+V`, through `xclip`) all work; page 11's 18 pictures show; `tests/pages` look as they do inside VROS |
| A real HTTPS site from the desktop build | `https://github.com/NsUnKnowNZ/vros` loaded (246,894 bytes, 152 links) through this machine's proxy, whose certificate was put in `certs/`. Its style sheets are on a host this machine may not reach, so the page showed unstyled. No other real site could be tried here |
| `cargo check --target x86_64-pc-windows-msvc -p web`, and `aarch64-apple-darwin` | Both pass (types only: nothing was linked or run for Windows or macOS here) |
| `cargo test -p vros-fetch` | PASS, 7 tests (new: random numbers come and differ; proxy settings and `NO_PROXY` rules; a CONNECT tunnel through a made-up proxy, and its refusal) |
| `cargo xtask test --browser` (inside VROS, the moved window code) | PASS, 15 of 15, every golden screen an exact match |
| `cargo xtask test --apps` | PASS, 20 of 20 |
| `cargo xtask test --m16` (HTTPS inside VROS through the changed connection code) | PASS, 21 of 21 |
| `cargo xtask lint` | clean; clippy now also checks `vros-fetch`, `vros-app` and `web` as desktop programs |
| On Andre's Windows PC (d848fee, 2026-12-10): `cargo build --release -p web`, then `web.exe` started twice and stopped after 20 and 30 s | Built in 26 s. `https://example.com` loaded (TLS_CHACHA20_POLY1305_SHA256). `https://en.wikipedia.org/wiki/Rust_(programming_language)` loaded: 1,084,804 bytes, 19 style sheets with 1,419 rules read in 84 ms, 8,786 things laid out (styles 108 ms, layout 47 ms), 23 of 29 pictures shown. Only the printed lines were read: nobody looked at the window in that run |

Local but for the last row. Not tried: macOS, the Windows clipboard
programs (both exist on that PC), a screen scale other than 1, Wayland.
To look at: which six Wikipedia pictures did not come (likely SVG or
WebP, which are stage B3), and example.com reporting no link. Known: on
Windows the page is drawn again only when a resize drag ends; a
password in `HTTPS_PROXY` is sent as Basic to the proxy; `edit`,
`files` and `view` still build for VROS only (they call
`std::os::vros` themselves).

### Video and sound, stage V1: the VP9 decoder (docs/plans/media.md)

`shared/vp9` (`vros-vp9`): a VP9 decoder written from the format's
specification (version 0.6), for profile 0, the 8-bit 4:2:0 video sites
send to ordinary screens. 6,100 lines, of which 1,560 are the format's
tables taken from the specification's text; `no_std` with `alloc`,
`forbid(unsafe_code)`, no outside crate, no line read from another
decoder. It needs nothing from VROS, so it builds for Windows, Linux and
macOS as it is. It has the whole format: key, inter and intra-only
frames, hidden frames and superframes, showing an existing frame,
prediction from two frames, from frames of another size (scaled), all
four interpolation filters, all transform sizes and kinds with the
lossless one, segments with every feature, tiles in columns and rows,
the loop filter, learning of probabilities between frames, error
resilience.

Compared with the reference decoder, libvpx 1.14 through FFmpeg 6.1.1
(`cargo xtask media-check`; every sample of every shown picture must be
equal):

| What | Result |
|---|---|
| 22 clips kept in `shared/vp9/tests/data` (16 from the reference encoder at different settings, from 10x6 to 1280x720; 6 made-up streams), 661 pictures | PASS: all equal. The crate's tests hold to their checksums without FFmpeg and check that the clips together use every part of the format the decoder tells apart (32 of 32) |
| 45 more clips from the reference encoder while writing it (one and two passes, speeds 0 to 8, lossless, quantisers 0 to 63, 2x2 to 1920x1080, 1 to 4 tile columns, alt-ref layers) | all equal; not kept (too large) |
| Made-up streams from the crate's own stream writer, which reach what the reference encoder never uses (tile rows, scaled references, intra-only frames, segment features, bilinear filter, size changes): `media-check --made 1 800`, 60 frames each | PASS: 800 of 800 equal. Another 1,560 streams of 60 and 80 frames with earlier versions of the writer: all equal |
| Damaged input: `cargo xtask fuzz vp9`, 60 s, 5,061 changed clips (3,259 decoded past the first frame), with overflow checks on | nothing found; the crate's own test changes and cuts every clip as well |
| `cargo test -p vros-vp9 --features generate` (5 tests) and clippy with warnings as errors | pass; both are part of `cargo xtask lint` |

The first run of the finished decoder already matched on every clip, so
no error of the specification's text had to be worked around beyond the
two noted in the code (which probabilities a key frame's partitions use,
and how often the end-of-block check is counted).

First speed, before any tuning: one core of the cloud machine (Xeon at
2.3 GHz), release build, noisy test pattern at bit rates like a video
site's, 90 frames, decoding only.

| Size | vros-vp9 | libvpx, one thread |
|---|---|---|
| 640x360, 0.7 Mbit/s | 104 pictures a second | 820 |
| 854x480, 1.2 Mbit/s | 51 | 630 |
| 1280x720, 2.5 Mbit/s | 30 | 310 |
| 1920x1080, 4.5 Mbit/s | 12 | 150 |

So today 720p plays at its own speed on one such core and 1080p does
not. The decoder is written to be read against the specification,
sample by sample; libvpx is hand-written vector code and about ten times
faster. Stage V5 is the speed work (tiles and the loop filter on several
cores, the transforms and filters in vector form), with these clips as
the guard that no picture changes.

Not tried: any real site's video (nothing here has fetched one),
profiles 1 to 3 (10 and 12 bits, 4:4:4; refused with a message).

### Video and sound, stage V1: the WebM reader (docs/plans/media.md)

`shared/media` (`vros-media`), module `webm`: a reader for WebM, the
file format sites send VP9 and Opus in, written from the format's
documents (RFC 8794, RFC 9559, the WebM guidelines). 1,200 lines and
880 of tests; `no_std` with `alloc`, `forbid(unsafe_code)`, no outside
crate, nothing from VROS. It is fed, not asked: the file's bytes are
pushed in pieces of any size and the reader gives the tracks (codec,
picture size and colours, sound rate and channels, Opus's start-up
delay), then each packet (track, time, duration, key or not, padding to
drop, data) and the list of places to jump to. That is the shape a
page's `SourceBuffer` needs: a file's start, then clusters from anywhere
in it, another file's start when the page changes quality, a cluster
given up half way (`reset`). A file on disk or over range requests is
read the same way (`jump` to a place the list names). Clusters and files
that do not say their sizes (live streams) are read; frames laced
together in one block come apart; what it does not read is passed over
without being held, so memory stays at one frame.

Compared with FFmpeg 6.1.1's own reader and decoder (`cargo xtask
media-check`; every packet's track, time, size, key flag and contents
from `ffprobe`, and every sample of the video's pictures after
`vros-vp9` decoded what `vros-media` read):

| What | Result |
|---|---|
| 4 files kept in `shared/media/tests/data` (VP9 with Opus; the same written as a live stream; video only in the layout a video site serves; Opus only), 393 packets, 90 pictures | PASS: all equal. The crate's tests hold to their checksums without FFmpeg |
| 6 larger files while writing it (40 s of 320x240 with stereo Opus; 1280x720; VP8 with Vorbis; Matroska with 4 kB clusters; a live stream at 29.97 pictures a second; hidden frames in the site layout) | all equal; not kept (up to 1.7 MB) |
| Every kept file pushed a byte at a time, in pieces of 2, 3, 7, 100, 4096 and of random sizes | the same events as pushed whole |
| Every place to jump to, in every kept file with a list: jump, push from there | the track's key frame of exactly that time is there |
| Files built element by element: three kinds of lacing and laces that do not fit, block groups (reference, duration, padding), sizes not known in 1 to 8 bytes, a second file's start mid-stream, another time scale, 300 kB parts passed over by a reader allowed 1 kB, a dozen kinds of wrong file refused each with its reason | pass |
| Damaged input: `cargo xtask fuzz webm`, 60 s, 1,604,229 changed files in pieces of changing size | nothing found; the crate's own test damages every kept file 400 ways as well |
| `cargo test -p vros-media` (15 tests) and clippy with warnings as errors | pass; both are part of `cargo xtask lint` |

Not in it: MP4 (stage V6), subtitles, encrypted tracks (named as such
and left alone), Matroska features WebM forbids (compressed tracks,
several segments linked together). Not tried: a real site's file.

### Milestone 18: friendly and tested

Plan docs/plans/M18.md, branch `m18-friendly`. Every step is built and
on main. CI was not waited for (Andre, 2026-12-10: he tests by hand);
the results below are local, under TCG.

| Check (`cargo xtask test --m18`, two boots) | Result (local TCG) |
|---|---|
| A fresh volume's first start shows the welcome lines in Command | PASS: `shell: first start: the welcome lines are shown` |
| Holding `Super` shows every key and leaves the welcome up | PASS: golden `m18-keys` (the keys card; the rest of the screen is live and blanked) matches exactly |
| A letter puts the welcome away for good and searches | PASS: `open "lo", settings ["lock after"], actions ["lock", "password"]`; `welcomed = true` kept |
| `vros welcome` shows the lines again | PASS |
| The action "keys" shows the peek; the next key puts it away | PASS |
| `vros task limit 2 --processes 1` answers the counts beside the limit | PASS: `memory 0 KiB · handles 0 · threads 0 · processes 0 of 1` |
| A second `term` in task 2 does not start; the notice names the limit and its command | PASS: `task 2 refused: its limit of processes is 1. More: vros task limit 2 --processes 2` |
| `vros proc limit task2/term --memory 64M` answers the app's counts | PASS: `memory 4.0 MiB of 64.0 MiB · handles 13 · threads 1 · processes 1` |
| `vros notifications` keeps the refusal | PASS |
| The second start on the same volume shows no welcome | PASS |
| `vros display 0 mode 1280x720@30` sets the size and the rate | PASS: `output 0: 1280x720 at 30 Hz`; the display's line `1280x720 at scale 1.000, 30.000 Hz` |
| `vros display` says the mode in use and lists every size with its rates | PASS: eight sizes from 1920x1080 down, each `at 144, 120, 60, 30 Hz` |
| The kept mode is set again at the second start | PASS: `vros display 0 mode 1280x720@30` runs from `settings.toml` |
| On a new volume every app starts by its name typed into Command (third boot) | PASS: term, settings, monitor, edit, files, view, web |
| `Ctrl+Q` closes each everyday app and `Super+W` each tool | PASS: all seven end with code 0 |

Built: `cargo xtask fuzz` (targets html, tls, fat, vrfs, pkg; found and
fixed a URL host with a colon; about 1.9 million inputs over nine seeds
found nothing further); one key table used by key matching and by the
keys card in the peek, `Super+Enter` for a terminal; Command finds apps,
actions with their keys, settings by name, tasks and the home folder's
files; the welcome lines and `vros welcome`; limits of memory, handles,
threads and processes by command and in the Lens; the kernel's list of
what limits refused (`topic::REFUSALS`) and the shell's notice for each.
Host tests: `vros-shell` 39, `vros-command`, `vros-abi` 18, `vros-tls`
10. Also run locally on this code: `--m7`, `--apps` and the base test
(see the merge note in the thread for their results).

Resolution and refresh rate (plan §11, asked for on 2026-12-10): each
output offers up to eight sizes at 144, 120, 60 and 30 Hz; the mode is a
row in the settings list, found as "resolution" or "refresh rate", picked
from a list (sizes, then rates) and kept in `settings.toml`; `cargo xtask
run --size WxH`. Host tests: `vros-shell` 40. Run locally on this code
besides `--m18`: `--m12` (two outputs, hot-plug), `--m13` (the two
settings goldens re-blessed for the new row) and `--default` (2560x1440),
all passed. In QEMU the rate is how often VROS composes; whether 144 Hz
is reached depends on the machine (`vros display` shows frame times and
missed frames). Not checked by a test: the QEMU window following a size
set in VROS, and a resize by hand (no headless run has a window).

Random use (plan §8, `cargo xtask test --random`): one boot, bursts of
keys, clicks and harmless `vros` lines from a seed in two halves, then
the checks. Local results under TCG:

| Check | Seed 7, 2 minutes | Seed 11, 4 minutes |
|---|---|---|
| The run ends when asked, every known state reached | PASS: 84 bursts, 826 key presses, 24 known states, 7.3 min in all | PASS: 167 bursts, 1,517 key presses, 46 known states, 9.1 min |
| No fault, panic or restart | PASS | PASS |
| Every service and driver there at the end, same pid | PASS: 17 processes | PASS: 17 processes |
| Every refusal says why | PASS: 4 refusals | PASS: 3 refusals |
| Memory with everything closed: after half 2 within 2 MiB of after half 1 | PASS: 86,764 and 86,900 KiB | PASS: 89,100 and 89,308 KiB |
| No key lost | PASS: 826 of 826 | PASS: 1,517 of 1,517 |

What the first runs found: a window app named in a terminal (`edit`) was
run without a window and refused with "no display connection" (fixed:
`vros exec` of an app with a window opens it; host test); memory with
everything closed differs by megabytes with the display mode, scale and
theme left set, so the test puts them back before it measures. The
growth that remains between the halves is the supervisor's log rings
filling (128 to 256 KiB; they are bounded). Before the first burst the
system used 84.5 MiB; after the first use of the apps about 2.3 to 4.6
MiB more stays for good (fonts, the store's index).

The apps' keys (step 7): `cargo xtask lint` reads each everyday app's
`F1` table and passes: every app has `F1` and `Ctrl+Q`, and a chord means
the same in every app that lists it. It found three rows, changed in
`edit` and `web` (no `F1` row; "Escape"; "quit" for "close").

Against the exit criterion: the keys card matches its golden image, a
new image reaches every app by name, and the key check passes. "30
minutes of random use on KVM" has not been run: the runs above are 2 and
4 minutes under TCG; CI runs 4 minutes on KVM on every push and two
hours each week, and nobody has read a result of those yet.

Not done: the M12 scale-change timing is measured, not cut (plan §10:
nearly all of the shell's time in a re-layout is the windows' frames,
each a window-sized surface made and filled anew; the three CI runs of
2026-12-10 passed the check, most before failed it; the cut needs frames
that are not window-sized, planned with M19's speed work); services' own limits that are not account
limits (display memory per client). Not random yet: the Lens latched,
the monitor, passwords (left out on purpose, plan §8).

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

### Where the OS work stopped (2026-12-10)

On 2026-12-10 15:41 UTC Andre moved the project's focus from the OS to
the browser. No further OS milestone starts until he asks. The state
left behind:

- **main** holds Milestones 1 to 18 as verified above, plus one fix made
  after M18: Super+Enter puts Command away when the terminal opens
  (`d854c09`; 42 shell host tests, lint, and `cargo xtask test --m18`
  17 of 17 on the second of two runs).
- **Milestone 19 (trust and speed) is parked on branch `m19`**; none of
  it is on main. Its design (encrypted home, crash-proof services,
  decisions T1-T7) was approved by Andre on 2026-12-10 14:45 UTC. Built
  on the branch: the direct call path in the scheduler and the
  `channel_orphans` kernel call, neither measured on KVM and neither
  ready for main. `docs/plans/M19.md` on that branch has the table of
  what is written, what passed and what did not.
- **Not run:** the M18 exit criterion's 30 minutes of random use on KVM
  (local runs were 2 to 4 minutes under TCG), the 3 hour soak, and
  anything on real hardware.
- **Open observation:** one of three `cargo xtask test --m18` runs on
  main stalled in its first boot (after a terminal opened from Command
  and Escape, a Super+Space sent 1.5 s later produced no settled line
  and no fault line). The other two runs passed. Not explained; it may
  be the test harness losing a key or the shell not answering.

## Planned, not yet done

Deliberate simplifications still in place, each scheduled in the roadmap:

- **User executables** are static non-PIE at 0x400000; static PIE with ASLR
  (ARCHITECTURE.md §4.2) comes with M2/M3.
- **Mappings** are removed or re-protected only whole (`vm_unmap` and
  `vm_protect` on part of a mapping are refused); splitting comes when a
  user needs it.
- **ACPI**: only the MADT, MCFG and DMAR are read.
- **Exited processes** leave the process table when the last handle to
  them is closed (their parent reaped them); there is no other reaping.
- **Devices** (M4): PCI segment 0 and one VT-d unit only; no "unprotected
  DMA" mode for machines without an IOMMU (bus mastering is refused
  there); a DMA buffer stays mapped in its domain until the domain goes
  (a closed block connection's 1 MiB data area is freed when its driver
  ends); one request queue per block device; keyboards and an absolute
  pointer (the virtio tablet) only, no relative mouse;
  drivers match by vendor and device ID, not by class.
- **`account_move`** moves a process's threads, handle and process counts;
  memory objects stay charged to the account that created them.
- **A fault** in a thread ends that thread only (there is no user-level
  exception handling yet); the process ends when its last thread does.
- **IPC round trip** was 2.5–3.3 µs on KVM at M2 and has grown to
  3.7–4.1 µs by M7 (AMD EPYC 7763, Xeon 6975P-C); 2.9-3.0 µs at M8 on an
  AMD EPYC 9V45 host; against the 2 µs target
  (ARCHITECTURE.md §12). One run on a Xeon Platinum 8573C host measured
  5.1–5.2 µs, over the 5 µs ceiling, and passed on re-run. PCIDs and a
  direct call path are the next steps if the target is to be met.
- **Idle and footprint measurements** use a test image whose `init` sleeps;
  the "desktop idle" condition of ARCHITECTURE.md §12 needs the desktop
  (Phase 2).
- **Display** (M5): virtio-gpu 2D only, one output, no cursor, no
  wallpaper; surfaces' memory is charged to `display`'s account, not the
  client's; the shell has no input yet (keyboard focus and the Command
  surface's search come with the input service); output changes (size,
  scale) need a restart.
- **Transparency tools** (M7): turning a service off lasts until reboot
  unless there is a root volume (M8 saves it there); the Lens's `i`
  opens `monitor` without selecting the item; `display` bills a frame to
  a client only when that client alone made it.
- **Storage** (M8): no per-account disk I/O counts and no data cache
  charged to clients (`fs` does not know the caller's account); VRFS
  times count from boot (the wall clock of M16 is not used by `fs` yet); programs cannot run from the
  volume; FAT media are looked for only when `fs` starts; one shared home
  directory.
- **Networking** (M9): IPv4 only (no IPv6), one network card, no TCP
  keepalive or linger, no firewall rules beyond the capability; the
  stack's own CPU time is billed to a client only while it owns every
  open socket; at most 60 KiB per socket request.
- **Audio** (M10): one format (48 kHz, 16-bit, stereo), no resampling;
  Intel HDA through the immediate command registers only, one output
  stream, QEMU's `intel-hda` device ID only; apps started by the shell get
  no audio connection yet; `audio`'s mixing time is not billed to the
  streams' owners.
- **USB** (M11): `qemu-xhci` only; no isochronous endpoints, USB 3 hubs,
  split transactions or second configurations; class drivers' DMA
  buffers stay pinned until `usb-xhci` ends; only FAT media are mounted
  under `media/`; `vros copy` copies one file and blocks the shell while
  it runs.
- **Displays** (M12): virtio-gpu 2D only; outputs side by side left to
  right (no arrangement setting); modes from the EDID base block only; a
  scale change makes new window-frame surfaces (about 10 ms of shell work
  at 2560×1440 on KVM); the refresh rate is the display service's own
  vblank (virtio-gpu has no scan-out timing).
- Kernel panic messages carry no file/line (`-Zlocation-detail=none` keeps
  images identical across build machines).
