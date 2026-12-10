//! The VROS system call ABI (ARCHITECTURE.md §6.2).
//!
//! Calling convention: `syscall` with the number in `rax` and arguments in
//! `rdi, rsi, rdx, r10, r8, r9`. The result comes back in `rax`: values
//! `0..=isize::MAX` are success, and `-1..=-4095` encode an [`Error`].
//!
//! Process entry: execution starts at the ELF entry point with all general
//! registers zero and `rsp ≡ 8 (mod 16)`, as if `_start` had been called.
//!
//! Handles are `u32` values from a per-process table; every call that takes
//! one checks the handle's object type and [`rights`].
//!
//! Records passed through memory (statistics, limits, spawn arguments) are
//! fixed-size little-endian byte layouts with `encode`/`decode`, so neither
//! side reinterprets raw memory.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

/// ABI version checked by `vros-rt` (bumped on any incompatible change).
pub const ABI_VERSION: u32 = 17;

/// System call numbers.
pub mod nr {
    /// `log_write(ptr, len) -> len`: write UTF-8 text to the kernel log and console.
    pub const LOG_WRITE: usize = 0;
    /// `clock_get(clock) -> ns`: clock 0 ([`super::clock::MONOTONIC`]):
    /// nanoseconds since the kernel started; clock 1
    /// ([`super::clock::WALL`]): nanoseconds since 1970-01-01 UTC, 0 if
    /// the machine does not know the time.
    pub const CLOCK_GET: usize = 1;
    // 2 was the temporary `process_list` of Milestone 1; `object_inspect`
    // with `topic::PROCESSES` replaced it.
    /// `process_exit(code) -> !`: end the calling process.
    pub const PROCESS_EXIT: usize = 3;
    /// `random_get(buf, len) -> len`: fill `buf` with cryptographically
    /// secure random bytes (at most [`RANDOM_MAX`](super::RANDOM_MAX) per call).
    pub const RANDOM_GET: usize = 4;

    /// `handle_close(h)`.
    pub const HANDLE_CLOSE: usize = 10;
    /// `handle_duplicate(h, rights) -> h2`: a new handle with a subset of the rights.
    pub const HANDLE_DUPLICATE: usize = 11;
    /// `handle_info(h) -> (type << 32) | rights`.
    pub const HANDLE_INFO: usize = 12;

    /// `object_wait_one(h, mask, deadline_ns) -> bits` (deadline 0 = none).
    pub const OBJECT_WAIT_ONE: usize = 20;
    /// `object_signal(h, clear, set)`: change user-settable signal bits.
    pub const OBJECT_SIGNAL: usize = 21;
    /// `waitset_create() -> h`.
    pub const WAITSET_CREATE: usize = 22;
    /// `waitset_add(ws, h, mask, key)`.
    pub const WAITSET_ADD: usize = 23;
    /// `waitset_remove(ws, key)`.
    pub const WAITSET_REMOVE: usize = 24;
    /// `waitset_wait(ws, buf, cap, deadline_ns) -> n`: fills `buf` with
    /// [`WaitResult`](super::WaitResult)s.
    pub const WAITSET_WAIT: usize = 25;

    /// `futex_wait(addr, expected, deadline_ns)`: sleep while the `u32` at
    /// `addr` equals `expected`, until woken or the deadline (0 = none).
    /// Returns 0 when woken or when the value differed (callers re-check).
    pub const FUTEX_WAIT: usize = 30;
    /// `futex_wake(addr, count) -> woken`.
    pub const FUTEX_WAKE: usize = 31;

    /// `process_spawn(args, len) -> h`: start a process from an executable
    /// memory object; `args` points to a [`SpawnArgs`](super::SpawnArgs)
    /// encoding.
    pub const PROCESS_SPAWN: usize = 40;
    /// `process_kill(h, code)`: end every thread of the process.
    pub const PROCESS_KILL: usize = 41;
    /// `thread_create(entry, stack, arg) -> h` in the calling process.
    pub const THREAD_CREATE: usize = 42;
    /// `thread_start(h)`.
    pub const THREAD_START: usize = 43;
    /// `thread_exit(code) -> !`.
    pub const THREAD_EXIT: usize = 44;
    /// `thread_set_affinity(h, mask)`.
    pub const THREAD_SET_AFFINITY: usize = 45;
    /// `thread_yield()`.
    pub const THREAD_YIELD: usize = 46;
    /// `thread_set_pointer(addr)`: sets the calling thread's FS base, the
    /// thread pointer through which user code finds its thread-local data
    /// (`addr` must be in the user half).
    pub const THREAD_SET_POINTER: usize = 47;
    /// `thread_bill_to(charge)`: the calling thread's CPU time is billed to
    /// the charge's account from now on (it works for that client), until
    /// called again with 0 (ARCHITECTURE.md §7.3). The time counts
    /// against the client's quota, but the thread is not held when that
    /// quota is used up: a shared service keeps serving its other clients.
    pub const THREAD_BILL_TO: usize = 48;

    /// `mo_create(size) -> h`: a demand-zero memory object, committed in full.
    pub const MO_CREATE: usize = 50;
    /// `mo_resize(h, size)`.
    pub const MO_RESIZE: usize = 51;
    /// `mo_read(h, offset, buf, len)`.
    pub const MO_READ: usize = 52;
    /// `mo_write(h, offset, buf, len)`.
    pub const MO_WRITE: usize = 53;
    /// `mo_copy(h, offset, len) -> h`: a new memory object holding a copy
    /// of `len` bytes of `h` from `offset` (needs `READ`). If `h` has
    /// `EXECUTE`, the copy may be executed too and is never writable;
    /// otherwise it gets the usual rights. This is how programs leave the
    /// boot archive: code only ever comes from what the kernel loaded.
    pub const MO_COPY: usize = 57;
    /// `vm_map(h, offset, len, perms) -> addr`.
    pub const VM_MAP: usize = 54;
    /// `vm_unmap(addr, len)`.
    pub const VM_UNMAP: usize = 55;
    /// `vm_protect(addr, len, perms)`.
    pub const VM_PROTECT: usize = 56;

    /// `channel_create(out) -> 0`: writes two endpoint handles (`u32` each) to `out`.
    pub const CHANNEL_CREATE: usize = 60;
    /// `channel_send(h, msg, len)`: `msg` points to a
    /// [`MessageArgs`](super::MessageArgs); the handles listed move to the
    /// receiver. `ShouldWait` if the peer's queue is full.
    pub const CHANNEL_SEND: usize = 61;
    /// `channel_recv(h, msg, len, deadline_ns) -> bytes`: waits for a
    /// message (deadline 0 = none; a past deadline polls) and fills the
    /// buffers and the output fields of `msg`. With `reply_to` set it first
    /// sends `bytes_len` bytes and `handles_len` handles as the reply to that
    /// call (a server's reply and its next receive in one call); if the reply
    /// fails, that error is returned and nothing is received.
    pub const CHANNEL_RECV: usize = 62;
    /// `channel_call(h, msg, len, deadline_ns) -> bytes`: sends a request
    /// and waits for its reply, which fills `msg` like `channel_recv`.
    pub const CHANNEL_CALL: usize = 63;
    /// `event_create() -> h`.
    pub const EVENT_CREATE: usize = 64;
    /// `channel_orphans(h, out, cap) -> count`: the calls made from the
    /// peer of `h` that wait for a reply although their request has been
    /// taken (the receiver ended before answering; M19). Writes up to
    /// `cap` call ids (`u64` each) to `out` and returns how many there are;
    /// a restarted server answers each with `channel_send`'s `reply_to`.
    pub const CHANNEL_ORPHANS: usize = 65;

    /// `timer_create() -> h`.
    pub const TIMER_CREATE: usize = 70;
    /// `timer_set(h, deadline_ns, slack_ns)` (deadline 0 cancels).
    pub const TIMER_SET: usize = 71;

    /// `account_create(parent, name_ptr, name_len) -> h`.
    pub const ACCOUNT_CREATE: usize = 80;
    /// `account_set_limits(h, limits, len)`: `limits` points to an
    /// [`AccountLimits`](super::AccountLimits) encoding.
    pub const ACCOUNT_SET_LIMITS: usize = 81;
    /// `account_move(account, process)`.
    pub const ACCOUNT_MOVE: usize = 82;
    /// `object_inspect(h, topic, buf, cap) -> len`: needs `INSPECT`.
    pub const OBJECT_INSPECT: usize = 83;
    /// `account_suspend(h, on)`: pauses (`on` = 1) or resumes (0) every
    /// thread below the account (needs `MANAGE`).
    pub const ACCOUNT_SUSPEND: usize = 84;
    /// `account_kill(h, code)`: ends every process below the account with
    /// exit code `code` (needs `MANAGE`); returns how many it ended.
    pub const ACCOUNT_KILL: usize = 85;
    /// `charge_create(account) -> h`: a charge for the account (needs
    /// `READ` on it), to pass to a service that works for it.
    pub const CHARGE_CREATE: usize = 86;
    /// `charge_report(charge, rx, tx)`: a service reports network bytes it
    /// received (`rx`) and sent (`tx`) for the charge's account (needs
    /// `READ` on the charge); they add to `AccountStats::net_rx_bytes` and
    /// `net_tx_bytes` up the account's chain.
    pub const CHARGE_REPORT: usize = 87;

    /// `pci_device_get(root, address) -> h`: the function at
    /// [`pci::address`](super::pci::address) (needs `MANAGE` on the
    /// `PciRoot`); `NotFound` if nothing answers there.
    pub const PCI_DEVICE_GET: usize = 90;
    /// `pci_config_read(h, offset, width) -> value`: `width` 1, 2 or 4
    /// bytes, naturally aligned, within the 4 KiB configuration space.
    pub const PCI_CONFIG_READ: usize = 91;
    /// `pci_config_write(h, offset, width, value)`: refused
    /// (`AccessDenied`) where [`pci`](super::pci) says the kernel keeps the
    /// register.
    pub const PCI_CONFIG_WRITE: usize = 92;
    /// `pci_bar_get(h, bar) -> h`: base address register `bar` (0-5) of a
    /// function (needs `MANAGE`), as an `MmioRegion` or `IoPortRange`.
    /// `NotFound` if the BAR is unused or unassigned; `InvalidArgument` for
    /// a memory BAR smaller than or not aligned to a page.
    pub const PCI_BAR_GET: usize = 93;
    /// `mmio_map(h, perm) -> addr`: maps a whole `MmioRegion` uncached
    /// (`perm` as for `vm_map`, never `EXECUTE`); undone by `vm_unmap`.
    pub const MMIO_MAP: usize = 94;
    /// `ioport_range_create(root, base, len) -> h`: a legacy port range
    /// (needs `MANAGE` on the `PciRoot`). Only the i8042 data (0x60) and
    /// command/status (0x64) ports, one per range.
    pub const IOPORT_RANGE_CREATE: usize = 95;
    /// `ioport_read(h, offset, width) -> value` (`width` 1, 2 or 4).
    pub const IOPORT_READ: usize = 96;
    /// `ioport_write(h, offset, width, value)`.
    pub const IOPORT_WRITE: usize = 97;
    /// `interrupt_bind(h, index) -> h`: on a `PciDevice` (needs `MANAGE`),
    /// its MSI-X table entry `index`; on the `PciRoot` (needs `MANAGE`),
    /// ISA IRQ `index` (only 1 and 12, the i8042's). The `Interrupt` is
    /// `SIGNALED` (and its source masked) when it fires.
    pub const INTERRUPT_BIND: usize = 98;
    /// `interrupt_ack(h)`: clears `SIGNALED` and unmasks the source (needs
    /// `WRITE`).
    pub const INTERRUPT_ACK: usize = 99;
    /// `iommu_domain_create(root) -> h`: an empty DMA address space (needs
    /// `MANAGE` on the `PciRoot`); `NotFound` without a usable IOMMU.
    pub const IOMMU_DOMAIN_CREATE: usize = 100;
    /// `iommu_attach(domain, device)`: the function's DMA goes through the
    /// domain from now on, and it may set its bus master bit (needs
    /// `MANAGE` on both).
    pub const IOMMU_ATTACH: usize = 101;
    /// `dma_buffer_create(domain, size, addr_out) -> h`: a memory object of
    /// `size` bytes (every page present, size fixed), mapped read-write in
    /// the domain; its device address is written to `addr_out` (8 bytes).
    /// Needs `MANAGE` on the domain.
    pub const DMA_BUFFER_CREATE: usize = 102;
    /// `pci_reset(device)`: function level reset of a `PciDevice`
    /// (`MANAGE`); its BARs are restored. `NotFound` if it cannot be reset.
    pub const PCI_RESET: usize = 103;
    /// `reservation_create(control, cpu, budget_ns, period_ns)`: a CPU
    /// reservation (ARCHITECTURE.md §5.2, the Reserved class) on CPU `cpu`
    /// (`MANAGE` on the `SchedControl`). `LimitReached` if the CPU's
    /// reservations would exceed 70% of it; `InvalidArgument` unless
    /// 0 < budget ≤ period and 1 ms ≤ period ≤ 1 s.
    pub const RESERVATION_CREATE: usize = 104;
    /// `thread_reserve(thread, reservation)`: runs `thread` (`MANAGE`; 0 is
    /// the calling thread) in `reservation` (`WRITE`), pinned to its CPU;
    /// reservation 0 returns it to the Fair class. Takes effect the next
    /// time the thread is queued (at once for the calling thread).
    pub const THREAD_RESERVE: usize = 105;
    /// `(mint) -> intent`: a one-shot `Intent` (ARCHITECTURE.md §7.2),
    /// valid for [`INTENT_LIFETIME_NS`](crate::INTENT_LIFETIME_NS).
    pub const INTENT_MINT: usize = 106;
    /// `(grant, h, offset, len) -> h`: a new memory object holding a copy
    /// of `len` bytes of `h` from `offset` (`READ`) that may be executed and
    /// is never writable (needs `MANAGE` on the `ExecGrant`). How installed
    /// programs become runnable (docs/plans/M14.md, D1): only the `store`
    /// service holds the grant. The kernel logs each grant with the bytes'
    /// BLAKE3 hash and the granting process.
    pub const EXEC_GRANT: usize = 107;
    /// `(intent) -> id`: uses up an `Intent` (`READ`) without spawning:
    /// its id, or `AccessDenied` if it was used before or has expired. How
    /// a service checks that a request came from a real key press (the
    /// `store` service's permission approvals, docs/plans/M14.md).
    pub const INTENT_USE: usize = 108;
}

/// Handle rights (ARCHITECTURE.md §6.1).
pub mod rights {
    /// Read state or data.
    pub const READ: u32 = 1 << 0;
    /// Change state or data.
    pub const WRITE: u32 = 1 << 1;
    /// Map into an address space.
    pub const MAP: u32 = 1 << 2;
    /// Map executable.
    pub const EXECUTE: u32 = 1 << 3;
    /// Duplicate the handle.
    pub const DUPLICATE: u32 = 1 << 4;
    /// Send the handle over a channel.
    pub const TRANSFER: u32 = 1 << 5;
    /// Wait on the object's signals.
    pub const WAIT: u32 = 1 << 6;
    /// Set the object's user signals.
    pub const SIGNAL: u32 = 1 << 7;
    /// Manage (limits, kill, create children).
    pub const MANAGE: u32 = 1 << 8;
    /// Read statistics and provenance.
    pub const INSPECT: u32 = 1 << 9;
    /// Every right.
    pub const ALL: u32 = (1 << 10) - 1;
}

/// Signal bits.
pub mod signal {
    /// Event or timer fired (events: user-settable).
    pub const SIGNALED: u32 = 1 << 0;
    /// A channel has a message.
    pub const READABLE: u32 = 1 << 1;
    /// A channel has room for a message.
    pub const WRITABLE: u32 = 1 << 2;
    /// The other end of a channel is closed.
    pub const PEER_CLOSED: u32 = 1 << 3;
    /// A thread or process has exited.
    pub const TERMINATED: u32 = 1 << 4;
    /// Bits `object_signal` may change on events and channels.
    pub const USER: u32 = SIGNALED | (0xFF << 24);
}

/// Object types reported by `handle_info`.
pub mod object_type {
    /// Process.
    pub const PROCESS: u32 = 1;
    /// Thread.
    pub const THREAD: u32 = 2;
    /// Account.
    pub const ACCOUNT: u32 = 3;
    /// Memory object.
    pub const MEMORY: u32 = 4;
    /// Channel endpoint.
    pub const CHANNEL: u32 = 5;
    /// Event.
    pub const EVENT: u32 = 6;
    /// Wait set.
    pub const WAITSET: u32 = 7;
    /// Timer.
    pub const TIMER: u32 = 8;
    /// All of PCI Express configuration space (only `init` gets one).
    pub const PCI_ROOT: u32 = 9;
    /// One PCI function.
    pub const PCI_DEVICE: u32 = 10;
    /// Device registers that can be mapped (a memory BAR).
    pub const MMIO_REGION: u32 = 11;
    /// I/O ports reached through `ioport_read`/`ioport_write`.
    pub const IOPORT_RANGE: u32 = 12;
    /// A bound device interrupt.
    pub const INTERRUPT: u32 = 13;
    /// A DMA address space (IOMMU domain).
    pub const IOMMU_DOMAIN: u32 = 14;
    /// The right to make CPU reservations (only `init` gets one).
    pub const SCHED_CONTROL: u32 = 15;
    /// A CPU reservation: a budget every period on one CPU.
    pub const RESERVATION: u32 = 16;
    /// The right to mint intents (held by the input service).
    pub const INTENT_MINT: u32 = 17;
    /// A one-shot proof that a real input event led to a spawn.
    pub const INTENT: u32 = 18;
    /// The right to bill CPU time to an account (`thread_bill_to`).
    pub const CHARGE: u32 = 19;
    /// The right to make memory executable (held by the `store` service).
    pub const EXEC_GRANT: u32 = 20;
}

/// PCI Express functions (ARCHITECTURE.md §8.2).
///
/// A `PciDevice` handle reads the function's whole configuration space.
/// Writes are allowed to the command and status registers, cache line
/// size, latency timer, interrupt line and the capability area (0x40-0xFF)
/// except the MSI and MSI-X capabilities, which the kernel programs. Writes
/// to the identity and base address registers, to bridges, and to extended
/// configuration space (0x100 and up) are refused, as is setting the bus
/// master bit of a device not attached to an IOMMU domain.
pub mod pci {
    /// Packs a function's address: segment in bits 16-31, bus in 8-15,
    /// device (0-31) in 3-7, function (0-7) in 0-2.
    pub const fn address(segment: u16, bus: u8, device: u8, function: u8) -> u32 {
        ((segment as u32) << 16)
            | ((bus as u32) << 8)
            | (((device & 31) as u32) << 3)
            | (function & 7) as u32
    }

    /// Size of one function's configuration space.
    pub const CONFIG_SIZE: u32 = 4096;
    /// Vendor ID register (16 bits).
    pub const VENDOR_ID: u32 = 0x00;
    /// Device ID register (16 bits).
    pub const DEVICE_ID: u32 = 0x02;
    /// Command register (16 bits).
    pub const COMMAND: u32 = 0x04;
    /// Status register (16 bits).
    pub const STATUS: u32 = 0x06;
    /// Class code (24 bits at 0x09) and revision (8 bits).
    pub const CLASS_REVISION: u32 = 0x08;
    /// Header type (8 bits; bit 7 = multi-function).
    pub const HEADER_TYPE: u32 = 0x0E;
    /// First base address register.
    pub const BAR0: u32 = 0x10;
    /// Offset of the first capability (8 bits).
    pub const CAPABILITIES: u32 = 0x34;
    /// Command bit: respond to memory space accesses.
    pub const COMMAND_MEMORY: u16 = 1 << 1;
    /// Command bit: the function may master the bus (DMA).
    pub const COMMAND_BUS_MASTER: u16 = 1 << 2;
    /// Command bit: legacy INTx interrupts off.
    pub const COMMAND_INTX_DISABLE: u16 = 1 << 10;
    /// MSI-X message control (16 bits at capability + 2): enable bit.
    pub const MSIX_ENABLE: u16 = 1 << 15;
    /// Capability ID of MSI.
    pub const CAP_MSI: u8 = 0x05;
    /// Capability ID of MSI-X.
    pub const CAP_MSIX: u8 = 0x11;
    /// Capability id: PCI Express.
    pub const CAP_PCIE: u8 = 0x10;
}

pub mod appproto;
pub mod audioproto;
pub mod blkproto;
pub mod block;
pub mod controlproto;
pub mod devproto;
pub mod dispproto;
pub mod fsproto;
pub mod inputproto;
pub mod netproto;
pub mod storeproto;
pub mod superproto;
#[cfg(test)]
mod tests;
pub mod usbproto;

/// Handle values no handle table hands out (real values stay below
/// 2^31). A program that lacks a capability uses the matching value to
/// make the call anyway: the kernel refuses it with `AccessDenied` and
/// records the attempt in the process's denials ring, so the refusal is
/// visible in the system's own records, not only in the program.
pub mod absent {
    /// First reserved value.
    pub const FIRST: u32 = 0xFFFF_FF00;
    /// The network capability (a channel to `net`).
    pub const NETWORK: u32 = 0xFFFF_FF01;

    /// Whether `value` is a reserved value.
    pub fn contains(value: u32) -> bool {
        (FIRST..u32::MAX).contains(&value)
    }

    /// The capability a reserved value stands for.
    pub fn name(value: u32) -> Option<&'static str> {
        match value {
            NETWORK => Some("network"),
            _ => None,
        }
    }
}

/// Handles every process starts with (all rights on its own process and
/// account for `init`; spawned processes get what their parent grants).
pub mod startup {
    /// The process itself.
    pub const PROCESS: u32 = 1;
    /// The account the process runs in.
    pub const ACCOUNT: u32 = 2;
    /// The executable memory object the process was started from.
    pub const IMAGE: u32 = 3;
    /// First handle passed by the spawner (`SpawnArgs::handles`, in order).
    pub const FIRST_PASSED: u32 = 4;
    /// `init` only: the `PciRoot` (all of PCI Express configuration space).
    pub const PCI_ROOT: u32 = 4;
    /// `init` only: the `SchedControl` (the right to make CPU reservations).
    pub const SCHED_CONTROL: u32 = 5;
    /// `init` only: the `IntentMint` (the right to mint intents).
    pub const INTENT_MINT: u32 = 6;
    /// `init` only: the `ExecGrant` (the right to make memory executable).
    pub const EXEC_GRANT: u32 = 7;
    /// `init` only, when the image has one: the boot archive (a read-only
    /// memory object in `vros-archive` format).
    pub const BOOT_ARCHIVE: u32 = 8;
}

/// Bits of `init`'s start-up argument, set by the kernel from the boot
/// configuration (test images only).
pub mod init_arg {
    /// Measure wake-ups and CPU use of the idle system for 60 s, then exit.
    pub const IDLE_CHECK: u64 = 1 << 0;
    /// Report the system's memory each minute while the supervisor runs
    /// (`cargo xtask soak`).
    pub const SOAK: u64 = 1 << 1;
}

/// Why a process was started (`ProvenanceRecord::cause`, ARCHITECTURE.md §7.2).
pub mod cause {
    /// Created by the kernel (`init` only).
    pub const BOOT: u32 = 1;
    /// Started by the supervisor from the user's manifest (Milestone 4).
    pub const SERVICE: u32 = 2;
    /// A real input event led to it (Milestone 6).
    pub const USER_INTENT: u32 = 3;
    /// A process started it for its own reasons.
    pub const SPAWNED: u32 = 4;
}

/// Mapping permissions for `vm_map` / `vm_protect`.
pub mod perm {
    /// Readable.
    pub const READ: u64 = 1;
    /// Writable.
    pub const WRITE: u64 = 2;
    /// Executable.
    pub const EXECUTE: u64 = 4;
}

/// Topics for `object_inspect`.
pub mod topic {
    /// Account statistics: [`AccountStats`](super::AccountStats).
    pub const ACCOUNT_STATS: u32 = 1;
    /// A process's recent denials: [`Denial`](super::Denial) records.
    pub const DENIALS: u32 = 2;
    /// A process's provenance: [`ProvenanceRecord`](super::ProvenanceRecord).
    pub const PROVENANCE: u32 = 3;
    /// Processes in an account's subtree: [`ProcessRecord`](super::ProcessRecord)s.
    pub const PROCESSES: u32 = 4;
    /// Whole-system counters (root account only): [`SystemStats`](super::SystemStats).
    pub const SYSTEM: u32 = 5;
    /// A thread's CPU time in ns (8 bytes).
    pub const THREAD_CPU: u32 = 6;
    /// A process's own row: one [`ProcessRecord`](super::ProcessRecord).
    pub const PROCESS: u32 = 7;
    /// CPUs online, on a process handle (8 bytes; std's
    /// `available_parallelism`).
    pub const CPUS: u32 = 8;
    /// What an `MmioRegion` or `IoPortRange` covers: one
    /// [`RegionInfo`](super::RegionInfo).
    pub const REGION: u32 = 9;
    /// DMA the IOMMU blocked for functions attached to an `IommuDomain`
    /// (8 bytes: count).
    pub const DMA_FAULTS: u32 = 10;
    /// A `Reservation`'s settings and record: one [`ReservationStats`](super::ReservationStats).
    pub const RESERVATION: u32 = 11;
    /// Provenance of every process in an account's subtree:
    /// [`ProvenanceRecord`](super::ProvenanceRecord)s.
    pub const PROVENANCES: u32 = 12;
    /// Accounts in an account's subtree that hold a live process, and the
    /// accounts between them and it: [`AccountStats`](super::AccountStats)s,
    /// parents before children (M7: the monitor's grouping by task).
    pub const ACCOUNTS: u32 = 13;
    /// What the bootloader started, on any process handle (M15): one
    /// [`BootRecord`](super::BootRecord).
    pub const BOOT: u32 = 14;
    /// The last times a limit of an account or of one below it refused
    /// something (M18): [`Refusal`](super::Refusal)s, oldest first.
    pub const REFUSALS: u32 = 15;
}

/// Clocks of `clock_get`.
pub mod clock {
    /// Nanoseconds since the kernel started; never goes back.
    pub const MONOTONIC: u64 = 0;
    /// Nanoseconds since 1970-01-01 UTC from the firmware clock read at
    /// boot (M16); 0 when unknown.
    pub const WALL: u64 = 1;
}

/// The system generation this boot started (`topic::BOOT`): the
/// bootloader's choice, passed on unchanged by the kernel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BootRecord {
    /// The generation started, whose packages the store runs; 0 = none
    /// (the rescue system on the boot partition).
    pub generation: u32,
    /// The generation the bootloader fell back from after its second
    /// failed start, 0 if none.
    pub fell_back_from: u32,
    /// `name version` of the base package from the store, zero-padded;
    /// empty = the boot partition's kernel, init and archive.
    pub base: [u8; 32],
}

impl BootRecord {
    /// Encoded size in bytes.
    pub const SIZE: usize = 40;
    /// Nothing known (before the kernel has read its boot information).
    pub const EMPTY: Self = Self {
        generation: 0,
        fell_back_from: 0,
        base: [0; 32],
    };

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        let mut p = Put { out, at: 0 };
        p.u32(self.generation)
            .u32(self.fell_back_from)
            .bytes(&self.base);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let mut g = Get { bytes, at: 0 };
        Self {
            generation: g.u32(),
            fell_back_from: g.u32(),
            base: g.array(),
        }
    }

    /// [`BootRecord::base`] as text.
    pub fn base_str(&self) -> &str {
        text(&self.base)
    }
}

/// An `MmioRegion` or `IoPortRange` (`topic::REGION`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegionInfo {
    /// [`RegionInfo::MEMORY`] or [`RegionInfo::PORTS`].
    pub kind: u32,
    /// [`RegionInfo::PREFETCHABLE`] for a prefetchable memory BAR.
    pub flags: u32,
    /// Physical address or first port.
    pub base: u64,
    /// Length in bytes or ports.
    pub len: u64,
}

impl RegionInfo {
    /// Encoded size in bytes.
    pub const SIZE: usize = 24;
    /// Device memory.
    pub const MEMORY: u32 = 1;
    /// I/O ports.
    pub const PORTS: u32 = 2;
    /// Flag: prefetchable memory.
    pub const PREFETCHABLE: u32 = 1;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..4].copy_from_slice(&self.kind.to_le_bytes());
        out[4..8].copy_from_slice(&self.flags.to_le_bytes());
        out[8..16].copy_from_slice(&self.base.to_le_bytes());
        out[16..24].copy_from_slice(&self.len.to_le_bytes());
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        Self {
            kind: u32_at(bytes, 0),
            flags: u32_at(bytes, 4),
            base: u64_at(bytes, 8),
            len: u64_at(bytes, 16),
        }
    }
}

/// A `Reservation` (`topic::RESERVATION`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReservationStats {
    /// CPU time granted each period, in nanoseconds.
    pub budget_ns: u64,
    /// Period length in nanoseconds.
    pub period_ns: u64,
    /// The CPU it reserves time on.
    pub cpu: u32,
    /// Threads running in it.
    pub threads: u32,
    /// Periods in which a thread ran in it.
    pub periods: u64,
    /// Periods whose budget was used up (its threads then ran as Fair).
    pub overruns: u64,
    /// CPU time used within budgets, in nanoseconds.
    pub used_ns: u64,
}

impl ReservationStats {
    /// Encoded size in bytes.
    pub const SIZE: usize = 48;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..8].copy_from_slice(&self.budget_ns.to_le_bytes());
        out[8..16].copy_from_slice(&self.period_ns.to_le_bytes());
        out[16..20].copy_from_slice(&self.cpu.to_le_bytes());
        out[20..24].copy_from_slice(&self.threads.to_le_bytes());
        out[24..32].copy_from_slice(&self.periods.to_le_bytes());
        out[32..40].copy_from_slice(&self.overruns.to_le_bytes());
        out[40..48].copy_from_slice(&self.used_ns.to_le_bytes());
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        Self {
            budget_ns: u64_at(bytes, 0),
            period_ns: u64_at(bytes, 8),
            cpu: u32_at(bytes, 16),
            threads: u32_at(bytes, 20),
            periods: u64_at(bytes, 24),
            overruns: u64_at(bytes, 32),
            used_ns: u64_at(bytes, 40),
        }
    }
}

/// Errors a system call can return.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The call number does not exist.
    UnknownCall = 1,
    /// A pointer argument is not a valid, mapped user address range.
    BadAddress = 2,
    /// An argument is out of range.
    InvalidArgument = 3,
    /// Text passed to `log_write` is not UTF-8.
    NotUtf8 = 4,
    /// The handle does not exist in the caller's table.
    BadHandle = 5,
    /// The handle lacks a right the call needs.
    AccessDenied = 6,
    /// A memory commit limit (account or system) would be exceeded.
    OutOfMemory = 7,
    /// The deadline passed.
    TimedOut = 8,
    /// The handle refers to the wrong kind of object.
    WrongType = 9,
    /// A count limit (handles, threads, processes, queue) was reached.
    LimitReached = 10,
    /// Nothing to receive yet.
    ShouldWait = 11,
    /// The other end of the channel is closed.
    PeerClosed = 12,
    /// A buffer is too small for the result.
    BufferTooSmall = 13,
    /// The object or entry does not exist.
    NotFound = 14,
    // Services' errors (the kernel never returns these).
    /// The name is taken.
    AlreadyExists = 15,
    /// A path component, or the target, is not a directory.
    NotADirectory = 16,
    /// The target is a directory.
    IsADirectory = 17,
    /// The directory is not empty.
    DirectoryNotEmpty = 18,
    /// No space left on the volume.
    NoSpace = 19,
    /// The filesystem is read-only.
    ReadOnly = 20,
    /// Stored data failed its checksum.
    Corrupt = 21,
    /// The device failed.
    IoError = 22,
    /// Nobody listens at the remote address.
    ConnectionRefused = 23,
    /// The remote end reset the connection.
    ConnectionReset = 24,
    /// The socket is not connected.
    NotConnected = 25,
    /// The local address is already in use.
    AddressInUse = 26,
    /// No route to the host (or the network is not configured).
    HostUnreachable = 27,
}

impl Error {
    const ALL: [Error; 27] = [
        Error::UnknownCall,
        Error::BadAddress,
        Error::InvalidArgument,
        Error::NotUtf8,
        Error::BadHandle,
        Error::AccessDenied,
        Error::OutOfMemory,
        Error::TimedOut,
        Error::WrongType,
        Error::LimitReached,
        Error::ShouldWait,
        Error::PeerClosed,
        Error::BufferTooSmall,
        Error::NotFound,
        Error::AlreadyExists,
        Error::NotADirectory,
        Error::IsADirectory,
        Error::DirectoryNotEmpty,
        Error::NoSpace,
        Error::ReadOnly,
        Error::Corrupt,
        Error::IoError,
        Error::ConnectionRefused,
        Error::ConnectionReset,
        Error::NotConnected,
        Error::AddressInUse,
        Error::HostUnreachable,
    ];

    /// The error's number (1..=27), as std's raw OS error code.
    pub fn code(self) -> i32 {
        self as i32
    }

    /// The error with number `code`.
    pub fn from_code(code: i32) -> Option<Error> {
        Self::ALL.iter().copied().find(|e| *e as i32 == code)
    }

    /// A short description.
    pub fn describe(self) -> &'static str {
        match self {
            Error::UnknownCall => "unknown system call",
            Error::BadAddress => "bad address",
            Error::InvalidArgument => "invalid argument",
            Error::NotUtf8 => "text is not UTF-8",
            Error::BadHandle => "bad handle",
            Error::AccessDenied => "access denied",
            Error::OutOfMemory => "out of memory",
            Error::TimedOut => "timed out",
            Error::WrongType => "wrong object type",
            Error::LimitReached => "account limit reached",
            Error::ShouldWait => "operation would block",
            Error::PeerClosed => "peer closed",
            Error::BufferTooSmall => "buffer too small",
            Error::NotFound => "not found",
            Error::AlreadyExists => "already exists",
            Error::NotADirectory => "not a directory",
            Error::IsADirectory => "is a directory",
            Error::DirectoryNotEmpty => "directory not empty",
            Error::NoSpace => "no space left on the volume",
            Error::ReadOnly => "read-only filesystem",
            Error::Corrupt => "stored data failed its checksum",
            Error::IoError => "device error",
            Error::ConnectionRefused => "connection refused",
            Error::ConnectionReset => "connection reset",
            Error::NotConnected => "not connected",
            Error::AddressInUse => "address in use",
            Error::HostUnreachable => "host unreachable",
        }
    }

    /// Encodes the error as a raw `rax` value.
    pub fn to_raw(self) -> usize {
        (self as usize).wrapping_neg()
    }

    /// Decodes a raw `rax` value.
    pub fn decode(raw: usize) -> Result<usize, Error> {
        if raw as isize >= 0 {
            return Ok(raw);
        }
        let neg = raw.wrapping_neg();
        Err(Self::ALL
            .iter()
            .copied()
            .find(|e| *e as usize == neg)
            .unwrap_or(Error::InvalidArgument))
    }
}

/// States a process can be in.
pub mod state {
    /// Running or ready to run.
    pub const RUNNING: u32 = 1;
    /// Exited; the record is kept until reaped.
    pub const EXITED: u32 = 2;
}

fn u64_at(bytes: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap_or([0; 8]))
}

fn u32_at(bytes: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap_or([0; 4]))
}

/// One entry of `waitset_wait`'s output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitResult {
    /// The key given to `waitset_add`.
    pub key: u64,
    /// Signal bits that were set (within the registered mask).
    pub bits: u32,
}

impl WaitResult {
    /// Encoded size in bytes.
    pub const SIZE: usize = 16;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..8].copy_from_slice(&self.key.to_le_bytes());
        out[8..12].copy_from_slice(&self.bits.to_le_bytes());
        out[12..16].fill(0);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        Self {
            key: u64_at(bytes, 0),
            bits: u32_at(bytes, 8),
        }
    }
}

/// One entry of a process's recent-denials ring (`topic::DENIALS`): a call
/// refused because of a handle (missing, wrong type, or missing rights).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Denial {
    /// When, in nanoseconds since the kernel started.
    pub time_ns: u64,
    /// System call number.
    pub call: u32,
    /// Handle value passed.
    pub handle: u32,
    /// Rights the call needed.
    pub needed: u32,
    /// Rights the handle had (0 if there was no such handle).
    pub held: u32,
    /// The [`Error`] returned, as its positive code.
    pub error: u32,
    /// Object type of the handle (0 if there was no such handle).
    pub object_type: u32,
}

impl Denial {
    /// Encoded size in bytes.
    pub const SIZE: usize = 32;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..8].copy_from_slice(&self.time_ns.to_le_bytes());
        for (i, v) in [
            self.call,
            self.handle,
            self.needed,
            self.held,
            self.error,
            self.object_type,
        ]
        .iter()
        .enumerate()
        {
            out[8 + 4 * i..12 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        Self {
            time_ns: u64_at(bytes, 0),
            call: u32_at(bytes, 8),
            handle: u32_at(bytes, 12),
            needed: u32_at(bytes, 16),
            held: u32_at(bytes, 20),
            error: u32_at(bytes, 24),
            object_type: u32_at(bytes, 28),
        }
    }
}

/// Writes fields into a byte buffer in order (little-endian).
struct Put<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl Put<'_> {
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.out[self.at..self.at + b.len()].copy_from_slice(b);
        self.at += b.len();
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.bytes(&v.to_le_bytes())
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.bytes(&v.to_le_bytes())
    }
}

/// Reads fields from a byte buffer in order (little-endian).
struct Get<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Get<'_> {
    fn array<const N: usize>(&mut self) -> [u8; N] {
        let mut a = [0; N];
        a.copy_from_slice(&self.bytes[self.at..self.at + N]);
        self.at += N;
        a
    }
    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.array())
    }
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.array())
    }
}

fn text(bytes: &[u8]) -> &str {
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..len]).unwrap_or("?")
}

/// One row of the process table (`topic::PROCESSES`, `topic::PROCESS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessRecord {
    /// Process id, never reused within a boot.
    pub pid: u64,
    /// Parent process id (0 for processes created by the kernel).
    pub parent: u64,
    /// Id of the account the process runs in.
    pub account: u64,
    /// Exit code (meaningful once `state` is [`state::EXITED`]).
    pub exit_code: i64,
    /// One of the [`state`] constants.
    pub state: u32,
    /// Privilege level the process runs at (3 for every user process).
    pub cpl: u32,
    /// Process name, UTF-8, zero padded.
    pub name: [u8; 16],
    /// Why it started (a [`cause`] constant, from its provenance).
    pub cause: u32,
    /// CPU time its own threads ran, ns (time serving another process's
    /// call included; billing goes to that caller's account).
    pub cpu_ns: u64,
    /// Bytes of the memory objects it made itself that still exist (its
    /// loaded image and first stack, made by the kernel, not included).
    pub memory: u64,
    /// Times one of its threads was woken from sleep.
    pub wakeups: u64,
}

impl ProcessRecord {
    /// Encoded size in bytes.
    pub const SIZE: usize = 88;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        Put { out, at: 0 }
            .u64(self.pid)
            .u64(self.parent)
            .u64(self.account)
            .u64(self.exit_code as u64)
            .u32(self.state)
            .u32(self.cpl)
            .bytes(&self.name)
            .u32(self.cause)
            .u32(0)
            .u64(self.cpu_ns)
            .u64(self.memory)
            .u64(self.wakeups);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let mut g = Get { bytes, at: 0 };
        Self {
            pid: g.u64(),
            parent: g.u64(),
            account: g.u64(),
            exit_code: g.u64() as i64,
            state: g.u32(),
            cpl: g.u32(),
            name: g.array(),
            cause: g.u32(),
            cpu_ns: {
                g.u32();
                g.u64()
            },
            memory: g.u64(),
            wakeups: g.u64(),
        }
    }

    /// The name as text, without padding.
    pub fn name_str(&self) -> &str {
        text(&self.name)
    }
}

/// An account's limits (`account_set_limits`; also part of
/// [`AccountStats`]). `0` means "no limit" for the budget and every size.
/// Limits apply to the account's whole subtree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccountLimits {
    /// Scheduling weight of the account's threads (1024 = default).
    pub cpu_weight: u64,
    /// CPU quota: at most this much CPU time per period, summed over all
    /// CPUs, in ns (0 = no quota).
    pub cpu_budget_ns: u64,
    /// Quota period in ns (1 ms to 10 s).
    pub cpu_period_ns: u64,
    /// CPUs the account's threads may run on (bit `i` = CPU `i`).
    pub affinity: u64,
    /// Most memory that may be committed, in bytes.
    pub memory_commit: u64,
    /// Most handles held by the account's processes.
    pub handles: u64,
    /// Most live threads.
    pub threads: u64,
    /// Most processes that have not exited.
    pub processes: u64,
    /// Scheduling class of the subtree's Fair threads: [`class::FAIR`] or
    /// [`class::BACKGROUND`] (runs only when no Fair thread is runnable on
    /// that CPU). An ancestor's Background applies below it.
    pub class: u64,
}

/// Scheduling classes for [`AccountLimits::class`] (ARCHITECTURE.md §5.2;
/// Reserved is per thread, through a reservation).
pub mod class {
    pub const FAIR: u64 = 0;
    pub const BACKGROUND: u64 = 1;
}

impl AccountLimits {
    /// Encoded size in bytes.
    pub const SIZE: usize = 72;

    fn put(&self, p: &mut Put<'_>) {
        p.u64(self.cpu_weight)
            .u64(self.cpu_budget_ns)
            .u64(self.cpu_period_ns)
            .u64(self.affinity)
            .u64(self.memory_commit)
            .u64(self.handles)
            .u64(self.threads)
            .u64(self.processes)
            .u64(self.class);
    }

    fn get(g: &mut Get<'_>) -> Self {
        Self {
            cpu_weight: g.u64(),
            cpu_budget_ns: g.u64(),
            cpu_period_ns: g.u64(),
            affinity: g.u64(),
            memory_commit: g.u64(),
            handles: g.u64(),
            threads: g.u64(),
            processes: g.u64(),
            class: g.u64(),
        }
    }

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        self.put(&mut Put { out, at: 0 });
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        Self::get(&mut Get { bytes, at: 0 })
    }
}

/// An account's statistics and limits (`topic::ACCOUNT_STATS`). Counts cover
/// the account's whole subtree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccountStats {
    /// Account id, never reused within a boot.
    pub id: u64,
    /// Parent account id (0 for the root).
    pub parent: u64,
    /// Name, UTF-8, zero padded.
    pub name: [u8; 32],
    /// CPU time used, ns.
    pub cpu_ns: u64,
    /// Times one of its threads was woken from sleep.
    pub wakeups: u64,
    /// Memory committed, bytes.
    pub committed: u64,
    /// Live threads.
    pub threads: u64,
    /// Processes that have not exited.
    pub processes: u64,
    /// Handles held.
    pub handles: u64,
    /// The account's own limits.
    pub limits: AccountLimits,
    /// Paused (`account_suspend`), by itself or an ancestor: 1, else 0.
    pub suspended: u64,
    /// CPU time services spent on this subtree's behalf (`thread_bill_to`
    /// with one of its charges), ns. Included in `cpu_ns`.
    pub billed_cpu_ns: u64,
    /// CPU time this subtree's threads spent working for others (billed
    /// to their charges), ns. Not included in `cpu_ns`.
    pub cpu_for_others_ns: u64,
    /// Network bytes received for this subtree, as reported by the
    /// service that moved them (`charge_report`).
    pub net_rx_bytes: u64,
    /// Network bytes sent for this subtree, likewise.
    pub net_tx_bytes: u64,
}

impl AccountStats {
    /// Encoded size in bytes.
    pub const SIZE: usize = 208;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        let mut p = Put { out, at: 0 };
        p.u64(self.id)
            .u64(self.parent)
            .bytes(&self.name)
            .u64(self.cpu_ns)
            .u64(self.wakeups)
            .u64(self.committed)
            .u64(self.threads)
            .u64(self.processes)
            .u64(self.handles);
        self.limits.put(&mut p);
        p.u64(self.suspended)
            .u64(self.billed_cpu_ns)
            .u64(self.cpu_for_others_ns)
            .u64(self.net_rx_bytes)
            .u64(self.net_tx_bytes);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let mut g = Get { bytes, at: 0 };
        Self {
            id: g.u64(),
            parent: g.u64(),
            name: g.array(),
            cpu_ns: g.u64(),
            wakeups: g.u64(),
            committed: g.u64(),
            threads: g.u64(),
            processes: g.u64(),
            handles: g.u64(),
            limits: AccountLimits::get(&mut g),
            suspended: g.u64(),
            billed_cpu_ns: g.u64(),
            cpu_for_others_ns: g.u64(),
            net_rx_bytes: g.u64(),
            net_tx_bytes: g.u64(),
        }
    }

    /// The name as text, without padding.
    pub fn name_str(&self) -> &str {
        text(&self.name)
    }
}

/// Most bytes of a spawn reason.
pub const REASON_MAX: usize = 128;

/// A process's provenance record (`topic::PROVENANCE`, ARCHITECTURE.md
/// §7.2). Everything but `reason` is stamped by the kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProvenanceRecord {
    /// Process id.
    pub pid: u64,
    /// Parent process id (0: the kernel).
    pub parent: u64,
    /// Account the process was started in.
    pub account: u64,
    /// BLAKE3 hash of the executable's bytes.
    pub image: [u8; 32],
    /// Length of the executable in bytes.
    pub image_len: u64,
    /// When it started, ns since the kernel started.
    pub started_ns: u64,
    /// One of the [`cause`] constants.
    pub cause: u32,
    /// Bytes of `reason` in use.
    pub reason_len: u32,
    /// Free text from the spawner: a claim, not checked by the kernel.
    pub reason: [u8; REASON_MAX],
    /// With [`cause::USER_INTENT`]: the intent's id (unique in a boot).
    pub intent: u64,
}

impl ProvenanceRecord {
    /// Encoded size in bytes.
    pub const SIZE: usize = 216;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        Put { out, at: 0 }
            .u64(self.pid)
            .u64(self.parent)
            .u64(self.account)
            .bytes(&self.image)
            .u64(self.image_len)
            .u64(self.started_ns)
            .u32(self.cause)
            .u32(self.reason_len)
            .bytes(&self.reason)
            .u64(self.intent);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let mut g = Get { bytes, at: 0 };
        Self {
            pid: g.u64(),
            parent: g.u64(),
            account: g.u64(),
            image: g.array(),
            image_len: g.u64(),
            started_ns: g.u64(),
            cause: g.u32(),
            reason_len: g.u32(),
            reason: g.array(),
            intent: g.u64(),
        }
    }

    /// The reason as text.
    pub fn reason_str(&self) -> &str {
        let len = (self.reason_len as usize).min(REASON_MAX);
        core::str::from_utf8(&self.reason[..len]).unwrap_or("?")
    }
}

/// What an account's limit refused (`topic::REFUSALS`): which account's
/// limit, of what, and how far past it the request would have gone. A
/// repeat of the entry before it (same account and kind) is counted there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Refusal {
    /// When (the last time, if `count` is more than 1), ns since the
    /// kernel started.
    pub time_ns: u64,
    /// The account whose limit it was.
    pub account: u64,
    /// One of the [`refused`] constants.
    pub kind: u32,
    /// Times in a row.
    pub count: u32,
    /// The limit (bytes, or a count).
    pub limit: u64,
    /// What the use would have become.
    pub wanted: u64,
    /// The account's name, UTF-8, zero padded.
    pub name: [u8; 32],
}

/// What a [`Refusal`] was about.
pub mod refused {
    pub const MEMORY: u32 = 1;
    pub const HANDLES: u32 = 2;
    pub const THREADS: u32 = 3;
    pub const PROCESSES: u32 = 4;
}

impl Refusal {
    /// Encoded size in bytes.
    pub const SIZE: usize = 72;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        Put { out, at: 0 }
            .u64(self.time_ns)
            .u64(self.account)
            .u32(self.kind)
            .u32(self.count)
            .u64(self.limit)
            .u64(self.wanted)
            .bytes(&self.name);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let mut g = Get { bytes, at: 0 };
        Self {
            time_ns: g.u64(),
            account: g.u64(),
            kind: g.u32(),
            count: g.u32(),
            limit: g.u64(),
            wanted: g.u64(),
            name: g.array(),
        }
    }

    /// The account's name as text, without padding.
    pub fn name_str(&self) -> &str {
        text(&self.name)
    }
}

/// Whole-system counters (`topic::SYSTEM`, on the root account only).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemStats {
    /// ns since the kernel started.
    pub uptime_ns: u64,
    /// CPUs online.
    pub cpus: u64,
    /// RAM managed by the kernel, bytes.
    pub memory_total: u64,
    /// RAM not allocated, bytes.
    pub memory_free: u64,
    /// System-wide commit limit, bytes.
    pub commit_limit: u64,
    /// Memory committed, bytes.
    pub committed: u64,
    /// Processes that have not exited.
    pub processes: u64,
    /// Live threads (user and kernel).
    pub threads: u64,
    /// Timer and wake-up interrupts taken by all CPUs.
    pub interrupts: u64,
    /// Thread wake-ups from sleep.
    pub wakeups: u64,
    /// RAM the kernel itself uses, bytes: frames in use that user space
    /// does not hold, plus the frame allocator's metadata.
    pub kernel_bytes: u64,
}

impl SystemStats {
    /// Encoded size in bytes.
    pub const SIZE: usize = 88;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        let mut p = Put { out, at: 0 };
        for v in [
            self.uptime_ns,
            self.cpus,
            self.memory_total,
            self.memory_free,
            self.commit_limit,
            self.committed,
            self.processes,
            self.threads,
            self.interrupts,
            self.wakeups,
            self.kernel_bytes,
        ] {
            p.u64(v);
        }
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let mut g = Get { bytes, at: 0 };
        Self {
            uptime_ns: g.u64(),
            cpus: g.u64(),
            memory_total: g.u64(),
            memory_free: g.u64(),
            commit_limit: g.u64(),
            committed: g.u64(),
            processes: g.u64(),
            threads: g.u64(),
            interrupts: g.u64(),
            wakeups: g.u64(),
            kernel_bytes: g.u64(),
        }
    }
}

/// Most handles one `process_spawn` passes.
pub const SPAWN_HANDLES_MAX: usize = 16;

/// Arguments of `process_spawn`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpawnArgs {
    /// Executable memory object (needs `READ | EXECUTE`).
    pub image: u32,
    /// Account to start the process in (needs `MANAGE`).
    pub account: u32,
    /// Bytes of the memory object that form the executable.
    pub image_len: u64,
    /// Value of `rdi` when the first thread starts.
    pub arg: u64,
    /// Process name, UTF-8, zero padded.
    pub name: [u8; 16],
    /// Bytes of `reason` in use.
    pub reason_len: u32,
    /// Entries of `handles` in use.
    pub handle_count: u32,
    /// Why it is started, in the spawner's words (shown as a claim).
    pub reason: [u8; REASON_MAX],
    /// Handles to pass (each needs `TRANSFER`) and the rights the new
    /// process gets on them (a subset of the handle's). The spawner keeps
    /// its own handles.
    pub handles: [(u32, u32); SPAWN_HANDLES_MAX],
    /// An `Intent` (0: none): the spawn is `cause::USER_INTENT` and uses
    /// it up; a used or expired intent makes the spawn fail.
    pub intent: u32,
}

impl SpawnArgs {
    /// Encoded size in bytes.
    pub const SIZE: usize = 312;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        let mut p = Put { out, at: 0 };
        p.u32(self.image)
            .u32(self.account)
            .u64(self.image_len)
            .u64(self.arg)
            .bytes(&self.name)
            .u32(self.reason_len)
            .u32(self.handle_count)
            .bytes(&self.reason);
        for (h, r) in self.handles {
            p.u32(h).u32(r);
        }
        p.u32(self.intent).u32(0);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let mut g = Get { bytes, at: 0 };
        let mut a = Self {
            image: g.u32(),
            account: g.u32(),
            image_len: g.u64(),
            arg: g.u64(),
            name: g.array(),
            reason_len: g.u32(),
            handle_count: g.u32(),
            reason: g.array(),
            handles: [(0, 0); SPAWN_HANDLES_MAX],
            intent: 0,
        };
        for slot in &mut a.handles {
            *slot = (g.u32(), g.u32());
        }
        a.intent = g.u32();
        a
    }
}

/// How long an `Intent` stays usable after it is minted (ARCHITECTURE.md
/// §7.2: "a couple of seconds").
pub const INTENT_LIFETIME_NS: u64 = 2_000_000_000;

/// Most bytes one `random_get` call fills.
pub const RANDOM_MAX: usize = 65536;

/// Largest message: bytes.
pub const MESSAGE_BYTES_MAX: usize = 65536;
/// Largest message: handles.
pub const MESSAGE_HANDLES_MAX: usize = 64;

/// Arguments of `channel_send`, `channel_recv` and `channel_call`, read
/// from user memory; the output fields are written back by `channel_recv`
/// and `channel_call`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MessageArgs {
    /// Byte buffer.
    pub bytes: u64,
    /// Bytes to send.
    pub bytes_len: u32,
    /// Room for received bytes.
    pub bytes_cap: u32,
    /// Handle buffer (`u32` values).
    pub handles: u64,
    /// Handles to send.
    pub handles_len: u32,
    /// Room for received handles.
    pub handles_cap: u32,
    /// Sending: the `call_id` of the call this message answers (0: none).
    pub reply_to: u64,
    /// Out: non-zero if the message is a call; reply with this as `reply_to`.
    pub call_id: u64,
    /// Out: process id of the sender (stamped by the kernel).
    pub sender_pid: u64,
    /// Out: account id of the sender (stamped by the kernel).
    pub sender_account: u64,
    /// Out: bytes in the message (also on `BufferTooSmall`).
    pub actual_bytes: u32,
    /// Out: handles in the message (also on `BufferTooSmall`).
    pub actual_handles: u32,
}

impl MessageArgs {
    /// Encoded size in bytes.
    pub const SIZE: usize = 72;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        Put { out, at: 0 }
            .u64(self.bytes)
            .u32(self.bytes_len)
            .u32(self.bytes_cap)
            .u64(self.handles)
            .u32(self.handles_len)
            .u32(self.handles_cap)
            .u64(self.reply_to)
            .u64(self.call_id)
            .u64(self.sender_pid)
            .u64(self.sender_account)
            .u32(self.actual_bytes)
            .u32(self.actual_handles);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let mut g = Get { bytes, at: 0 };
        Self {
            bytes: g.u64(),
            bytes_len: g.u32(),
            bytes_cap: g.u32(),
            handles: g.u64(),
            handles_len: g.u32(),
            handles_cap: g.u32(),
            reply_to: g.u64(),
            call_id: g.u64(),
            sender_pid: g.u64(),
            sender_account: g.u64(),
            actual_bytes: g.u32(),
            actual_handles: g.u32(),
        }
    }
}
