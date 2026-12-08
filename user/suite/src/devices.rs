//! PCI configuration access through `PciRoot` and `PciDevice` (M4 step 2).

use crate::{Ctx, Outcome, ok_or};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, RegionInfo, nr, object_type, pci, perm, rights, startup};

/// The first function on bus 0 with this vendor and device ID.
fn find(root: Handle, vendor: u16, device: u16) -> Result<Handle, &'static str> {
    for slot in 0..32 {
        let Ok(d) = sys::pci_device_get(root, pci::address(0, 0, slot, 0)) else {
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
    Err("device not found on bus 0")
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
