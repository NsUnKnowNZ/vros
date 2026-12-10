//! The handoff from `vros-boot` to the kernel (ARCHITECTURE.md §11).
//!
//! Plain `#[repr(C)]` data with no pointers, so the kernel can read it without
//! trusting anything but its location. Every field that names a kind of thing is
//! a `u32` plus constants rather than an enum, so any bit pattern is valid.
#![no_std]
#![forbid(unsafe_code)]

/// Bumped whenever the layout of [`BootInfo`] changes.
pub const BOOTINFO_VERSION: u32 = 4;

/// Base of the direct map of physical memory in the kernel half.
pub const PHYS_OFFSET: u64 = 0xFFFF_8000_0000_0000;

/// Maximum number of memory regions the handoff can carry.
pub const MAX_REGIONS: usize = 512;

/// `BootInfo::flags`: on `init` exit, wait for one byte on COM1 and then exit
/// QEMU through the `isa-debug-exit` device. Only set by test images.
pub const FLAG_TEST_EXIT: u32 = 1 << 0;
/// `BootInfo::flags`: run the kernel test suite before starting `init`.
pub const FLAG_KERNEL_TESTS: u32 = 1 << 1;
/// `BootInfo::flags`: ask `init` to measure the idle system (test images
/// only; passed on as `vros_abi::init_arg::IDLE_CHECK`).
pub const FLAG_IDLE_CHECK: u32 = 1 << 2;
/// `BootInfo::flags`: ask `init` to report the system's memory each minute
/// (the soak image only; passed on as `vros_abi::init_arg::SOAK`).
pub const FLAG_SOAK: u32 = 1 << 3;

/// Kinds of physical memory region.
pub mod region {
    /// Free for the kernel to use.
    pub const USABLE: u32 = 1;
    /// Reserved by firmware or hardware; never touch.
    pub const RESERVED: u32 = 2;
    /// ACPI tables; reclaimable once parsed.
    pub const ACPI_RECLAIM: u32 = 3;
    /// ACPI non-volatile storage; never touch.
    pub const ACPI_NVS: u32 = 4;
    /// Memory-mapped I/O.
    pub const MMIO: u32 = 5;
    /// UEFI runtime services code and data.
    pub const FIRMWARE_RUNTIME: u32 = 6;
    /// Allocated by `vros-boot` for the kernel: kernel image, boot page tables,
    /// boot stack, this structure, and the init image.
    pub const VROS_BOOT: u32 = 7;
}

/// Pixel layouts of the boot framebuffer.
pub mod pixel {
    /// Bytes in memory: red, green, blue, reserved.
    pub const RGBX: u32 = 1;
    /// Bytes in memory: blue, green, red, reserved.
    pub const BGRX: u32 = 2;
}

/// One contiguous range of physical memory.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryRegion {
    /// Physical start address, 4 KiB aligned.
    pub start: u64,
    /// Length in 4 KiB pages.
    pub pages: u64,
    /// One of the [`region`] constants.
    pub kind: u32,
    /// Always zero.
    pub reserved: u32,
}

impl MemoryRegion {
    /// Physical end address (exclusive).
    pub fn end(&self) -> u64 {
        self.start + self.pages * 4096
    }
}

/// The linear framebuffer set up by firmware (UEFI GOP).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Framebuffer {
    /// Physical address of the first pixel.
    pub phys: u64,
    /// Size in bytes.
    pub size: u64,
    /// Visible width in pixels.
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// Pixels per scan line (≥ width).
    pub stride: u32,
    /// One of the [`pixel`] constants.
    pub format: u32,
}

/// Everything the kernel learns from the bootloader.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct BootInfo {
    /// Must equal [`BOOTINFO_VERSION`].
    pub version: u32,
    /// Bit set of `FLAG_*` constants.
    pub flags: u32,
    /// TSC value when `vros-boot` started; the start of the boot timeline.
    pub boot_tsc: u64,
    /// Physical address the kernel image was loaded at.
    pub kernel_phys: u64,
    /// Virtual address the kernel image is linked at.
    pub kernel_virt: u64,
    /// Size of the loaded kernel image in bytes (page aligned).
    pub kernel_size: u64,
    /// Physical address of the `init` ELF file.
    pub init_phys: u64,
    /// Length of the `init` ELF file in bytes.
    pub init_len: u64,
    /// Physical address of the boot archive (`\\VROS\\ARCHIVE`), 0 if none.
    pub archive_phys: u64,
    /// Length of the boot archive in bytes (0 if none).
    pub archive_len: u64,
    /// Physical address of the ACPI RSDP, or 0 if firmware gave none.
    pub rsdp: u64,
    /// The boot framebuffer.
    pub framebuffer: Framebuffer,
    /// The system generation started (M15), whose packages the store
    /// runs: 0 = none (the rescue system on the boot partition).
    pub generation: u32,
    /// The generation the bootloader fell back from after its second
    /// failed start, 0 if none.
    pub fell_back_from: u32,
    /// `name version` of the base package started from the store
    /// (`vros-base 0.2.0`), zero-padded; empty = the boot partition's.
    pub base: [u8; BASE_LEN],
    /// The firmware clock when the bootloader read it, in seconds since
    /// 1970-01-01 UTC; 0 if the firmware gave no time.
    pub wall_secs: i64,
    /// The TSC when the firmware clock was read.
    pub wall_tsc: u64,
    /// Number of valid entries in `regions`.
    pub region_count: u64,
    /// Physical memory map, sorted by address.
    pub regions: [MemoryRegion; MAX_REGIONS],
}

/// Length of [`BootInfo::base`].
pub const BASE_LEN: usize = 32;

/// Seconds since 1970-01-01 00:00:00 UTC of a date and time (proleptic
/// Gregorian calendar).
pub fn unix_seconds(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hour * 3600 + minute * 60 + second
}

impl BootInfo {
    /// [`BootInfo::base`] as text.
    pub fn base_str(&self) -> &str {
        let n = self.base.iter().position(|&b| b == 0).unwrap_or(BASE_LEN);
        core::str::from_utf8(&self.base[..n]).unwrap_or("?")
    }

    /// The valid part of the memory map.
    pub fn regions(&self) -> &[MemoryRegion] {
        let n = (self.region_count as usize).min(MAX_REGIONS);
        &self.regions[..n]
    }
}
