//! `input-ps2`: the PS/2 keyboard driver. Started by `devmgr` with the
//! i8042's `status` and `data` ports, `irq` (IRQ 1) and `accept`. It turns
//! on the keyboard interrupt and scan code translation (set 1), decodes
//! each byte with `vros_input::Set1` and sends HID usage events to every
//! client. A client may call its channel (any message) to learn that the
//! driver has taken it on.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use vros_input::{Event, Set1};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, WaitResult, env, println, signal};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_ACCEPT: u64 = 0;
const KEY_IRQ: u64 = 1;
const KEY_CLIENT: u64 = 1 << 32;

/// Status register bits.
const OUTPUT_FULL: u32 = 1;
const INPUT_FULL: u32 = 2;
const FROM_MOUSE: u32 = 0x20;
/// Controller configuration bits.
const CONFIG_KBD_IRQ: u32 = 0x01;
const CONFIG_KBD_DISABLED: u32 = 0x10;
const CONFIG_TRANSLATE: u32 = 0x40;

struct I8042 {
    status: Handle,
    data: Handle,
}

impl I8042 {
    fn status(&self) -> u32 {
        sys::ioport_read(self.status, 0, 1).unwrap_or(0)
    }

    fn wait(&self, bit: u32, set: bool) -> Result<(), Error> {
        let end = vros_rt::clock_ns() + 100_000_000;
        while (self.status() & bit != 0) != set {
            if vros_rt::clock_ns() > end {
                return Err(Error::TimedOut);
            }
            sys::thread_yield();
        }
        Ok(())
    }

    fn command(&self, command: u32, arg: Option<u32>) -> Result<(), Error> {
        self.wait(INPUT_FULL, false)?;
        sys::ioport_write(self.status, 0, 1, command)?;
        if let Some(arg) = arg {
            self.wait(INPUT_FULL, false)?;
            sys::ioport_write(self.data, 0, 1, arg)?;
        }
        Ok(())
    }

    fn read(&self) -> Result<u32, Error> {
        self.wait(OUTPUT_FULL, true)?;
        sys::ioport_read(self.data, 0, 1)
    }

    fn drain(&self) {
        for _ in 0..64 {
            if self.status() & OUTPUT_FULL == 0 {
                return;
            }
            let _ = sys::ioport_read(self.data, 0, 1);
        }
    }
}

fn main() -> i32 {
    let (Some(status), Some(data), Some(irq), Some(accept)) = (
        env::capability("status"),
        env::capability("data"),
        env::capability("irq"),
        env::capability("accept"),
    ) else {
        println!("input-ps2: missing status, data, irq or accept capability");
        return 1;
    };
    let port = I8042 { status, data };
    match run(&port, irq, accept) {
        Ok(()) => 0,
        Err((what, e)) => {
            println!("input-ps2: {what}: {e:?}");
            1
        }
    }
}

fn run(port: &I8042, irq: Handle, accept: Handle) -> Result<(), (&'static str, Error)> {
    let at = |what| move |e| (what, e);
    port.drain();
    port.command(0x20, None).map_err(at("read configuration"))?;
    let config = port.read().map_err(at("read configuration"))?;
    let config = (config | CONFIG_KBD_IRQ | CONFIG_TRANSLATE) & !CONFIG_KBD_DISABLED;
    port.command(0x60, Some(config))
        .map_err(at("write configuration"))?;
    port.command(0xAE, None).map_err(at("enable keyboard"))?;
    port.drain();
    let _ = sys::interrupt_ack(irq);
    let waitset = sys::waitset_create().map_err(at("waitset"))?;
    sys::waitset_add(waitset, accept, signal::READABLE, KEY_ACCEPT).map_err(at("wait"))?;
    sys::waitset_add(waitset, irq, signal::SIGNALED, KEY_IRQ).map_err(at("wait"))?;
    println!("input-ps2: keyboard ready (configuration {config:#04x})");
    let mut decoder = Set1::default();
    let mut clients: Vec<Option<Handle>> = Vec::new();
    let mut results = [WaitResult::default(); 16];
    loop {
        let n = sys::waitset_wait(waitset, &mut results, 0).map_err(at("waitset_wait"))?;
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => accept_clients(accept, waitset, &mut clients),
                KEY_IRQ => {
                    let mut events = Vec::new();
                    loop {
                        while port.status() & OUTPUT_FULL != 0 {
                            let from_mouse = port.status() & FROM_MOUSE != 0;
                            let Ok(byte) = sys::ioport_read(port.data, 0, 1) else {
                                break;
                            };
                            if !from_mouse && let Some(e) = decoder.feed(byte as u8) {
                                events.push(e.at(vros_rt::clock_ns()));
                            }
                        }
                        let _ = sys::interrupt_ack(irq);
                        // IRQ 1 is edge-triggered: a byte that arrived
                        // before the acknowledgement raised no new signal.
                        if port.status() & OUTPUT_FULL == 0 {
                            break;
                        }
                    }
                    broadcast(&mut clients, &events, waitset);
                }
                k => answer(&mut clients, (k - KEY_CLIENT) as usize, waitset),
            }
        }
    }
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
