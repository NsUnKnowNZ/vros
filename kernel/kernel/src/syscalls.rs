//! System call handlers (ARCHITECTURE.md §6.2; Milestone 1 subset).

use crate::kprintln;
use crate::log::{self, Source};
use crate::process;
use vros_abi::{Error, ProcessRecord, nr};
use vros_keel::syscall::Call;
use vros_keel::{clock, cpu, interrupts, qemu, serial, user};

/// Longest text accepted by one `log_write`.
const MAX_LOG_WRITE: usize = 4096;
/// Most records returned by one `process_list`.
const MAX_RECORDS: usize = 64;

/// Registers the handler with `keel`.
pub fn install() {
    vros_keel::syscall::set_handler(handle);
}

fn handle(call: Call) -> u64 {
    let result = match call.nr as usize {
        nr::LOG_WRITE => log_write(call.args[0], call.args[1]),
        nr::CLOCK_GET => Ok(clock::now_ns() as usize),
        nr::PROCESS_LIST => process_list(call.args[0], call.args[1]),
        nr::PROCESS_EXIT => process_exit(call.args[0] as i64),
        _ => Err(Error::UnknownCall),
    };
    match result {
        Ok(value) => value as u64,
        Err(e) => e.to_raw() as u64,
    }
}

fn log_write(ptr: u64, len: u64) -> Result<usize, Error> {
    let len = usize::try_from(len).map_err(|_| Error::InvalidArgument)?;
    if len > MAX_LOG_WRITE {
        return Err(Error::InvalidArgument);
    }
    let mut buf = [0u8; MAX_LOG_WRITE];
    user::read(ptr, &mut buf[..len]).map_err(|_| Error::BadAddress)?;
    let text = core::str::from_utf8(&buf[..len]).map_err(|_| Error::NotUtf8)?;
    log::write(Source::User, format_args!("{text}"));
    Ok(len)
}

fn process_list(ptr: u64, capacity: u64) -> Result<usize, Error> {
    let capacity = usize::try_from(capacity)
        .map_err(|_| Error::InvalidArgument)?
        .min(MAX_RECORDS);
    let records = process::records();
    let mut bytes = [0u8; MAX_RECORDS * ProcessRecord::SIZE];
    let count = records.len().min(capacity);
    for (record, chunk) in records
        .iter()
        .take(count)
        .zip(bytes.as_chunks_mut::<{ ProcessRecord::SIZE }>().0)
    {
        record.encode(chunk);
    }
    user::write(ptr, &bytes[..count * ProcessRecord::SIZE]).map_err(|_| Error::BadAddress)?;
    Ok(records.len())
}

fn process_exit(code: i64) -> ! {
    process::mark_exited(process::CURRENT_PID, code);
    let ms = clock::now_ns() / 1_000_000;
    kprintln!("kernel: init exited (code {code})");
    kprintln!("kernel: timer ticks={} in {ms} ms", interrupts::ticks());
    if qemu::is_test_image() {
        // The harness takes its screenshot, then sends a byte. If the byte never
        // arrives (e.g. a host where QEMU's stdin is not wired up), exit anyway.
        kprintln!("kernel: test image: waiting for the harness");
        if serial::read_byte_timeout(10_000_000_000).is_none() {
            kprintln!("kernel: no reply from the harness after 10 s; exiting");
        }
        qemu::exit(code == 0);
        cpu::halt_forever();
    }
    kprintln!("kernel: nothing left to run; idle");
    cpu::idle_forever()
}
