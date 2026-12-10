# VROS Architecture

Status: **proposal, awaiting approval** (2026-12-08). Nothing here is implemented yet.
What is verified working will be tracked separately in `docs/PROGRESS.md`.

VROS is a new x86_64 operating system written entirely in Rust, from the UEFI
bootloader up. It does not derive from or emulate Linux, BSD, Windows or any
other OS, and has no compatibility layer for their binaries or syscalls. Its
reason to exist: **nothing runs unless the user chose it, every process is
visible and controllable, and the system explains itself**, while still feeling
modern and smooth.

This document covers:

1. [Design principles](#1-design-principles)
2. [Kernel architecture: evaluation and recommendation](#2-kernel-architecture-evaluation-and-recommendation)
3. [How unsafe code is contained](#3-how-unsafe-code-is-contained)
4. [Memory management](#4-memory-management)
5. [Scheduler](#5-scheduler)
6. [Native system interface: objects, capabilities, syscalls, IPC](#6-native-system-interface)
7. [Attribution, accounting and limits](#7-attribution-accounting-and-limits)
8. [Driver model](#8-driver-model)
9. [Rust targets and the std port](#9-rust-targets-and-the-std-port)
10. [Userland component map](#10-userland-component-map)
11. [Boot sequence](#11-boot-sequence)
12. [Footprint and performance targets](#12-footprint-and-performance-targets)
13. [Prior art and licensing](#13-prior-art-and-licensing)
14. [Ranked risk list](#14-ranked-risk-list)
15. [Open decisions for Andre](#15-open-decisions-for-andre)

---

## 1. Design principles

These are the tie-breakers when two designs both work.

1. **One mechanism for everything that runs.** Drivers, services, the
   compositor and apps are all processes, in one process table, under one
   accounting and limit mechanism. There are no hidden kernel threads doing
   unattributed work.
2. **No ambient authority.** A process can only touch what it holds a
   capability (handle) to. Nothing is reachable by name from the kernel. This
   is what makes "who can do what" inspectable.
3. **Attribution is stamped by the kernel, not claimed by the process.** Who
   started a process, under which account, and on whose behalf a server is
   working are recorded by the kernel where it can, and marked as "claimed"
   where it cannot.
4. **Measured, not assumed.** Every resource number the UI shows says where it
   came from (kernel-measured or service-reported). Every target in this
   document has a test that measures it.
5. **Unsafe is a small, named, audited place.** Everything else is
   `#![forbid(unsafe_code)]`.
6. **Build only what the current milestone needs.** Sections below describe the
   end state so the pieces fit; the roadmap decides when each piece is built.

---

## 2. Kernel architecture: evaluation and recommendation

### 2.1 The three candidates

| | Monolithic | Microkernel | Framekernel |
|---|---|---|---|
| Where drivers, FS, net stack run | Kernel, shared address space | Separate user processes | Kernel address space, but in safe Rust over a small unsafe core |
| Where `unsafe` lives | Anywhere in the kernel | Anywhere in the (small) kernel, plus drivers | Only the core framework (Asterinas: ~10.6k linked LoC of a 75k LoC kernel, 14%) |
| Fault containment | None: one bad driver takes down the system | Strong: a driver crash is a process crash; it can be restarted | Memory-safety bugs contained by the type system, but a **panic, deadlock or infinite loop** in a safe driver still stops the kernel |
| Performance | Best: function calls, no copies | IPC and context switches on every device interaction; needs careful shared-memory design to be competitive | Monolithic-class (Asterinas reports LMbench within ~8% of Linux on one core) |
| Fit with "every process visible and controllable" | Poor: kernel work is opaque, kernel threads aren't real processes, nothing can be limited or restarted | **Excellent**: the network driver *is* a process with CPU, memory and a stop/restart button, just like an app | Medium: kernel services need a separate, bolted-on accounting story |
| Time to first useful system | Shortest | Longest (IPC, device manager, restart logic needed early) | Short |

### 2.2 What matters for VROS

VROS's defining requirement is that the user can see and control *everything*
the machine does. In a monolithic or framekernel design, the code that talks to
the NIC, the disk and the GPU is invisible to the process table. You can add
counters, but you cannot pin it to a core, cap its memory, kill it or restart it
with the same controls that apply to everything else. That is exactly the
"bolted on" outcome Andre asked to avoid.

Memory safety alone does not deliver control. Rust removes most of the reasons a
driver corrupts memory, but not the reasons it misbehaves: hangs, panics, busy
loops, leaks, or simply using more CPU than the user wants. Only process
isolation turns those into something the user can see and act on.

The microkernel's historical costs are real but well understood: IPC per
operation and copies. They are paid down by moving bulk data through
shared-memory rings rather than messages (Redox added an io_uring-style
interface in 2026 for exactly this reason), and by letting the hottest path
(display) own its device directly instead of going through a separate driver.

### 2.3 Recommendation: a microkernel, built the framekernel way

**VROS uses a microkernel by placement and a framekernel by construction.**

- **Placement (microkernel):** the kernel contains only what must run in ring 0:
  address spaces, threads and scheduling, capabilities and IPC, interrupt
  routing, timers, the IOMMU, and accounting. Drivers, filesystems, the network
  stack, audio, input and the compositor are user-space processes.
- **Construction (framekernel):** inside the kernel, `unsafe` is confined to one
  crate, **`keel`**, which exposes safe abstractions (page tables, frames,
  context switch, trap entry, user-memory access, port and MMIO primitives).
  Every other kernel crate is `#![forbid(unsafe_code)]`. Policies (scheduling
  decisions, frame allocation strategy, slab sizing) are written in safe Rust
  and plugged into mechanisms provided by `keel`, an idea taken from Asterinas.

Why not a pure framekernel? It gives the safety and the performance, but a safe
driver that panics or spins still takes the whole system with it, and its work
stays invisible to the process table. Why not a classic microkernel without the
framekernel discipline? Because a microkernel kernel is still ~20–40k lines, and
there is no reason to let `unsafe` spread across all of it.

Accepted costs, each with a mitigation and a measurement:

| Cost | Mitigation | Measured by |
|---|---|---|
| Synchronous IPC latency | Small fast path for `channel_call`; scheduling-context donation so the server runs immediately on the caller's time slice | IPC round-trip benchmark from Milestone 2 (target in §12) |
| Copies for bulk I/O | Shared-memory rings for block, net, audio and display; kernel only delivers doorbells | Throughput benchmarks per driver milestone |
| More processes at boot | Each service has a RAM budget; footprint is a tracked target | `RAM after boot` target, §12 |
| More engineering before the first useful desktop | Roadmap brings IPC and the device manager in early, before drivers multiply | Roadmap milestones 2–4 |

**Explicit non-goals:** no `fork()` (processes are spawned from an image with an
explicit set of capabilities), no global filesystem namespace in the kernel, no
signals (process control is via handles), no root user. Single-user desktop
first; multi-user is a later decision.

---

## 3. How unsafe code is contained

### 3.1 Where unsafe is allowed

| Crate | Why it needs `unsafe` | Size budget |
|---|---|---|
| `keel` (kernel core) | Page tables, CR/MSR access, GDT/IDT/TSS, context switch, trap and syscall entry, user-memory copy with fault recovery, per-CPU data via GS, frame metadata, IOMMU and APIC register access | ≤ 6,000 lines at the end of the QEMU desktop milestone (Asterinas's comparable TCB is ~10.6k linked LoC) |
| `vros-boot` (`handoff` module only) | Final jump into the kernel after `ExitBootServices` | ≤ 200 lines |
| `vros-rt` (user runtime) | `syscall` instruction stubs, process entry point, TLS setup | ≤ 600 lines |
| `vros-mmio` (user, for drivers) | Volatile reads and writes on mapped device registers; exposes typed, safe register blocks | ≤ 400 lines |
| The VROS std patch (`sys/pal/vros`) | Only where std's internal traits demand it (thread start, TLS) | as small as std allows |

Every other crate, kernel or user, carries `#![forbid(unsafe_code)]`.

### 3.2 How the rule is enforced

- **CI lint gate:** a check (written in Rust, run in CI) fails the build if any
  crate not on `unsafe-allowlist.toml` lacks `#![forbid(unsafe_code)]`.
- **Clippy, denied:** `undocumented_unsafe_blocks`,
  `multiple_unsafe_ops_per_block`, `unsafe_op_in_unsafe_fn`. Every unsafe block
  has a `// SAFETY:` comment naming the invariant it relies on.
- **Invariant docs:** each unsafe crate has a `SAFETY.md` listing its invariants
  (e.g. "a `Frame` handle is the only owner of a typed frame; untyped frames may
  be aliased by user space or devices and are only accessed as plain bytes").
- **Typed vs. untyped memory** (from Asterinas): memory the kernel uses for its
  own data structures is *typed* and never mapped to users or devices. Memory
  that user space or DMA can touch is *untyped* and the safe API only allows
  copying plain bytes in and out. This is what makes it sound to share pages
  with untrusted parties.
- **Testing the unsafe core:** `keel`'s architecture-independent logic (frame
  allocator, page-table walker over a fake memory backend) builds for the host
  and runs under Miri in CI.
- **Tracked metric:** unsafe block count and lines inside unsafe blocks per
  crate are recorded in `docs/PROGRESS.md` at each milestone.
- **Third-party crates:** any dependency containing `unsafe` that ends up in the
  kernel or a driver is reviewed and listed, with its license, in
  `docs/DEPENDENCIES.md` (created when the first such dependency is added).
  Kernel arch primitives are written in `keel` rather than taken from the
  general-purpose `x86_64` crate, to keep the kernel's unsafe surface in one
  reviewed place.

### 3.3 Devices: DMA is the hole safe Rust can't close

A user-space driver can't corrupt the kernel with a bad pointer, but a device it
programs can DMA anywhere. VROS therefore requires the IOMMU for bus-mastering
devices:

- Each driver gets an `IommuDomain`; it can only DMA into `DmaBuffer` objects
  mapped in that domain. Interrupt remapping is enabled so a device cannot
  spoof interrupts.
- In QEMU this is `-device intel-iommu,intremap=on` on the `q35` machine, with
  `iommu_platform=on` on virtio devices. It is on in every test configuration
  from Milestone 4.
- On real hardware without a usable IOMMU, the device manager refuses to start
  bus-mastering drivers unless the user explicitly allows "unprotected DMA" for
  that device. The setting and its consequence are shown in the device view.

---

## 4. Memory management

### 4.1 Physical memory

- **Source of truth:** the UEFI memory map handed over by the bootloader.
- **Frame allocator:** a buddy allocator over orders 0–18 (4 KiB to 1 GiB), with
  per-CPU caches for single frames. The allocation *mechanism* lives in `keel`;
  the *policy* (which zone, when to refill caches) is safe Rust.
- **Frame metadata:** 16 bytes per 4 KiB frame (reference count, owning
  memory-object id, flags, typed/untyped state), stored in one array. That's
  8 MiB on a 2 GiB machine, about 0.4% of RAM.

### 4.2 Virtual memory

- 4-level paging; 5-level paging (LA57) later only if needed.
- **Kernel half:** a direct map of all physical memory (2 MiB / 1 GiB pages, NX)
  and the kernel image in the top 2 GiB (`-mcmodel=kernel` compatible). Per-CPU
  data via `GS` base.
- **User half:** 47-bit lower half, one address space per process. ASLR for the
  image, stack, and mapping bases. Executables are static PIE ELF.
- **Hardware protections on:** NX, SMEP, SMAP, UMIP, CR0.WP. PCID used to avoid
  TLB flushes on address-space switch.
- **W^X for user mappings:** a mapping is never writable and executable at once.
  A JIT needs a separate, explicitly granted capability to hold a dual mapping.
- **Kernel access to user memory** only through `UserPtr<T>` / `UserSlice`
  types in `keel`, whose copy routines recover from faults via an exception
  table and return an error rather than crashing.

### 4.3 Memory objects

User memory is always backed by a **MemoryObject** (MO): a kernel object
representing a set of pages, accessed by handle. Processes map MOs into their
address space; shared memory is an MO mapped by two processes; executables are
MOs; DMA buffers are a kind of MO pinned in an IOMMU domain. MOs support
demand-zero and copy-on-write clones (used by the loader, not by `fork`, which
does not exist).

### 4.4 Commit, not overcommit

Every MO is **charged to an account** (§7) when it is created or grown, for its
full committed size. Pages are still allocated lazily, but the commit is
reserved, so a process can never be killed later because the system
"overcommitted". When an account's limit or the system's free memory is
exhausted, the allocating call fails right there with
`OutOfMemory { account, limit, requested }`. There is no OOM killer: a process
is only stopped when the user (or a policy the user wrote) stops it.

Kernel memory created on a process's behalf (its page tables, handle table,
queued IPC messages, thread stacks) is charged to that process's account too,
so the number the UI shows is the real cost.

A small kernel reserve (default 4 MiB) is kept for the kernel's own emergency
use and is never handed to user accounts.

### 4.5 Kernel heap

Slab caches for fixed-size kernel objects (threads, handles, channels) plus a
general allocator for `alloc` collections. Both are safe-Rust policies over
`keel`'s page mechanism.

No swap, compression or page cache in the kernel. File caching is done by the
filesystem service in MOs charged to the clients that caused the reads, with
shared pages reported as shared.

---

## 5. Scheduler

### 5.1 Structure

- **Per-CPU run queues** with work stealing when a CPU goes idle, and placement
  on wake-up that prefers the last CPU (cache) unless it is busy.
- **Tickless.** Each CPU programs a one-shot TSC-deadline (or LAPIC one-shot)
  timer for its next event. With one runnable thread there is no time-slice
  interrupt at all; with none, the CPU sleeps (`HLT`, later `MWAIT`) until an
  interrupt.
- **Non-preemptible kernel with short system calls.** A microkernel's syscalls
  are bounded; long operations (tearing down a large address space) have
  explicit preemption points. This keeps the kernel simple and its latency
  predictable. Preemption happens on return to user space.

### 5.2 Classes

| Class | For | Policy |
|---|---|---|
| **Reserved** | Compositor, audio server, anything the user gives a real-time reservation | EDF over (budget, period) reservations. Admission control: total reserved utilization ≤ 70% per CPU. A reservation is a capability; only the user (via the shell) grants one, and it's shown in the UI. Overrunning a budget demotes the thread to Fair until the next period. |
| **Fair** | Everything else by default | Weighted fair queueing with virtual deadlines (an EEVDF-style algorithm, from Stoica et al., 1995). Weights are hierarchical, following the account tree, so "this task gets 2× the CPU of that one" works at every level. |
| **Background** | Work the user marked as "only when idle" | Runs only when no Fair thread is runnable on that CPU. |

The policy code (pick-next, placement, balancing) is safe Rust against a small
mechanism interface in `keel`.

### 5.3 Timers and wake-ups

Every timer has a **slack** (default 1 ms for Fair, 0 for Reserved). The kernel
coalesces expirations within slack so many sleepers cost one interrupt. Each
wake-up is counted against the account whose timer or interrupt caused it, so
the system monitor can answer "who is waking my CPU?" directly.

### 5.4 Controls exposed

Per thread or per account: CPU weight, CPU quota (budget per period, e.g. 10 ms
per 100 ms = 10%), affinity mask (pinning), class. All are set through the
account capability (§7), so the same controls apply to a driver, a service or
an app.

---

## 6. Native system interface

### 6.1 Objects and handles

All kernel resources are **objects**, reached only through **handles** in a
per-process handle table. A handle carries **rights**:

`READ, WRITE, MAP, EXECUTE, DUPLICATE, TRANSFER, WAIT, SIGNAL, MANAGE, INSPECT`

A handle can be duplicated with fewer rights and transferred over a channel. No
syscall takes a path or global name.

`INSPECT` is VROS-specific: it lets the holder read an object's statistics and
provenance without being able to change it. The system monitor holds `INSPECT`
on the root account, which is how it can show everything without being able to
do everything.

Object types:

| Object | Purpose |
|---|---|
| `Process` | Address space + handle table + threads + provenance |
| `Thread` | Schedulable entity |
| `Account` | Resource container: limits, statistics, membership (§7) |
| `MemoryObject` | Pages that can be mapped, shared, cloned; also executables and DMA buffers |
| `Channel` | Bidirectional message pipe carrying bytes and handles |
| `Event` | Signalable notification object (used as ring doorbells) |
| `WaitSet` | Wait on many objects at once |
| `Timer` | Deadline + slack |
| `Intent` | One-shot token proving a spawn was caused by real user input (§7.2) |
| `Interrupt` | A bound hardware interrupt (MSI/MSI-X or legacy) |
| `MmioRegion`, `IoPortRange` | Device register access for drivers |
| `IommuDomain` | DMA address space for one device |
| `PciDevice` | Config-space access to one function, handed out by the device manager |
| `Log` | Kernel log (read with `INSPECT`) |

### 6.2 System calls

The `syscall` instruction, number in `rax`, arguments in `rdi, rsi, rdx, r10,
r8, r9`, result in `rax` as a `Result<usize, Error>` encoding. `Error` is a
fixed enum with a stable numeric value per variant. The interface is versioned:
the boot handoff passes the ABI version, and `vros-rt` checks it.

The initial set, about 40 calls, grouped:

- **Handles:** `handle_close`, `handle_duplicate(rights)`, `handle_info`
- **Waiting:** `object_wait_one`, `waitset_create`, `waitset_add`, `waitset_remove`, `waitset_wait`, `object_signal`
- **Futex:** `futex_wait(addr, expected, deadline)`, `futex_wake(addr, count)`, needed by std's `Mutex`, `Condvar`, `RwLock`, `Once`
- **Processes and threads:** `process_spawn`, `process_kill`, `process_suspend`, `process_resume`, `process_exit`, `thread_create`, `thread_start`, `thread_exit`, `thread_set_affinity`, `thread_bill_to`
- **Memory:** `mo_create`, `mo_resize`, `mo_clone_cow`, `mo_read`, `mo_write`, `vm_map`, `vm_unmap`, `vm_protect`
- **IPC:** `channel_create`, `channel_send`, `channel_recv`, `channel_call`, `event_create`
- **Time:** `clock_get`, `timer_create`, `timer_set(deadline, slack)`
- **Accounts:** `account_create`, `account_set_limits`, `account_move`, `object_inspect(handle, topic, buf)`
- **Attribution:** `intent_mint` (held only by the input service), `intent_use` (uses up an intent without a spawn: the store's approvals, M14)
- **Installed software:** `exec_grant` (a never-writable, executable copy of memory; held only by the `store` service, M14)
- **Devices:** `interrupt_bind`, `interrupt_ack`, `mmio_map`, `ioport_grant`, `iommu_domain_create`, `dma_buffer_create`
- **Misc:** `random_get` (kernel CSPRNG: RDSEED/RDRAND-seeded ChaCha20), `log_write`

Every denied call (missing right, missing capability, limit hit) is recorded in
a small per-process ring of recent denials, readable with `INSPECT`. That's how
the UI can say "this app tried to reach the network but has no network
capability" instead of a silent failure.

What an account's limit refuses (memory, handles, threads, processes) is
also kept system-wide: the last 16 refusals, each with the account whose
limit it was, the limit and what the use would have become, readable through
a view of that account or one above it (`topic::REFUSALS`, M18). The shell turns each into a
notification that names the limit and the command that raises it.

### 6.3 IPC

**Channels** carry messages of up to 64 KiB of bytes plus up to 64 handles.
Each endpoint's queue is bounded (default 64 messages or 256 KiB, whichever is
first), and queued bytes are charged to the sender's account. Every received
message carries the **kernel-stamped sender process id and account id**, so a
server always knows who it is serving and cannot be lied to about it.

**`channel_call`** sends a request and blocks for the reply. The caller's
scheduling context (priority, budget, account) is **donated** to the server
thread for the duration of the call (an idea from seL4 MCS). The server
therefore runs immediately, at the caller's priority, and its CPU time is
billed to the caller.

**Rings** are for bulk and high-rate traffic (block, net, audio, display): a
MemoryObject shared between client and server, laid out as a submission queue
and completion queue of 64-byte entries, plus an `Event` per direction as a
doorbell. The kernel is not on the data path; it only delivers wake-ups.

**Message encoding:** service protocols are Rust types in a shared
`vros-protocols` crate, encoded with `postcard` (pure Rust) for now. Replace it
only if profiling shows it matters.

**Service discovery:** there is no global namespace. A process receives the
channels it is allowed to use from whoever spawned it. The supervisor hands
each service and app the specific capabilities in its manifest (§10).

---

## 7. Attribution, accounting and limits

This is the part of the design that exists because of VROS's goals; it is
first-class in the kernel object model, not added later.

### 7.1 Accounts

An **Account** is a kernel object that owns resources and carries limits. Every
process belongs to exactly one account; accounts form a tree rooted at the
root account created at boot. Holding `MANAGE` on an account lets you set its
limits, move processes into it, and create children. Holding `INSPECT` lets you
read everything below it.

Each account tracks, with the source of each number recorded:

| Statistic | Source |
|---|---|
| CPU time (user, kernel-on-behalf, billed-from-servers) | Kernel: TSC timestamps at every switch |
| Wake-ups caused (timers, interrupts, IPC) | Kernel |
| Memory committed, resident, shared | Kernel |
| Kernel memory charged (page tables, handles, queues) | Kernel |
| Handles, threads, processes | Kernel |
| IPC messages and bytes sent/received | Kernel |
| Disk bytes read/written, operations | Reported by the filesystem/block services, per billed account |
| Network bytes and connections | Reported by the network service, per billed account |
| Audio streams, GPU surfaces | Reported by the audio and display services |

Limits: CPU weight, CPU quota, affinity, scheduling class, memory commit limit,
handle/thread/process limits, and service-enforced limits (disk and network
rate) passed to those services with the account's identity.

In the UI an account usually corresponds to something the user thinks of as a
unit (an app instance, a service, a task; see DESIGN.md), so "limit this" and
"stop this" act on everything it spawned.

### 7.2 Provenance

At `process_spawn`, the kernel records an immutable **provenance record**:

```rust
pub struct Provenance {
    pub pid: Pid,                 // 64-bit, never reused within a boot
    pub parent: Pid,              // kernel-stamped
    pub account: AccountId,       // kernel-stamped
    pub image: ImageId,           // BLAKE3 of the executable MO, kernel-computed
    pub started_at: Monotonic,    // kernel-stamped
    pub cause: Cause,             // see below
    pub reason: ShortString<128>, // free text supplied by the spawner, shown as "claimed"
}

pub enum Cause {
    Boot,                                    // created by the kernel (init only)
    Service { manifest_entry: ManifestId },  // supervisor started it from the user's manifest
    UserIntent { intent: IntentId },         // a real input event led to this
    Spawned,                                 // a process started it for its own reasons
}
```

**Intents** make "the user started this" unforgeable. The input service is the
only holder of the `intent_mint` capability. When the compositor delivers a key
press or click to the shell, it attaches a one-shot `Intent` handle, valid for a
couple of seconds. Passing it to `process_spawn` sets
`Cause::UserIntent`. An app that spawns something on its own gets
`Cause::Spawned`, and the UI says so. This is how VROS answers "who started
this, and why" with evidence rather than a guess.

### 7.3 Work done on someone's behalf

A server that works for many clients (network, filesystem, audio) would
otherwise look like one big consumer. Two mechanisms fix this:

- **Synchronous calls** donate the caller's scheduling context (§6.3), so the
  server's CPU time during the call is billed to the caller automatically.
- **Asynchronous work** (rings): when a client opens a session, it passes the
  server a `Charge` handle (a restricted handle to its account). The server's
  worker calls `thread_bill_to(charge)` while it handles that client's
  requests. The kernel records both "executed by `net`" and "billed to
  `browser`", so the UI can show `net: 3% CPU (2.6% on behalf of browser)`.
  Billed time counts against the client's quota, so routing work through a
  service does not escape a limit.

---

## 8. Driver model

### 8.1 Kernel-resident hardware support

Only what the kernel itself needs: local APIC/x2APIC, I/O APIC, TSC and HPET for
calibration, the IOMMU (Intel VT-d first), a serial port for the debug log, and
the boot framebuffer until the display service takes it over. ACPI *tables*
(MADT, MCFG, HPET, DMAR) are parsed in the kernel; the ACPI *AML interpreter*
(power button, lid, battery, sleep) runs in a user-space service when real
hardware needs it.

### 8.2 The device manager

`devmgr` is a user-space service holding the `PciRoot` capability. It:

1. Enumerates PCIe through ECAM (from ACPI MCFG).
2. Matches each function against driver manifests (vendor/device id, class
   code).
3. Spawns the matching driver process with exactly the capabilities it needs:
   `PciDevice` for its function, `MmioRegion`s for its BARs, `Interrupt`s for
   its MSI-X vectors, an `IommuDomain`, and a channel to publish its service.
4. Watches it. If the driver exits or crashes, `devmgr` resets the device (FLR
   where supported) and restarts it, with exponential back-off, and logs why.
   Clients see their channel close and reconnect.

Drivers are ordinary processes with ordinary accounts: visible, limitable,
restartable. A user who doesn't want, say, audio can disable the audio driver
in the manifest and it never starts.

### 8.3 Driver ↔ service protocols

| Class | Protocol | First driver (QEMU) | Later real hardware |
|---|---|---|---|
| Block | ring: read/write/flush/discard | virtio-blk | NVMe, AHCI |
| Network | ring: tx/rx frames, link state | virtio-net | Intel i225/i226, Realtek r8169-family |
| Input | channel: HID-like events | virtio-input, PS/2 (i8042) | USB HID via xHCI |
| USB host | channel + rings per endpoint | xHCI (`qemu-xhci`) | xHCI |
| Audio | ring: PCM periods, stream format | Intel HDA (`intel-hda` + `hda-duplex`) | HDA codecs, USB audio |
| Display | in-process in the display service (§8.4) | virtio-gpu (2D) | UEFI GOP, then one native modesetting driver |

Drivers are written in safe Rust over `vros-mmio` (typed register blocks) and
`DmaBuffer`s. Pure-Rust crates such as `virtio-drivers` may be evaluated, but
the default is to write the drivers ourselves against the specs, because the
driver code is small and must follow VROS's DMA and ring conventions.

### 8.4 Display is the exception, on purpose

The compositor needs the lowest latency path to scan-out. Rather than a separate
display driver process plus IPC per frame, the **display service links the GPU
driver as a library and holds the device capabilities itself**. It is still a
user-space process with its own account; it is simply both the driver and the
compositor. If it crashes, `devmgr` restarts it and apps reconnect their
surfaces.

---

## 9. Rust targets and the std port

### 9.1 Targets

| What | Target | Notes |
|---|---|---|
| Bootloader | `x86_64-unknown-uefi` (built-in, tier 2) | Uses the `uefi` crate (pure Rust) |
| Kernel | `x86_64-unknown-none` (built-in, tier 2) | `no_std`, soft-float, red zone disabled, code model kernel |
| User space | `x86_64-unknown-vros` (custom JSON target spec) | `"os": "vros"`, static PIE ELF, `panic = abort` initially |

Custom target specs and `-Zbuild-std` need a nightly toolchain. VROS pins one
nightly date in `rust-toolchain.toml` (installed by rustup on the Windows dev
machine and in CI), and updates it
deliberately (at most once per milestone), never automatically.

### 9.2 Phased std port

**Phase A (Milestone 1–2): `no_std` + `vros-rt`.** User programs are
`#![no_std]` with `alloc`, using `vros-rt` for the entry point, syscalls, a
heap allocator over `vm_map`, and simple printing. `init` in Milestone 1 is
built this way.

**Phase B (Milestone 3): std, without libc.** VROS implements std's platform
layer directly on the native API, the way Motor OS (upstream tier-3 target
`x86_64-unknown-motor`, std over its `moto-rt` crate) and Xous do, rather than
the way Redox does (std → `libc` crate → relibc). There is no C ABI layer and
no POSIX emulation.

How it's built, reproducibly:

1. `cargo xtask sysroot` (a Rust host tool in the workspace) copies the pinned
   nightly's `rust-src` component and applies a small VROS patch series to
   `library/std`:
   - `std/build.rs`: recognize `target_os = "vros"` as a std-supported OS.
   - `std/src/sys/pal/vros/` plus the VROS arms of the other `sys` modules:
     `alloc`, `args`, `env`, `exit`, `fs`, `io`, `net`, `os_str`, `pipe`,
     `process`, `random`, `stdio`, `sync` (futex-based), `thread`,
     `thread_local`, `time`.
   - `std/src/os/vros/`: VROS extensions (handles, accounts, channels).
2. The platform code calls into `vros-rt`, which std depends on through the
   `rustc-std-workspace-core` mechanism (as Motor OS does with `moto-rt`).
3. The patched sources form a sysroot used by `cargo -Zbuild-std=std,panic_abort`.

This avoids forking all of `rust-lang/rust` and keeps the VROS diff reviewable.
The cost is re-applying the patch when the pinned nightly moves; keeping the
patch small and the bump infrequent is the mitigation.

How POSIX-shaped std APIs map onto VROS:

| std API | VROS mapping |
|---|---|
| `std::fs` paths | Resolved by the filesystem service relative to the directory capabilities the process was given at spawn (its "namespace"). A process given no directories has no filesystem. |
| `std::net` | Sockets are sessions on the network service; available only if the process holds a network capability. |
| `std::process::Command` | `process_spawn` with an explicit capability set; provenance records the parent; `std::os::vros::process::CommandExt` adds account and reason. |
| `std::thread`, `sync`, `time` | Native threads, futex, monotonic clock from a kernel time page. |
| `std::env::vars` | A plain key/value block passed at spawn; nothing inherited implicitly. |

**Phase C (later, optional):** upstream `x86_64-unknown-vros` as a tier-3
target, following Motor OS's precedent, to drop the patch series. This needs a
named maintainer and is Andre's call.

**Exit test for Phase B:** the unit test suites of a fixed set of ordinary
crates (e.g. `regex`, `serde_json`, `hashbrown`, `crossbeam-channel`) build for
`x86_64-unknown-vros` unmodified and pass in QEMU.

### 9.3 Developing UI on the host

UI components use a thin `Platform` trait in `vros-ui` (surfaces, input events,
frame callbacks, clock). Two implementations exist:

- `platform-vros`: the real one, talking to the display and input services.
- `platform-host`: **dev-only**, a window on the Windows dev machine
  (`winit` + `softbuffer`, which also work on Linux).

`platform-host` is never a dependency of anything in the VROS image. CI checks
the dependency tree of every image crate and fails if `platform-host`, `winit`
or any host-only crate appears.

---

## 10. Userland component map

### 10.1 Components

| Component | Role | Starts at boot by default | Key capabilities held |
|---|---|---|---|
| `init` | First process. Starts `supervisor`, then only reaps orphans. | yes | everything the kernel hands over at boot (it delegates and drops) |
| `supervisor` | Starts services from the user's **manifest**, restarts per policy, keeps each service's log ring, records why each process exists | yes | root account `MANAGE`, boot image, spawn |
| `devmgr` | PCIe enumeration, driver matching, driver restarts | yes | `PciRoot`, IRQ/IOMMU allocation |
| drivers (`blk-virtio`, `net-virtio`, `input-virtio`, `usb-xhci`, `audio-hda`, …) | One process per device function | only for devices present and enabled | their device's capabilities only |
| `fs` | Filesystem service: boot image, root volume, FAT for USB storage | yes | block sessions |
| `input` | Keymaps, repeat, pointer acceleration; mints `Intent`s | yes | input driver sessions, `intent_mint` |
| `audio` | Mixer, per-stream volume, routing | yes (requirement: play audio) | audio driver session, a Reserved scheduling reservation |
| `net` | TCP/IP (`smoltcp`, pure Rust), DHCP client, DNS resolver | yes (requirement: connect to a network) | NIC sessions |
| `display` | Compositor + window management + GPU driver (§8.4) | yes | GPU device, input session, Reserved reservation |
| `shell` | The desktop UI: command surface, task spine, lens, notifications (see DESIGN.md) | yes | `INSPECT` on root account, `MANAGE` on the user account subtree, spawn |
| `term`, `monitor`, `settings`, `files` | Bundled tools; started only when the user opens them | no | what the shell grants |

Nothing else runs on a fresh boot. There are no update checkers, indexers,
telemetry, or "helper" daemons. Anything added later goes through the manifest,
is visible in it, and starts only if the user enables it.

### 10.2 The manifest

The supervisor's manifest is a human-readable file (TOML) listing each service:
image, capabilities granted, account limits, restart policy, and dependencies.
The default manifest contains exactly the boot set above. The shell shows the
manifest as the "what runs on this machine" view, including the dependency
graph, and editing it there is the only way to add a background service.

### 10.3 Logs

Each process has a log channel to the supervisor, which keeps a bounded
in-memory ring per service (default 256 KiB) plus the kernel log. Persistent
logging to disk is a manifest option the user turns on, not a default. The shell
can show any process's log with one keystroke (DESIGN.md).

---

## 11. Boot sequence

1. **Firmware** (OVMF in QEMU; vendor UEFI on hardware) loads
   `\EFI\BOOT\BOOTX64.EFI` (`vros-boot`) from the EFI system partition.
2. **`vros-boot`** (UEFI application):
   - records a TSC timestamp (boot-time measurement starts here);
   - reads `\VROS\boot.toml`, then picks the system (M15, docs/plans/M15.md):
     while Space is held it shows a menu of generations; otherwise it opens
     the VRFS volume read only through the firmware's block I/O, takes the
     current generation (the last good one after two failed starts, counted
     in the firmware variable `VrosBootTries`) and loads that generation's
     `vros-base` package from the store, checked by BLAKE3 against its lock;
   - the package holds the kernel ELF and the boot image (a read-only
     archive holding `init`, `supervisor`, `devmgr`, drivers, services, and
     the default manifest); without a volume, a generation or a base that
     checks out, the same files come from the EFI system partition
     (generation 0, the rescue) via the UEFI Simple File System protocol;
   - picks a GOP framebuffer mode (the configured one, otherwise the mode the
     firmware is already using);
   - finds the ACPI RSDP;
   - loads the kernel into the higher half, builds its initial page tables, and
     allocates a boot stack;
   - gets the final memory map, calls `ExitBootServices`, and jumps to the
     kernel with a versioned `#[repr(C)] BootInfo` (memory map, framebuffer,
     RSDP, boot image location, TSC timestamp, ABI version).
3. **Kernel early (`keel`):** GDT/TSS/IDT; enable NX/SMEP/SMAP/UMIP; frame
   allocator from the memory map; switch to the kernel's own page tables;
   kernel heap; framebuffer + serial console.
4. **Kernel platform:** parse ACPI (MADT, MCFG, HPET, DMAR); bring up LAPIC and
   I/O APIC; calibrate TSC; start the one-shot timer; IOMMU; start application
   processors (SMP).
5. **First process:** create the root account and `init` from the boot image,
   with its initial handles: boot image, framebuffer MO, `PciRoot`, interrupt
   controller, root account (`MANAGE` + `INSPECT`), kernel log.
6. **`init`** starts **`supervisor`**, which reads the manifest and starts
   `devmgr` → drivers for present devices → `fs` → `input`, `audio`, `net` →
   `display` (takes over the framebuffer) → `shell`.
7. **Boot complete** is the moment `shell` presents its first interactive frame.
   The kernel logs the elapsed time from the bootloader's TSC stamp, and each
   stage's timestamp, so the boot timeline is visible in the UI.

---

## 12. Footprint and performance targets

All targets are measured by automated tests in QEMU (q35, 4 vCPUs, 2 GiB RAM,
one 1920×1080@60 output, KVM). Results are recorded in `docs/PROGRESS.md` at
each milestone. Without KVM (pure emulation, e.g. some CI runners), timing
targets are reported but not enforced.

| Metric | Target | Hard ceiling | How it is measured |
|---|---|---|---|
| RAM used after boot to idle desktop (kernel + all processes, excluding reclaimable file cache) | ≤ 96 MiB | 128 MiB | Root account committed + kernel reserve, read via `INSPECT` by the test harness |
| Kernel RAM (including frame metadata at 2 GiB) | ≤ 16 MiB | 24 MiB | Kernel accounting |
| Boot: bootloader entry → interactive desktop | ≤ 1.0 s | 2.0 s | TSC stamps from `vros-boot` to shell's first frame |
| Boot: kernel entry → `init` running | ≤ 50 ms | 150 ms | TSC stamps |
| Idle CPU wake-ups, whole system, desktop idle, no animation | ≤ 5 /s | 20 /s | Kernel per-CPU interrupt and wake-up counters over 60 s |
| Idle CPU use | ≤ 0.1% | 0.5% | Account CPU time over 60 s |
| IPC `channel_call` round trip, 64-byte message, same CPU | ≤ 2 µs | 5 µs | Microbenchmark |
| Compositor frame time, typical scene (3 windows, one animating) | p99 ≤ 4 ms at 1080p | p99 ≤ 8 ms | Display service frame timing histogram |
| Missed presents in a 60 s animation at 60 Hz | 0 | ≤ 1 | Present timestamps vs. target vblank |
| Input latency, key IRQ → frame containing the glyph presented | ≤ 1 frame + 2 ms | 2 frames | Timestamps carried with the input event |
| Audio, 10 ms period, 10 min playback | 0 under-runs | 0 | Audio service counters |
| `keel` (unsafe core) size | ≤ 6,000 lines | 10,000 | Line count in CI |
| Boot disk image, full desktop including fonts | ≤ 64 MiB | 128 MiB | File size |

A note on frame pacing in QEMU: virtio-gpu has no real vertical blank. VROS
paces frames against a fixed virtual vblank derived from the configured refresh
rate and measures present-to-present intervals. That validates the compositor's
own timing, but real tear-free scan-out can only be verified on hardware
(risk #1).

---

## 13. Prior art and licensing

VROS borrows ideas, not code, by default. If code is ever copied, the file, its
source and license are recorded in `docs/DEPENDENCIES.md` before it is merged.

| Project | License | What VROS takes (ideas) | What it deliberately doesn't |
|---|---|---|---|
| **Redox OS** | MIT (permissive; copying requires keeping the copyright notice) | User-space drivers as processes; experience that rings beat per-op messages (its 2026 io_uring-like API); a full Rust desktop is feasible | Scheme/URL namespace (VROS uses capabilities); `relibc` and POSIX compatibility |
| **Asterinas** | MPL-2.0 (file-level copyleft: copied files stay MPL and their source must be published) | Framekernel discipline; typed vs. untyped frames; safe policy injection for scheduler and allocators; IOMMU-gated DMA | Linux ABI compatibility; in-kernel drivers |
| **Motor OS** | check before borrowing | std built on a runtime crate with no libc; upstream tier-3 target precedent | — |
| **Xous** | check before borrowing | Message-passing microkernel with a native std port | — |
| **seL4 (MCS)** | GPL-2.0 kernel | Scheduling-context donation on synchronous IPC; capability rights discipline | Formal verification scope (too costly here) |
| **Fuchsia/Zircon** | BSD-style / MIT | Handles with rights, VMOs, channels, ports as a coherent object model | Component framework complexity |

---

## 14. Ranked risk list

Ranked by (likelihood × impact) on reaching "complete desktop in QEMU, then on
real hardware".

1. **Display on real hardware.** QEMU's virtio-gpu is simple. Real GPUs need
   modesetting drivers that are among the largest drivers in any OS. Without
   one, real hardware gets only the UEFI GOP framebuffer: one fixed mode, no
   refresh-rate choice, no multi-monitor, no vblank. *Mitigation:* plan for GOP
   first, then one native display driver for a single GPU family on Andre's
   reference machine; GPU rendering (3D acceleration) is out of scope until
   much later, and the compositor is designed to be fast on the CPU.
2. **Scope.** A complete desktop OS is enormous for a small team. *Mitigation:*
   strict milestone gating, "build only what the milestone needs", measurable
   exit criteria, and a footprint budget that discourages feature creep.
3. **std port maintenance.** Each nightly bump can break the patch series.
   *Mitigation:* pin the nightly, keep the patch small, bump deliberately, and
   consider upstreaming as a tier-3 target.
4. **Microkernel I/O performance.** Storage, network and especially display
   could fall short because of IPC. *Mitigation:* rings from the start for bulk
   paths, display service owns the GPU, IPC benchmarks from Milestone 2, and
   per-driver throughput targets.
5. **Real-hardware variability.** ACPI/AML quirks, firmware bugs, interrupt
   routing, USB controller quirks. *Mitigation:* one named reference machine,
   serial or network logging from the first hardware boot, and a hardware
   compatibility list that grows one device at a time.
6. **Soundness of the unsafe core.** One unsound abstraction in `keel`
   undermines every safe crate above it. *Mitigation:* small size budget, Miri
   on host-testable parts, `SAFETY.md` invariants, and review of every change
   to `keel`.
7. **Text quality.** "Modern and polished" depends on good text: shaping,
   hinting, fallback fonts, subpixel positioning, eventually input methods.
   *Mitigation:* use pure-Rust `rustybuzz` (shaping) and `swash` or `fontdue`
   (rasterization), and test text rendering visually from the first UI
   milestone.
8. **DMA safety on hardware without a usable IOMMU.** *Mitigation:* explicit,
   visible opt-in per device (§3.3).
9. **Pure-Rust TLS and crypto** (later, for networking apps). The common
   `rustls` providers include C or assembly. *Mitigation:* use a pure-Rust
   provider (e.g. RustCrypto-based) and record any exception in
   `docs/NON_RUST.md` only with Andre's approval.
10. **License contamination from borrowed code.** *Mitigation:* ideas-only by
    default; any copied file goes through the ledger first.

---

## 15. Open decisions for Andre

Answers recorded as they are decided.

1. **VROS's own license.** Decided 2026-12-08: dual **MIT OR Apache-2.0**
   (`LICENSE-MIT`, `LICENSE-APACHE`). Consequence for borrowing: MIT code
   (e.g. Redox) can be copied with its notice kept; MPL-2.0 code (e.g.
   Asterinas) can only be copied as
   separate files that stay MPL-2.0, recorded in `docs/DEPENDENCIES.md`; GPL
   code (e.g. seL4's kernel) is never copied.
2. **Repository and CI host.** Decided: a private GitHub repository on
   Andre's account, with GitHub Actions for CI. Commits are authored by Andre.
3. **Build host.** Decided 2026-12-08: **native Windows, no Nix.** Builds use
   rustup with the pinned `rust-toolchain.toml`, `Cargo.lock` with `--locked`,
   and `cargo xtask`, a Rust host tool that builds the disk image (GPT + FAT32
   written in Rust, fixed timestamps, `--remap-path-prefix`) and runs QEMU for
   Windows with WHPX acceleration. CI runs the same `cargo xtask` on Windows
   (functional tests) and on Linux with KVM (where timing targets are
   enforced). Reproducibility is checked by requiring the Windows and Linux CI
   jobs to produce a bit-identical image. Host tools (QEMU, git) never run on
   VROS and are listed in `docs/DEV_SETUP.md`, not NON_RUST.md. One thing to
   check early: whether QEMU's `intel-iommu` with interrupt remapping works
   under WHPX. If it doesn't, IOMMU tests (from M4) run only in the Linux/KVM
   CI job.
4. **Reference hardware.** Decided 2026-12-10: Andre's Lenovo Legion 5
   Pro 16ARH7H laptop (AMD Ryzen 6000 H-series, RTX 3070 Ti), VROS booted from a USB stick or spare
   SSD (ROADMAP.md H0, R1).
5. **Dev-only verification tools** that contain non-Rust code (e.g. Kani uses
   the CBMC model checker). They never ship in VROS, but the working rules say
   to ask before adding any non-Rust component, so they are proposed, not
   assumed.
