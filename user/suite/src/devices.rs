//! PCI configuration access through `PciRoot` and `PciDevice` (M4 step 2).

use crate::{Ctx, Outcome, ms_from_now, ok_or};
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::{Error, RegionInfo, nr, object_type, pci, perm, rights, signal, startup};
use vros_virtio::{Part, Queue, Transport};

/// The first function on bus 0 with this vendor and device ID.
fn find(root: Handle, vendor: u16, device: u16) -> Result<Handle, &'static str> {
    // The harness's devices sit on bus 0 or behind a root port on bus 1.
    for (bus, slot) in (0..2).flat_map(|b| (0..32).map(move |s| (b, s))) {
        let Ok(d) = sys::pci_device_get(root, pci::address(0, bus, slot, 0)) else {
            continue;
        };
        let id = ok_or(
            sys::pci_config_read(d, pci::VENDOR_ID, 4),
            "cannot read IDs",
        )?;
        if id == u32::from(vendor) | u32::from(device) << 16 {
            return Ok(d);
        }
        ok_or(sys::handle_close(d), "close failed")?;
    }
    Err("device not found on bus 0 or 1")
}

/// Offset of capability `id`, if the function has it.
fn capability(d: Handle, id: u8) -> Result<Option<u32>, &'static str> {
    let mut at = ok_or(sys::pci_config_read(d, pci::CAPABILITIES, 1), "read failed")? & 0xFC;
    for _ in 0..48 {
        if at < 0x40 {
            break;
        }
        let header = ok_or(sys::pci_config_read(d, at, 2), "read failed")?;
        if header & 0xFF == u32::from(id) {
            return Ok(Some(at));
        }
        at = (header >> 8) & 0xFC;
    }
    Ok(None)
}

pub fn pci_config_access(cx: &mut Ctx) -> Outcome {
    let root = startup::PCI_ROOT;
    let (kind, _) = ok_or(sys::handle_info(root), "no PCI root handle")?;
    if kind != object_type::PCI_ROOT {
        return Err("start-up PCI root handle has the wrong type");
    }
    // The q35 host bridge is 00:00.0 and has one function.
    let host = ok_or(
        sys::pci_device_get(root, pci::address(0, 0, 0, 0)),
        "no host bridge",
    )?;
    let (kind, _) = ok_or(sys::handle_info(host), "handle_info failed")?;
    if kind != object_type::PCI_DEVICE
        || sys::pci_config_read(host, pci::VENDOR_ID, 2) != Ok(0x8086)
    {
        return Err("00:00.0 is not an Intel host bridge");
    }
    if sys::pci_device_get(root, pci::address(0, 0, 0, 7)) != Err(Error::NotFound)
        || sys::pci_device_get(root, pci::address(1, 0, 0, 0)) != Err(Error::NotFound)
    {
        return Err("an absent function or segment was found");
    }
    // virtio-blk (modern) and virtio-input, as the harness configures them.
    let blk = find(root, 0x1AF4, 0x1042)?;
    let input = find(root, 0x1AF4, 0x1052)?;
    let class = ok_or(
        sys::pci_config_read(blk, pci::CLASS_REVISION, 4),
        "read failed",
    )?;
    if class >> 16 != 0x0100 {
        return Err("virtio-blk is not a mass storage controller");
    }
    // Bad accesses.
    for (offset, width) in [(4096, 1), (4094, 4), (1, 2), (2, 4), (0, 3), (0, 8)] {
        if sys::pci_config_read(blk, offset, width) != Err(Error::InvalidArgument) {
            return Err("a bad configuration read was accepted");
        }
    }
    // Registers the driver may write: command (without bus master),
    // interrupt line.
    let command = ok_or(sys::pci_config_read(blk, pci::COMMAND, 2), "read failed")?;
    if command & u32::from(pci::COMMAND_BUS_MASTER) != 0 {
        return Err("bus mastering is on before any IOMMU domain");
    }
    ok_or(
        sys::pci_config_write(
            blk,
            pci::COMMAND,
            2,
            command | u32::from(pci::COMMAND_MEMORY),
        ),
        "command register write refused",
    )?;
    let line = ok_or(sys::pci_config_read(blk, 0x3C, 1), "read failed")?;
    ok_or(
        sys::pci_config_write(blk, 0x3C, 1, line),
        "interrupt line write refused",
    )?;
    // Registers the kernel keeps.
    let msix = capability(blk, pci::CAP_MSIX)?.ok_or("virtio-blk has no MSI-X capability")?;
    for (offset, width, value) in [
        (
            pci::COMMAND,
            2,
            command | u32::from(pci::COMMAND_BUS_MASTER),
        ),
        (pci::VENDOR_ID, 2, 0x1234),
        (pci::BAR0, 4, 0xFFFF_FFFF),
        (msix + 2, 2, 0x8000),
        (0x100, 4, 0),
    ] {
        cx.denied(
            sys::pci_config_write(blk, offset, width, value),
            nr::PCI_CONFIG_WRITE,
            blk,
            Error::AccessDenied,
        )?;
    }
    if ok_or(sys::pci_config_read(blk, pci::BAR0 + 4, 4), "read failed")? == 0xFFFF_FFFF {
        return Err("a refused write reached the device");
    }
    // Rights and types.
    let read_only = ok_or(
        sys::handle_duplicate(root, rights::READ),
        "duplicate failed",
    )?;
    cx.denied(
        sys::pci_device_get(read_only, pci::address(0, 0, 0, 0)),
        nr::PCI_DEVICE_GET,
        read_only,
        Error::AccessDenied,
    )?;
    cx.denied(
        sys::pci_config_read(read_only, 0, 4),
        nr::PCI_CONFIG_READ,
        read_only,
        Error::WrongType,
    )?;
    for h in [read_only, input, blk, host] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

/// The virtio PCI capability of `cfg_type` (1 = common configuration):
/// (BAR, offset in it).
fn virtio_cap(d: Handle, cfg_type: u8) -> Result<(u32, u32), &'static str> {
    let mut at = ok_or(sys::pci_config_read(d, pci::CAPABILITIES, 1), "read failed")? & 0xFC;
    for _ in 0..48 {
        if at < 0x40 {
            break;
        }
        let header = ok_or(sys::pci_config_read(d, at, 4), "read failed")?;
        if header & 0xFF == 0x09 && (header >> 24) as u8 == cfg_type {
            let bar = ok_or(sys::pci_config_read(d, at + 4, 1), "read failed")?;
            let offset = ok_or(sys::pci_config_read(d, at + 8, 4), "read failed")?;
            return Ok((bar, offset));
        }
        at = (header >> 8) & 0xFC;
    }
    Err("no virtio capability of that type")
}

pub fn bars_and_ports(cx: &mut Ctx) -> Outcome {
    let root = startup::PCI_ROOT;
    let blk = find(root, 0x1AF4, 0x1042)?;
    let command = ok_or(sys::pci_config_read(blk, pci::COMMAND, 2), "read failed")?;
    ok_or(
        sys::pci_config_write(
            blk,
            pci::COMMAND,
            2,
            command | u32::from(pci::COMMAND_MEMORY),
        ),
        "cannot enable memory decoding",
    )?;
    let (bar, offset) = virtio_cap(blk, 1)?;
    let region = ok_or(sys::pci_bar_get(blk, bar), "pci_bar_get failed")?;
    let (kind, _) = ok_or(sys::handle_info(region), "handle_info failed")?;
    let info = ok_or(sys::region_info(region), "region_info failed")?;
    if kind != object_type::MMIO_REGION
        || info.kind != RegionInfo::MEMORY
        || info.len < u64::from(offset) + 0x38
        || info.len % 4096 != 0
    {
        return Err("the virtio BAR is not a usable memory region");
    }
    if sys::pci_bar_get(blk, 6) != Err(Error::InvalidArgument) {
        return Err("BAR 6 was accepted");
    }
    let host = ok_or(
        sys::pci_device_get(root, pci::address(0, 0, 0, 0)),
        "no host bridge",
    )?;
    if sys::pci_bar_get(host, 0) != Err(Error::NotFound) {
        return Err("the host bridge has a BAR 0");
    }
    // Map it and talk to the device: select the high feature word, whose
    // bit 0 (VIRTIO_F_VERSION_1) a modern device always offers.
    if sys::mmio_map(region, perm::READ | perm::EXECUTE).is_ok() {
        return Err("device registers were mapped executable");
    }
    let regs = ok_or(
        sys::mmio_map(region, perm::READ | perm::WRITE),
        "mmio_map failed",
    )?;
    let common = offset as usize;
    let queues = regs.read::<u16>(common + 0x12).unwrap_or(0);
    regs.write::<u32>(common, 1);
    let high = regs.read::<u32>(common + 4).unwrap_or(0);
    let select = regs.read::<u32>(common).unwrap_or(0);
    regs.write::<u32>(common, 0);
    if queues == 0 || select != 1 || high & 1 == 0 {
        return Err("virtio common configuration does not answer through the mapping");
    }
    ok_or(regs.unmap(), "unmap failed")?;
    let read_only = ok_or(
        sys::handle_duplicate(region, rights::READ | rights::MAP | rights::INSPECT),
        "duplicate failed",
    )?;
    cx.denied(
        sys::mmio_map(read_only, perm::READ | perm::WRITE),
        nr::MMIO_MAP,
        read_only,
        Error::AccessDenied,
    )?;
    let regs = ok_or(sys::mmio_map(read_only, perm::READ), "read-only map failed")?;
    if regs.read::<u16>(common + 0x12) != Some(queues) {
        return Err("read-only mapping reads differently");
    }
    ok_or(regs.unmap(), "unmap failed")?;
    // Legacy ports: the i8042 status port reads; others are refused.
    let status = ok_or(
        sys::ioport_range_create(root, 0x64, 1),
        "no i8042 status port",
    )?;
    ok_or(sys::ioport_read(status, 0, 1), "i8042 status read failed")?;
    if sys::ioport_read(status, 0, 2) != Err(Error::InvalidArgument)
        || sys::ioport_read(status, 1, 1) != Err(Error::InvalidArgument)
    {
        return Err("a port outside the range was accepted");
    }
    cx.denied(
        sys::ioport_range_create(root, 0x61, 1),
        nr::IOPORT_RANGE_CREATE,
        root,
        Error::AccessDenied,
    )?;
    for h in [status, read_only, region, host, blk] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

/// Waits (polling, at most ~100 ms) until the i8042 status matches.
fn i8042_wait(status: Handle, mask: u32, want: u32) -> Outcome {
    let end = vros_rt::clock_ns() + 100_000_000;
    while vros_rt::clock_ns() < end {
        if ok_or(sys::ioport_read(status, 0, 1), "status read failed")? & mask == want {
            return Ok(());
        }
    }
    Err("the i8042 did not become ready")
}

/// Sends an i8042 command, optionally with a data byte.
fn i8042_command(status: Handle, data: Handle, command: u32, arg: Option<u32>) -> Outcome {
    i8042_wait(status, 2, 0)?;
    ok_or(
        sys::ioport_write(status, 0, 1, command),
        "command write failed",
    )?;
    if let Some(arg) = arg {
        i8042_wait(status, 2, 0)?;
        ok_or(sys::ioport_write(data, 0, 1, arg), "data write failed")?;
    }
    Ok(())
}

/// Reads the next i8042 output byte.
fn i8042_read(status: Handle, data: Handle) -> Result<u32, &'static str> {
    i8042_wait(status, 1, 1)?;
    ok_or(sys::ioport_read(data, 0, 1), "data read failed")
}

fn i8042_drain(status: Handle, data: Handle) -> Outcome {
    for _ in 0..64 {
        if ok_or(sys::ioport_read(status, 0, 1), "status read failed")? & 1 == 0 {
            return Ok(());
        }
        ok_or(sys::ioport_read(data, 0, 1), "data read failed")?;
    }
    Err("the i8042 output buffer does not drain")
}

pub fn interrupts(cx: &mut Ctx) -> Outcome {
    let root = startup::PCI_ROOT;
    // Legacy: ISA IRQ 1 through the I/O APIC, raised by the i8042's
    // "write keyboard output buffer" command.
    let status = ok_or(
        sys::ioport_range_create(root, 0x64, 1),
        "no i8042 status port",
    )?;
    let data = ok_or(
        sys::ioport_range_create(root, 0x60, 1),
        "no i8042 data port",
    )?;
    let irq1 = ok_or(sys::interrupt_bind(root, 1), "cannot bind IRQ 1")?;
    let (kind, _) = ok_or(sys::handle_info(irq1), "handle_info failed")?;
    if kind != object_type::INTERRUPT {
        return Err("interrupt_bind did not return an Interrupt");
    }
    if sys::interrupt_bind(root, 1) != Err(Error::InvalidArgument) {
        return Err("IRQ 1 was bound twice");
    }
    cx.denied(
        sys::interrupt_bind(root, 4),
        nr::INTERRUPT_BIND,
        root,
        Error::AccessDenied,
    )?;
    i8042_drain(status, data)?;
    i8042_command(status, data, 0x20, None)?;
    let config = i8042_read(status, data)?;
    i8042_command(status, data, 0x60, Some(config | 1))?;
    // Bytes drained here may have raised IRQ 1 already; under TCG its
    // handler can run a while later. Let such stragglers arrive and
    // acknowledge them before the interrupt the test counts.
    for _ in 0..10 {
        i8042_drain(status, data)?;
        ok_or(sys::interrupt_ack(irq1), "ack failed")?;
        if sys::object_wait_one(irq1, signal::SIGNALED, ms_from_now(20)).is_err() {
            break;
        }
    }
    i8042_command(status, data, 0xD2, Some(0xAB))?;
    let fired = sys::object_wait_one(irq1, signal::SIGNALED, ms_from_now(1000));
    let byte = i8042_read(status, data);
    ok_or(sys::interrupt_ack(irq1), "ack failed")?;
    let after_ack = sys::object_wait_one(irq1, signal::SIGNALED, ms_from_now(5));
    i8042_command(status, data, 0x60, Some(config))?;
    i8042_drain(status, data)?;
    if fired.is_err() {
        return Err("IRQ 1 did not fire");
    }
    if byte? != 0xAB {
        return Err("the i8042 returned another byte");
    }
    if after_ack != Err(Error::TimedOut) {
        return Err("acknowledged interrupt still signaled");
    }
    // MSI-X: entries of virtio-blk.
    let blk = find(root, 0x1AF4, 0x1042)?;
    let msix = capability(blk, pci::CAP_MSIX)?.ok_or("virtio-blk has no MSI-X")?;
    let v0 = ok_or(sys::interrupt_bind(blk, 0), "cannot bind MSI-X entry 0")?;
    let control = ok_or(sys::pci_config_read(blk, msix + 2, 2), "read failed")?;
    let command = ok_or(sys::pci_config_read(blk, pci::COMMAND, 2), "read failed")?;
    if control & u32::from(pci::MSIX_ENABLE) == 0
        || command & u32::from(pci::COMMAND_INTX_DISABLE) == 0
    {
        return Err("binding did not turn MSI-X on and INTx off");
    }
    let entries = (control & 0x7FF) + 1;
    if sys::interrupt_bind(blk, 0) != Err(Error::InvalidArgument)
        || sys::interrupt_bind(blk, entries) != Err(Error::InvalidArgument)
    {
        return Err("a bound or missing MSI-X entry was accepted");
    }
    if sys::object_wait_one(v0, signal::SIGNALED, ms_from_now(1)) != Err(Error::TimedOut) {
        return Err("an idle MSI-X interrupt is signaled");
    }
    ok_or(sys::interrupt_ack(v0), "ack failed")?;
    ok_or(sys::handle_close(v0), "close failed")?;
    let v0 = ok_or(sys::interrupt_bind(blk, 0), "entry 0 not free after close")?;
    // The MSI-X table's BAR holds nothing else on virtio-blk: the kernel's.
    let table_bar = ok_or(sys::pci_config_read(blk, msix + 4, 4), "read failed")? & 7;
    cx.denied(
        sys::pci_bar_get(blk, table_bar),
        nr::PCI_BAR_GET,
        blk,
        Error::AccessDenied,
    )?;
    for h in [v0, blk, irq1, data, status] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

/// Reads one sector of the data disk through virtio-blk; returns the first
/// 8 bytes (the sector's LBA, as the harness wrote it).
fn blk_read(
    transport: &Transport,
    queue: &mut Queue,
    irq: Handle,
    buf: &Registers,
    buf_iova: u64,
    sector: u64,
    data_addr: u64,
) -> Result<u64, &'static str> {
    // Header: type 0 (read), reserved, sector.
    buf.write::<u32>(0, 0);
    buf.write::<u32>(4, 0);
    buf.write::<u64>(8, sector);
    buf.write::<u8>(16, 0xFF);
    let parts = [
        Part {
            addr: buf_iova,
            len: 16,
            device_writes: false,
        },
        Part {
            addr: data_addr,
            len: 512,
            device_writes: true,
        },
        Part {
            addr: buf_iova + 16,
            len: 1,
            device_writes: true,
        },
    ];
    queue.submit(&parts).ok_or("queue full")?;
    transport.notify(queue);
    ok_or(
        sys::object_wait_one(irq, signal::SIGNALED, ms_from_now(2000)),
        "no completion interrupt",
    )?;
    ok_or(sys::interrupt_ack(irq), "ack failed")?;
    queue.take_used().ok_or("interrupt without a used entry")?;
    if buf.read::<u8>(16) != Some(0) {
        return Err("the device reported an error");
    }
    Ok(buf.read::<u64>(1024).unwrap_or(u64::MAX))
}

pub fn dma_through_iommu(_: &mut Ctx) -> Outcome {
    let root = startup::PCI_ROOT;
    let blk = find(root, 0x1AF4, 0x1042)?;
    let domain = ok_or(sys::iommu_domain_create(root), "no IOMMU domain")?;
    ok_or(sys::iommu_attach(domain, blk), "attach failed")?;
    let transport = ok_or(Transport::new(blk), "no virtio transport")?;
    ok_or(transport.negotiate(0), "feature negotiation failed")?;
    let size = transport.queue_max(0).min(16);
    let mut queue = ok_or(Queue::new(domain, size), "no queue")?;
    let irq = ok_or(sys::interrupt_bind(blk, 0), "cannot bind MSI-X entry 0")?;
    ok_or(
        transport.queue_enable(0, &mut queue, 0),
        "queue setup failed",
    )?;
    transport.driver_ok();
    let command = ok_or(sys::pci_config_read(blk, pci::COMMAND, 2), "read failed")?;
    ok_or(
        sys::pci_config_write(
            blk,
            pci::COMMAND,
            2,
            command | u32::from(pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER),
        ),
        "bus mastering refused after attach",
    )?;
    let (mo, iova) = ok_or(sys::dma_buffer_create(domain, 4096), "no DMA buffer")?;
    let buf = Registers::from_mapping(ok_or(
        sys::vm_map(mo, 0, 4096, perm::READ | perm::WRITE),
        "cannot map the buffer",
    )?);
    for sector in [0u64, 1, 12345, 524_287] {
        if blk_read(&transport, &mut queue, irq, &buf, iova, sector, iova + 1024)? != sector {
            return Err("a sector read through DMA holds the wrong data");
        }
    }
    // A buffer outside the domain: the IOMMU blocks the device's write.
    let mut faults = [0u8; 8];
    let outside = iova + (1 << 30);
    let _ = blk_read(&transport, &mut queue, irq, &buf, iova, 7, outside);
    let end = vros_rt::clock_ns() + 1_000_000_000;
    while vros_rt::clock_ns() < end {
        ok_or(
            sys::object_inspect(domain, vros_rt::topic::DMA_FAULTS, &mut faults),
            "cannot read the fault count",
        )?;
        if u64::from_le_bytes(faults) > 0 {
            break;
        }
        sys::thread_yield();
    }
    if u64::from_le_bytes(faults) == 0 {
        return Err("DMA outside the domain was not reported");
    }
    ok_or(transport.reset(), "reset failed")?;
    ok_or(buf.unmap(), "unmap failed")?;
    for h in [irq, mo, domain] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    // Without its domain the function may not master the bus.
    let command = ok_or(sys::pci_config_read(blk, pci::COMMAND, 2), "read failed")?;
    if command & u32::from(pci::COMMAND_BUS_MASTER) != 0 {
        return Err("bus mastering stayed on after the domain went");
    }
    ok_or(transport.unmap(), "unmap failed")?;
    ok_or(sys::handle_close(blk), "close failed")
}

/// `pci_reset`: the virtio keyboard (behind a PCI Express root port) can
/// do a function level reset; its BARs survive it and decoding is off
/// afterwards. Drivers cannot start a reset themselves.
pub fn function_reset(cx: &mut Ctx) -> Outcome {
    let root = startup::PCI_ROOT;
    let input = find(root, 0x1AF4, 0x1052)?;
    let express = capability(input, pci::CAP_PCIE)?.ok_or("no PCI Express capability")?;
    let control = ok_or(sys::pci_config_read(input, express + 8, 2), "read failed")?;
    cx.denied(
        sys::pci_config_write(input, express + 8, 2, control | 0x8000),
        nr::PCI_CONFIG_WRITE,
        input,
        Error::AccessDenied,
    )?;
    let bars = |d: Handle| -> Result<[u32; 6], &'static str> {
        let mut v = [0; 6];
        for (i, b) in v.iter_mut().enumerate() {
            *b = ok_or(
                sys::pci_config_read(d, pci::BAR0 + 4 * i as u32, 4),
                "read failed",
            )?;
        }
        Ok(v)
    };
    let before = bars(input)?;
    let command = ok_or(sys::pci_config_read(input, pci::COMMAND, 2), "read failed")?;
    ok_or(
        sys::pci_config_write(
            input,
            pci::COMMAND,
            2,
            command | u32::from(pci::COMMAND_MEMORY),
        ),
        "command write refused",
    )?;
    let start = vros_rt::clock_ns();
    ok_or(sys::pci_reset(input), "pci_reset failed")?;
    let took_ms = (vros_rt::clock_ns() - start) / 1_000_000;
    if took_ms < 100 {
        return Err("the reset did not wait 100 ms");
    }
    if bars(input)? != before {
        return Err("BARs changed across the reset");
    }
    let after = ok_or(sys::pci_config_read(input, pci::COMMAND, 2), "read failed")?;
    if after & u32::from(pci::COMMAND_MEMORY) != 0 {
        return Err("memory decoding still on after the reset");
    }
    crate::println!("measure: user::function_reset_ms {took_ms}");
    let blk = find(root, 0x1AF4, 0x1042)?;
    if sys::pci_reset(blk) != Err(Error::NotFound) {
        return Err("virtio-blk on the root bus claims a function level reset");
    }
    for h in [input, blk] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}
