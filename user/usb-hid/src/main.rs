//! `usb-hid`: the USB HID class driver (docs/plans/M11.md step 3), for
//! keyboards, mice and tablets. `devmgr` starts one for each HID interface
//! a USB controller announces, with `usb` (its session with the
//! controller) and `accept`. It reads the interface's report descriptor
//! (`vros-hid` parses it), keeps one transfer on the interrupt IN endpoint
//! and turns each report into `vros-input` events, sent to every client as
//! `input-virtio` does (class `input`). It ends when the device leaves.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use vros_hid::{Decoder, parse};
use vros_input::Event;
use vros_rt::sys::{self, Handle};
use vros_rt::usbproto::{kind, status, std_request};
use vros_rt::{Error, WaitResult, env, println, signal};
use vros_usb::{Session, setup};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_ACCEPT: u64 = 0;
const KEY_USB: u64 = 1;
const KEY_CLIENT: u64 = 1 << 32;
/// HID class requests.
const SET_IDLE: u8 = 0x0A;
const SET_PROTOCOL: u8 = 0x0B;

fn main() -> i32 {
    let Some(accept) = env::capability("accept") else {
        println!("usb-hid: no accept capability");
        return 1;
    };
    let name =
        alloc::string::String::from_utf8_lossy(env::var(b"VROS_INSTANCE").unwrap_or(b"usb-hid"))
            .into_owned();
    match run(&name, accept) {
        Ok(()) => 0,
        Err((what, e)) => {
            if e == Error::PeerClosed {
                println!("{name}: the device left");
            } else {
                println!("{name}: {what}: {e:?}");
            }
            // The device left: nothing went wrong here.
            if e == Error::PeerClosed { 0 } else { 1 }
        }
    }
}

fn run(name: &str, accept: Handle) -> Result<(), (&'static str, Error)> {
    let at = |what| move |e| (what, e);
    let mut usb = Session::open().map_err(at("session"))?;
    let interface = usb.info.attach.interface;
    let ep = usb
        .endpoints()
        .into_iter()
        .find(|e| e.kind == kind::INTERRUPT && e.address & 0x80 != 0)
        .ok_or(("no interrupt IN endpoint", Error::NotFound))?;
    // The HID descriptor names the report descriptor's length.
    let report_len = vros_rt::usbproto::descriptors(&usb.config)
        .skip_while(|(t, d)| !(*t == std_request::DESC_INTERFACE && d.get(2) == Some(&interface)))
        .find(|(t, _)| *t == std_request::DESC_HID)
        .and_then(|(_, d)| Some(u16::from_le_bytes([*d.get(7)?, *d.get(8)?])))
        .ok_or(("no HID descriptor", Error::NotFound))?;
    let mut desc = alloc::vec![0u8; usize::from(report_len)];
    let n = usb
        .control(
            setup(
                0x81,
                std_request::GET_DESCRIPTOR,
                u16::from(std_request::DESC_REPORT) << 8,
                u16::from(interface),
                report_len,
            ),
            &mut desc,
        )
        .map_err(|s| ("report descriptor", usb_error(s)))?;
    desc.truncate(n);
    let parsed = parse(&desc).map_err(|_| ("report descriptor", Error::InvalidArgument))?;
    let mut decoder = Decoder::new(parsed);
    // Report protocol (boot devices may start in boot protocol) and
    // reports only on change.
    if usb.info.attach.subclass == 1 {
        let _ = usb.control(
            setup(0x21, SET_PROTOCOL, 1, u16::from(interface), 0),
            &mut [],
        );
    }
    let _ = usb.control(setup(0x21, SET_IDLE, 0, u16::from(interface), 0), &mut []);
    let buffer = usb.buffer(4096).map_err(at("buffer"))?;
    let len = u32::from(ep.max_packet.clamp(1, 1024));
    let what = match (decoder.is_keyboard(), decoder.is_pointer()) {
        (true, true) => "keyboard and pointer",
        (true, false) => "keyboard",
        (false, true) => "pointer",
        _ => "device with no keys or pointer",
    };
    println!(
        "{name}: {what} ({:04x}:{:04x}), {} byte report descriptor, endpoint {:#04x} every {} ms",
        usb.info.attach.vendor,
        usb.info.attach.product,
        desc.len(),
        ep.address,
        ep.interval
    );
    let waitset = sys::waitset_create().map_err(at("waitset"))?;
    sys::waitset_add(waitset, accept, signal::READABLE, KEY_ACCEPT).map_err(at("wait"))?;
    sys::waitset_add(
        waitset,
        usb.channel(),
        signal::READABLE | signal::PEER_CLOSED,
        KEY_USB,
    )
    .map_err(at("wait"))?;
    usb.submit(ep.address, buffer.number, 0, len)
        .map_err(at("transfer"))?;
    let mut clients: Vec<Option<Handle>> = Vec::new();
    let mut results = [WaitResult::default(); 16];
    let mut report = alloc::vec![0u8; len as usize];
    loop {
        let n = sys::waitset_wait(waitset, &mut results, 0).map_err(at("waitset_wait"))?;
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => accept_clients(accept, waitset, &mut clients),
                KEY_USB => loop {
                    let a = match usb.answer(1) {
                        Ok(a) => a,
                        Err(Error::ShouldWait | Error::TimedOut) => break,
                        Err(e) => return Err(("the device", e)),
                    };
                    match a.head.status() {
                        status::OK => {
                            let got = (a.head.len as usize).min(report.len());
                            buffer.mem.copy_out(0, &mut report[..got]);
                            let mut events = Vec::new();
                            decoder.feed(&report[..got], &mut events);
                            let now = vros_rt::clock_ns();
                            for e in &mut events {
                                e.time_ns = now;
                            }
                            broadcast(&mut clients, &events, waitset);
                        }
                        status::STALL => {
                            let _ = usb.clear_halt(ep.address);
                        }
                        status::GONE => return Err(("the device", Error::PeerClosed)),
                        s => {
                            println!("{name}: transfer failed ({s}); trying again");
                            vros_rt::thread::sleep_until(vros_rt::clock_ns() + 100_000_000);
                        }
                    }
                    usb.submit(ep.address, buffer.number, 0, len)
                        .map_err(at("transfer"))?;
                },
                k => answer(&mut clients, (k - KEY_CLIENT) as usize, waitset),
            }
        }
    }
}

fn usb_error(s: i32) -> Error {
    vros_usb::check(s).err().unwrap_or(Error::IoError)
}

fn accept_clients(accept: Handle, waitset: Handle, clients: &mut Vec<Option<Handle>>) {
    let mut name = [0u8; 64];
    let mut handles = [0; 1];
    while let Ok(got) = sys::channel_recv(accept, &mut name, &mut handles, 1) {
        if got.handles != 1 {
            continue;
        }
        let slot = clients.iter().position(Option::is_none).unwrap_or_else(|| {
            clients.push(None);
            clients.len() - 1
        });
        let _ = sys::waitset_add(
            waitset,
            handles[0],
            signal::READABLE | signal::PEER_CLOSED,
            KEY_CLIENT + slot as u64,
        );
        clients[slot] = Some(handles[0]);
    }
}

fn drop_client(clients: &mut [Option<Handle>], i: usize, waitset: Handle) {
    if let Some(h) = clients.get_mut(i).and_then(Option::take) {
        let _ = sys::waitset_remove(waitset, KEY_CLIENT + i as u64);
        let _ = sys::handle_close(h);
    }
}

/// A call from a client: answered empty (the client knows it is served).
fn answer(clients: &mut [Option<Handle>], i: usize, waitset: Handle) {
    let Some(&Some(ch)) = clients.get(i) else {
        return;
    };
    let mut buf = [0u8; 64];
    match sys::channel_recv(ch, &mut buf, &mut [], 1) {
        Ok(got) => {
            let _ = sys::channel_reply(ch, got.call_id, &0i32.to_le_bytes(), &[]);
        }
        Err(Error::ShouldWait | Error::TimedOut) => {}
        Err(_) => drop_client(clients, i, waitset),
    }
}

fn broadcast(clients: &mut [Option<Handle>], events: &[Event], waitset: Handle) {
    if events.is_empty() {
        return;
    }
    let mut bytes = Vec::with_capacity(events.len() * Event::SIZE);
    for e in events {
        let mut b = [0u8; Event::SIZE];
        e.encode(&mut b);
        bytes.extend_from_slice(&b);
    }
    for i in 0..clients.len() {
        if let Some(ch) = clients[i]
            && sys::channel_send(ch, &bytes, &[]).is_err()
        {
            drop_client(clients, i, waitset);
        }
    }
}
