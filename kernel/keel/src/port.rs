//! Port I/O for drivers (ARCHITECTURE.md §8): ranges the kernel hands out
//! as `IoPortRange` objects, such as the i8042 keyboard controller and PCI
//! I/O BARs.
//!
//! A range never covers the ports `keel` itself drives or ones that can
//! reach memory without the IOMMU (invariant 9): the ISA DMA controllers
//! and page registers, the PICs, the PIT, the speaker gate, CMOS/NMI, COM1,
//! PCI configuration mechanism 1 (and the reset register beside it), and
//! QEMU's debug-exit port.

use core::arch::asm;

/// Ports no range may include, as inclusive bounds.
const RESERVED: &[(u16, u16)] = &[
    (0x0000, 0x001F), // ISA DMA controller 1
    (0x0020, 0x0021), // PIC 1
    (0x0040, 0x0043), // PIT
    (0x0061, 0x0061), // speaker gate / NMI status
    (0x0070, 0x0071), // CMOS index (NMI mask) and data
    (0x0080, 0x009F), // DMA page registers, POST, fast A20 / reset (0x92)
    (0x00A0, 0x00A1), // PIC 2
    (0x00C0, 0x00DF), // ISA DMA controller 2
    (0x00F4, 0x00F4), // QEMU isa-debug-exit
    (0x03F8, 0x03FF), // COM1 (kernel serial log)
    (0x0CF8, 0x0CFF), // PCI configuration mechanism 1, reset control (0xCF9)
];

/// A range of I/O ports a driver may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortRange {
    base: u16,
    len: u16,
}

impl PortRange {
    /// `[base, base + len)`, unless empty, past port 0xFFFF or touching a
    /// reserved port.
    pub fn new(base: u16, len: u16) -> Option<Self> {
        let last = base.checked_add(len.checked_sub(1)?)?;
        let clash = RESERVED.iter().any(|&(lo, hi)| base <= hi && lo <= last);
        (!clash).then_some(Self { base, len })
    }

    /// First port.
    pub fn base(&self) -> u16 {
        self.base
    }

    /// Number of ports.
    pub fn len(&self) -> u16 {
        self.len
    }

    /// Never true: ranges are never empty.
    pub fn is_empty(&self) -> bool {
        false
    }

    fn port(&self, offset: u16, width: u16) -> Option<u16> {
        let ok = matches!(width, 1 | 2 | 4) && offset.checked_add(width)? <= self.len;
        ok.then(|| self.base + offset)
    }

    /// Reads 1, 2 or 4 bytes at `offset`; `None` if outside the range.
    pub fn read(&self, offset: u16, width: u16) -> Option<u32> {
        let port = self.port(offset, width)?;
        // SAFETY (each block): the port lies in this range, which avoids
        // every reserved port (invariant 9); a read has no effect on memory.
        let value = match width {
            1 => {
                let v: u8;
                // SAFETY: see above.
                unsafe {
                    asm!("in al, dx", in("dx") port, out("al") v, options(nomem, nostack, preserves_flags))
                };
                u32::from(v)
            }
            2 => {
                let v: u16;
                // SAFETY: see above.
                unsafe {
                    asm!("in ax, dx", in("dx") port, out("ax") v, options(nomem, nostack, preserves_flags))
                };
                u32::from(v)
            }
            _ => {
                let v: u32;
                // SAFETY: see above.
                unsafe {
                    asm!("in eax, dx", in("dx") port, out("eax") v, options(nomem, nostack, preserves_flags))
                };
                v
            }
        };
        Some(value)
    }

    /// Writes the low 1, 2 or 4 bytes of `value` at `offset`; false if
    /// outside the range.
    pub fn write(&self, offset: u16, width: u16, value: u32) -> bool {
        let Some(port) = self.port(offset, width) else {
            return false;
        };
        // SAFETY (each block): as in `read`: no reserved port, so no DMA
        // engine the IOMMU does not see and nothing `keel` relies on
        // (invariant 9).
        match width {
            // SAFETY: see above.
            1 => unsafe {
                asm!("out dx, al", in("dx") port, in("al") value as u8, options(nomem, nostack, preserves_flags))
            },
            // SAFETY: see above.
            2 => unsafe {
                asm!("out dx, ax", in("dx") port, in("ax") value as u16, options(nomem, nostack, preserves_flags))
            },
            // SAFETY: see above.
            _ => unsafe {
                asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags))
            },
        }
        true
    }
}
