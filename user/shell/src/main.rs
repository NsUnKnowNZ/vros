//! `shell`: the VROS shell (DESIGN.md §6) as a service. Reads its fonts
//! from the boot archive (capability `boot-archive`), opens the display
//! through `devmgr` (`connect:devmgr`) and shows the rail and the Command
//! surface. With `--exit-when-shown` (test images) it ends 3 s after its
//! first frame is on screen.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use platform_vros::VrosPlatform;
use vros_archive::{Archive, Node};
use vros_rt::sys::{self, Handle};
use vros_rt::{clock_ns, env, perm, println, process};
use vros_shell::{Fonts, Shell};
use vros_ui::platform::{Event, Platform};
use vros_ui::text::Font;
use vros_ui::tokens::Tokens;

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

fn main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(why) => {
            println!("shell: {why}");
            1
        }
    }
}

fn archive(mo: Handle) -> Result<Archive<'static>, &'static str> {
    let mut header = [0u8; 16];
    sys::mo_read(mo, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let bytes = sys::vm_map(mo, 0, len, perm::READ)
        .map_err(|_| "cannot map the boot archive")?
        .leak();
    Archive::parse(bytes).ok_or("the boot archive is malformed")
}

fn font(archive: &Archive<'static>, path: &str) -> Result<Font<'static>, &'static str> {
    match archive.lookup(path.as_bytes()) {
        Some(Node::File(f)) => Font::new(f.data).ok_or("a font file is not a font"),
        _ => Err("a font is missing from the boot archive"),
    }
}

fn run() -> Result<(), &'static str> {
    let exit_when_shown = env::args().any(|a| a == b"--exit-when-shown");
    let archive = archive(env::capability("boot-archive").ok_or("no boot archive")?)?;
    let fonts = Fonts {
        sans: font(&archive, "fonts/IBMPlexSans-Variable.ttf")?,
        mono: font(&archive, "fonts/IBMPlexMono-Regular.ttf")?,
    };
    let devmgr = env::capability("connect:devmgr").ok_or("no devmgr connection")?;
    let display = process::open_device(devmgr, "display").map_err(|_| "cannot open the display")?;
    let mut p = VrosPlatform::new(display).map_err(|_| "the display did not answer")?;
    let start = clock_ns();
    let mut shell =
        Shell::start(&mut p, Tokens::base(), fonts).map_err(|_| "cannot make surfaces")?;
    p.request_frame();
    let mut shown = false;
    loop {
        let deadline = shown.then(|| clock_ns() + 3_000_000_000);
        match p.next_event(if exit_when_shown { deadline } else { None }) {
            Some(Event::Frame { .. }) if !shown => {
                shown = true;
                let o = p.output();
                println!(
                    "shell: ready at {}x{} scale {} ({} ms)",
                    o.width,
                    o.height,
                    o.scale,
                    (clock_ns() - start) / 1_000_000
                );
            }
            Some(e) => {
                if !shell.handle(&mut p, e) {
                    return Err("the display went away");
                }
            }
            None if exit_when_shown && shown => return Ok(()),
            None => {}
        }
    }
}
