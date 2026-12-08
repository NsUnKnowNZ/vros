//! The process table and loading of `init` (Milestone 1: one process).

use alloc::vec::Vec;
use vros_abi::{ProcessRecord, state};
use vros_bootinfo::BootInfo;
use vros_elf::{Elf, flags};
use vros_keel::sync::SpinLock;
use vros_keel::user::{Perms, UserSpace};

/// Where the user stack ends (exclusive) and how big it is.
const USER_STACK_TOP: u64 = 0x0000_7FFF_FFFF_0000;
const USER_STACK_PAGES: u64 = 16;

/// One entry of the process table.
#[derive(Clone, Copy, Debug)]
pub struct Process {
    /// Process id (never reused within a boot).
    pub pid: u64,
    /// Parent pid; 0 means "started by the kernel".
    pub parent: u64,
    /// `vros_abi::state` value.
    pub state: u32,
    /// Exit code once exited.
    pub exit_code: i64,
    /// Name, zero padded.
    pub name: [u8; 16],
}

static TABLE: SpinLock<Vec<Process>> = SpinLock::new(Vec::new());

/// The pid of the process currently running (only `init` in Milestone 1).
pub const CURRENT_PID: u64 = 1;

/// Loads the `init` image the bootloader provided into a fresh address space
/// and records it in the process table. Returns the space, entry point and
/// initial stack pointer.
pub fn load_init(info: &BootInfo) -> Result<(UserSpace, u64, u64), &'static str> {
    let image = vros_keel::user::boot_file(info, info.init_phys, info.init_len)
        .ok_or("init image is not in boot memory")?;
    let elf = Elf::parse(image).map_err(|_| "init is not a valid ELF executable")?;
    let mut space = UserSpace::new().map_err(|_| "out of memory")?;
    for seg in elf.segments() {
        let seg = seg.map_err(|_| "init has a malformed segment")?;
        let start = seg.vaddr & !0xFFF;
        let end = (seg.vaddr + seg.mem_size).next_multiple_of(4096);
        let perms = Perms {
            write: seg.flags & flags::W != 0,
            exec: seg.flags & flags::X != 0,
        };
        space
            .map_zeroed(start, (end - start) / 4096, perms)
            .map_err(|_| "init segment cannot be mapped (overlap, W+X, or bad address)")?;
        space
            .write(seg.vaddr, seg.data)
            .map_err(|_| "cannot copy init segment")?;
    }
    let stack_base = USER_STACK_TOP - USER_STACK_PAGES * 4096;
    space
        .map_zeroed(
            stack_base,
            USER_STACK_PAGES,
            Perms {
                write: true,
                exec: false,
            },
        )
        .map_err(|_| "cannot map init stack")?;

    let mut name = [0; 16];
    name[..4].copy_from_slice(b"init");
    TABLE.lock().push(Process {
        pid: CURRENT_PID,
        parent: 0,
        state: state::RUNNING,
        exit_code: 0,
        name,
    });
    // Process entry ABI: rsp ≡ 8 (mod 16) at the entry point, as if it had been
    // called, so `_start` can be an ordinary `extern "C"` function.
    Ok((space, elf.entry, USER_STACK_TOP - 8))
}

/// Snapshot of the table as ABI records.
pub fn records() -> Vec<ProcessRecord> {
    TABLE
        .lock()
        .iter()
        .map(|p| ProcessRecord {
            pid: p.pid,
            parent: p.parent,
            state: p.state,
            cpl: 3,
            name: p.name,
        })
        .collect()
}

/// Marks `pid` as exited.
pub fn mark_exited(pid: u64, code: i64) {
    if let Some(p) = TABLE.lock().iter_mut().find(|p| p.pid == pid) {
        p.state = state::EXITED;
        p.exit_code = code;
    }
}
