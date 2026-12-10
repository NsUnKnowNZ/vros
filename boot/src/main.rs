//! `vros-boot`: the VROS UEFI bootloader (ARCHITECTURE.md §11, step 2).
//!
//! Reads `\VROS\KERNEL`, `\VROS\INIT` and the optional `\VROS\BOOT.CFG` from the
//! EFI system partition, picks a framebuffer mode, builds the kernel's initial
//! page tables, exits boot services and jumps to the kernel with a
//! [`BootInfo`].
//!
//! All `unsafe` lives in the [`handoff`] module.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod config;
mod generation;
#[allow(unsafe_code)]
mod handoff;
mod menu;
mod paging;

use alloc::vec::Vec;
use uefi::boot::{self, MemoryType};
use uefi::fs::{FileSystem, Path};
use uefi::mem::memory_map::MemoryMap;
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};
use uefi::table::cfg::ConfigTableEntry;
use uefi::{CStr16, Status, cstr16, println, system};
use vros_bootinfo::{
    BOOTINFO_VERSION, BootInfo, FLAG_IDLE_CHECK, FLAG_KERNEL_TESTS, FLAG_SOAK, FLAG_TEST_EXIT,
    Framebuffer, MAX_REGIONS, MemoryRegion, PHYS_OFFSET, pixel,
};
use vros_elf::Elf;

/// UEFI memory type for everything `vros-boot` allocates for the kernel, so the
/// kernel can tell it apart from free memory (`region::VROS_BOOT`).
pub const VROS_MEMORY_TYPE: MemoryType = MemoryType::custom(0x8000_5652);

/// Size of the kernel's boot stack.
const BOOT_STACK_SIZE: usize = 64 * 1024;

#[uefi::entry]
fn main() -> Status {
    let boot_tsc = handoff::rdtsc();
    match boot(boot_tsc) {
        Ok(never) => match never {},
        Err(msg) => {
            println!("boot: FAILED: {msg}");
            Status::LOAD_ERROR
        }
    }
}

enum Never {}

/// The firmware clock in seconds since 1970 (UTC) and the TSC when it was
/// read; (0, TSC) if the firmware gives no time. A clock without a time
/// zone is taken to be UTC (QEMU's default); a time zone is in minutes
/// west of UTC.
fn wall_clock() -> (i64, u64) {
    let tsc = handoff::rdtsc();
    let Ok(t) = uefi::runtime::get_time() else {
        return (0, tsc);
    };
    let local = vros_bootinfo::unix_seconds(
        i64::from(t.year()),
        i64::from(t.month()),
        i64::from(t.day()),
        i64::from(t.hour()),
        i64::from(t.minute()),
        i64::from(t.second()),
    );
    let west = i64::from(t.time_zone().unwrap_or(0));
    let utc = local + west * 60;
    // Before 2020: the clock was never set.
    (if utc < 1_577_836_800 { 0 } else { utc }, tsc)
}

fn read_file(fs: &mut FileSystem, path: &CStr16) -> Result<Vec<u8>, &'static str> {
    fs.read(Path::new(path))
        .map_err(|_| "cannot read a file from the EFI system partition")
}

fn boot(boot_tsc: u64) -> Result<Never, &'static str> {
    println!("boot: vros-boot {}", env!("CARGO_PKG_VERSION"));

    let image_fs =
        boot::get_image_file_system(boot::image_handle()).map_err(|_| "no boot file system")?;
    let mut fs = FileSystem::new(image_fs);
    let cfg = match fs.read_to_string(Path::new(cstr16!("\\VROS\\BOOT.CFG"))) {
        Ok(text) => config::Config::parse(&text),
        Err(_) => config::Config::default(),
    };
    // Which system (M15): a generation's base package from the store, or
    // generation 0, the files on this partition.
    let choice = generation::choose(if menu::space_held() {
        menu::run(&generation::entries())
    } else {
        None
    });
    if let Some(why) = &choice.why {
        println!("boot: {why}; starting the boot partition's system (generation 0)");
    }
    let (generation, fell_back_from) = (choice.generation, choice.fell_back_from);
    let (kernel_file, init_file, archive_file, base) = match choice.base {
        Some(b) => {
            println!("boot: generation {generation}: {} from the store", b.name);
            (b.kernel, b.init, Some(b.archive), b.name)
        }
        None => {
            let kernel = read_file(&mut fs, cstr16!("\\VROS\\KERNEL"))?;
            let init = read_file(&mut fs, cstr16!("\\VROS\\INIT"))?;
            // The boot archive is optional (images without std programs
            // have none).
            let archive = fs.read(Path::new(cstr16!("\\VROS\\ARCHIVE"))).ok();
            (kernel, init, archive, alloc::string::String::new())
        }
    };
    drop(fs);

    // Kernel image: one physically contiguous block covering all segments.
    let kernel = Elf::parse(&kernel_file).map_err(|_| "kernel is not a valid ELF file")?;
    let (k_lo, k_hi) = kernel.span().map_err(|_| "kernel has bad segments")?;
    if !k_lo.is_multiple_of(4096) || k_lo < PHYS_OFFSET {
        return Err("kernel is not linked in the higher half");
    }
    let k_size = (k_hi - k_lo).next_multiple_of(4096);
    let (kernel_phys, kernel_mem) = handoff::alloc_pages(k_size as usize / 4096)?;
    for seg in kernel.segments() {
        let seg = seg.map_err(|_| "kernel has bad segments")?;
        let off = (seg.vaddr - k_lo) as usize;
        kernel_mem[off..off + seg.data.len()].copy_from_slice(seg.data);
    }

    let (init_phys, init_mem) = handoff::alloc_pages(init_file.len().div_ceil(4096))?;
    init_mem[..init_file.len()].copy_from_slice(&init_file);
    println!(
        "boot: loaded kernel ({} KiB) and init ({} KiB)",
        k_size / 1024,
        init_file.len() / 1024
    );
    let (archive_phys, archive_len) = match &archive_file {
        Some(bytes) if !bytes.is_empty() => {
            let (phys, mem) = handoff::alloc_pages(bytes.len().div_ceil(4096))?;
            mem[..bytes.len()].copy_from_slice(bytes);
            println!("boot: loaded the boot archive ({} KiB)", bytes.len() / 1024);
            (phys, bytes.len() as u64)
        }
        _ => (0, 0),
    };
    drop(archive_file);

    let framebuffer = set_up_framebuffer(&cfg)?;
    let rsdp = system::with_config_table(|entries: &[ConfigTableEntry]| {
        entries
            .iter()
            .find(|e| e.guid == ConfigTableEntry::ACPI2_GUID)
            .map_or(0, |e| e.address as u64)
    });

    // Page tables: identity map (so this code keeps running after the switch),
    // the direct map at PHYS_OFFSET, and the kernel image at its link address.
    // Only RAM needs mapping here (this code, its data, and everything handed to
    // the kernel); the kernel maps device memory such as the framebuffer itself.
    let max_phys = boot::memory_map(MemoryType::LOADER_DATA)
        .map_err(|_| "cannot read the memory map")?
        .entries()
        .filter(|d| {
            !matches!(
                d.ty,
                MemoryType::MMIO
                    | MemoryType::MMIO_PORT_SPACE
                    | MemoryType::RESERVED
                    | MemoryType::UNUSABLE
            )
        })
        .map(|d| d.phys_start + d.page_count * 4096)
        .max()
        .unwrap_or(0)
        .next_multiple_of(1 << 30);
    let mut tables = paging::Tables::new()?;
    for phys in (0..max_phys).step_by(2 << 20) {
        tables.map_2m(phys, phys)?;
        tables.map_2m(PHYS_OFFSET + phys, phys)?;
    }
    for off in (0..k_size).step_by(4096) {
        tables.map_4k(k_lo + off, kernel_phys + off)?;
    }

    let (stack_phys, _) = handoff::alloc_pages(BOOT_STACK_SIZE / 4096)?;
    let stack_top = PHYS_OFFSET + stack_phys + BOOT_STACK_SIZE as u64;

    let (wall_secs, wall_tsc) = wall_clock();
    let info = BootInfo {
        version: BOOTINFO_VERSION,
        flags: if cfg.test_exit { FLAG_TEST_EXIT } else { 0 }
            | if cfg.kernel_tests {
                FLAG_KERNEL_TESTS
            } else {
                0
            }
            | if cfg.idle_check { FLAG_IDLE_CHECK } else { 0 }
            | if cfg.soak { FLAG_SOAK } else { 0 },
        boot_tsc,
        kernel_phys,
        kernel_virt: k_lo,
        kernel_size: k_size,
        init_phys,
        init_len: init_file.len() as u64,
        archive_phys,
        archive_len,
        rsdp,
        framebuffer,
        generation,
        fell_back_from,
        base: {
            let mut b = [0u8; vros_bootinfo::BASE_LEN];
            let n = base.len().min(b.len());
            b[..n].copy_from_slice(&base.as_bytes()[..n]);
            b
        },
        wall_secs,
        wall_tsc,
        region_count: 0,
        regions: [MemoryRegion::default(); MAX_REGIONS],
    };
    let (info_phys, info_slot) = handoff::place(info)?;
    println!(
        "boot: jumping to kernel (identity and direct map up to {} GiB)",
        max_phys >> 30
    );
    handoff::exit_and_jump(
        info_slot,
        PHYS_OFFSET + info_phys,
        tables.root(),
        stack_top,
        kernel.entry,
    )
}

fn set_up_framebuffer(cfg: &config::Config) -> Result<Framebuffer, &'static str> {
    let handle =
        boot::get_handle_for_protocol::<GraphicsOutput>().map_err(|_| "no graphics output")?;
    let mut gop = boot::open_protocol_exclusive::<GraphicsOutput>(handle)
        .map_err(|_| "cannot open graphics output")?;
    if let Some((w, h)) = cfg.resolution {
        let mode = gop
            .modes()
            .find(|m| m.info().resolution() == (w as usize, h as usize));
        match mode {
            Some(mode) => gop
                .set_mode(&mode)
                .map_err(|_| "cannot set the requested mode")?,
            None => println!("boot: mode {w}x{h} not offered; keeping the current mode"),
        }
    }
    let info = gop.current_mode_info();
    let format = match info.pixel_format() {
        PixelFormat::Rgb => pixel::RGBX,
        PixelFormat::Bgr => pixel::BGRX,
        _ => return Err("framebuffer pixel format is not 32-bit RGB or BGR"),
    };
    let (width, height) = info.resolution();
    let mut fb = gop.frame_buffer();
    Ok(Framebuffer {
        phys: fb.as_mut_ptr() as u64,
        size: fb.size() as u64,
        width: width as u32,
        height: height as u32,
        stride: info.stride() as u32,
        format,
    })
}

/// Converts the final UEFI memory map into the kernel's region list.
fn fill_regions(info: &mut BootInfo, map: &impl MemoryMap) {
    let mut n = 0;
    for d in map.entries() {
        let kind = match d.ty {
            MemoryType::CONVENTIONAL
            | MemoryType::BOOT_SERVICES_CODE
            | MemoryType::BOOT_SERVICES_DATA
            | MemoryType::LOADER_CODE
            | MemoryType::LOADER_DATA => vros_bootinfo::region::USABLE,
            MemoryType::RUNTIME_SERVICES_CODE | MemoryType::RUNTIME_SERVICES_DATA => {
                vros_bootinfo::region::FIRMWARE_RUNTIME
            }
            MemoryType::ACPI_RECLAIM => vros_bootinfo::region::ACPI_RECLAIM,
            MemoryType::ACPI_NON_VOLATILE => vros_bootinfo::region::ACPI_NVS,
            MemoryType::MMIO | MemoryType::MMIO_PORT_SPACE => vros_bootinfo::region::MMIO,
            t if t == VROS_MEMORY_TYPE => vros_bootinfo::region::VROS_BOOT,
            _ => vros_bootinfo::region::RESERVED,
        };
        let region = MemoryRegion {
            start: d.phys_start,
            pages: d.page_count,
            kind,
            reserved: 0,
        };
        // Merge with the previous region when contiguous and of the same kind.
        if n > 0 && info.regions[n - 1].kind == kind && info.regions[n - 1].end() == region.start {
            info.regions[n - 1].pages += region.pages;
        } else if n < MAX_REGIONS {
            info.regions[n] = region;
            n += 1;
        }
    }
    info.regions[..n].sort_unstable_by_key(|r| r.start);
    info.region_count = n as u64;
}
