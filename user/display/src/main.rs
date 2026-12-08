//! `display`: the display service (ARCHITECTURE.md §8.4). Started by
//! `devmgr` as the driver of the virtio-gpu function, with its `device`,
//! `domain` and `accept` capabilities and, when the manifest grants one, a
//! CPU `reservation` that its thread runs in. It drives the device itself
//! (`gpu`), composes clients' surfaces into the frame and shows the
//! damaged parts.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod gpu;

use vros_rt::sys::{self, Handle};
use vros_rt::{env, println, signal};
use vros_tokens::Tokens;
use vros_ui::Rect;
use vros_ui::{Canvas, Paint};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

fn main() -> i32 {
    let (Some(device), Some(domain), Some(accept)) = (
        env::capability("device"),
        env::capability("domain"),
        env::capability("accept"),
    ) else {
        println!("display: missing device, domain or accept capability");
        return 1;
    };
    let reserved = match env::capability("reservation") {
        Some(r) => match sys::thread_reserve(0, r) {
            Ok(()) => true,
            Err(e) => {
                println!("display: cannot run in the reservation: {e:?}");
                false
            }
        },
        None => false,
    };
    let mut gpu = match gpu::Gpu::new(device, domain) {
        Ok(g) => g,
        Err(e) => {
            println!("display: {e}");
            return 1;
        }
    };
    let (width, height) = (gpu.width, gpu.height);
    let tokens = Tokens::base();
    let background = Paint::from(&tokens.surface.sunken);
    let full = Rect::new(0, 0, width as i32, height as i32);
    match Canvas::new(gpu.frame(), width, height, width as usize) {
        Some(mut canvas) => canvas.fill(full, background),
        None => {
            println!("display: the frame does not fit {width}x{height}");
            return 1;
        }
    }
    if let Err(e) = gpu.present(&[full]) {
        println!("display: present: {e}");
        return 1;
    }
    println!(
        "display: {width}x{height}, virtio-gpu 2D{}",
        if reserved { ", reserved CPU time" } else { "" }
    );
    serve(accept)
}

fn serve(accept: Handle) -> i32 {
    loop {
        if sys::object_wait_one(accept, signal::PEER_CLOSED, 0).is_ok() {
            return 0;
        }
    }
}
