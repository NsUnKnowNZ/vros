//! `input-virtio`: the virtio-input driver, for keyboards and absolute
//! pointers (tablets). Started by `devmgr` with `device`, `domain` and
//! `accept`. The device's event queue holds 64 eight-byte buffers in a DMA
//! buffer. Each `EV_KEY` key becomes a HID usage event (`vros_input`); a
//! device with absolute axes is a pointer, whose `EV_ABS` X and Y become one
//! pointer event per report (scaled to `0..=POINTER_MAX`) and whose
//! `BTN_LEFT`/`RIGHT`/`MIDDLE` become button events. Events go to every
//! client. A client may call its channel (any message) to learn that the
//! driver has taken it on.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use vros_input::{Event, button_from_linux, scale_axis, usage_from_linux};
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::{Error, WaitResult, env, pci, perm, println, signal};
use vros_virtio::{Part, Queue, Transport};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const QUEUE_SIZE: u16 = 64;
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
/// The wheel axis of `EV_REL`.
const REL_WHEEL: u16 = 8;
/// What QEMU sends for a wheel step without a wheel axis.
const BTN_GEAR_DOWN: u16 = 0x150;
const BTN_GEAR_UP: u16 = 0x151;
/// virtio-input configuration selectors.
const CFG_ID_NAME: u8 = 0x01;
const CFG_EV_BITS: u8 = 0x11;
const CFG_ABS_INFO: u8 = 0x12;
/// Where the configuration's data starts.
const CFG_DATA: usize = 8;
const KEY_ACCEPT: u64 = 0;
const KEY_IRQ: u64 = 1;
const KEY_CLIENT: u64 = 1 << 32;

fn main() -> i32 {
    let (Some(device), Some(domain), Some(accept)) = (
        env::capability("device"),
        env::capability("domain"),
        env::capability("accept"),
    ) else {
        println!("input-virtio: missing device, domain or accept capability");
        return 1;
    };
    match run(device, domain, accept) {
        Ok(()) => 0,
        Err((what, e)) => {
            println!("input-virtio: {what}: {e:?}");
            1
        }
    }
}

fn run(device: Handle, domain: Handle, accept: Handle) -> Result<(), (&'static str, Error)> {
    let at = |what| move |e| (what, e);
    let command = sys::pci_config_read(device, pci::COMMAND, 2).map_err(at("config read"))?;
    sys::pci_config_write(
        device,
        pci::COMMAND,
        2,
        command | u32::from(pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER),
    )
    .map_err(at("enable decoding and bus mastering"))?;
    let transport = Transport::new(device).map_err(at("virtio transport"))?;
    transport.negotiate(0).map_err(at("feature negotiation"))?;
    let name = device_name(&transport);
    let axes = pointer_axes(&transport);
    let size = transport.queue_max(0).min(QUEUE_SIZE);
    let mut queue = Queue::new(domain, size).map_err(at("event queue"))?;
    let irq = sys::interrupt_bind(device, 0).map_err(at("MSI-X entry 0"))?;
    transport
        .queue_enable(0, &mut queue, 0)
        .map_err(at("queue enable"))?;
    let (mo, iova) = sys::dma_buffer_create(domain, 4096).map_err(at("event buffers"))?;
    let bufs = Registers::from_mapping(
        sys::vm_map(mo, 0, 4096, perm::READ | perm::WRITE).map_err(at("map buffers"))?,
    );
    // Which buffer each head descriptor carries.
    let mut buffer_of = [0u16; 256];
    let give = |queue: &mut Queue, buffer_of: &mut [u16; 256], k: u16| {
        let part = Part {
            addr: iova + u64::from(k) * 8,
            len: 8,
            device_writes: true,
        };
        if let Some(desc) = queue.submit(&[part]) {
            buffer_of[usize::from(desc)] = k;
        }
    };
    for k in 0..size {
        give(&mut queue, &mut buffer_of, k);
    }
    transport.driver_ok();
    transport.notify(&queue);
    let waitset = sys::waitset_create().map_err(at("waitset"))?;
    sys::waitset_add(waitset, accept, signal::READABLE, KEY_ACCEPT).map_err(at("wait"))?;
    sys::waitset_add(waitset, irq, signal::SIGNALED, KEY_IRQ).map_err(at("wait"))?;
    let kind = if axes.is_some() {
        "pointer"
    } else {
        "keyboard"
    };
    println!("input-virtio: {kind} ready ({name}), {size} event buffers");
    let mut pointer = Pointer {
        axes: axes.unwrap_or_default(),
        ..Pointer::default()
    };
    let mut clients: Vec<Option<Handle>> = Vec::new();
    let mut results = [WaitResult::default(); 16];
    loop {
        let n = sys::waitset_wait(waitset, &mut results, 0).map_err(at("waitset_wait"))?;
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => accept_clients(accept, waitset, &mut clients),
                KEY_IRQ => {
                    let mut events = Vec::new();
                    let now = vros_rt::clock_ns();
                    while let Some((desc, _)) = queue.take_used() {
                        let k = buffer_of[usize::from(desc)];
                        let at = usize::from(k) * 8;
                        let kind = bufs.read::<u16>(at).unwrap_or(0);
                        let code = bufs.read::<u16>(at + 2).unwrap_or(0);
                        let value = bufs.read::<u32>(at + 4).unwrap_or(0);
                        give(&mut queue, &mut buffer_of, k);
                        let from = events.len();
                        pointer.feed(kind, code, value, &mut events);
                        for e in &mut events[from..] {
                            e.time_ns = now;
                        }
                    }
                    transport.notify(&queue);
                    let _ = sys::interrupt_ack(irq);
                    broadcast(&mut clients, &events, waitset);
                }
                k => answer(&mut clients, (k - KEY_CLIENT) as usize, waitset),
            }
        }
    }
}

/// The device's name (configuration `ID_NAME`).
fn device_name(t: &Transport) -> alloc::string::String {
    let len = select(t, CFG_ID_NAME, 0).min(64);
    let bytes: Vec<u8> = (0..len).map(|i| t.config::<u8>(CFG_DATA + i)).collect();
    alloc::string::String::from_utf8_lossy(&bytes).into_owned()
}

/// Selects a configuration item; its size in bytes (0: the device has
/// none).
fn select(t: &Transport, sel: u8, subsel: u8) -> usize {
    t.config_write::<u8>(0, sel);
    t.config_write::<u8>(1, subsel);
    usize::from(t.config::<u8>(2))
}

/// `(min, max)` of the X and Y axes if the device reports absolute
/// positions (`EV_ABS` with `ABS_X` and `ABS_Y`).
fn pointer_axes(t: &Transport) -> Option<[(i32, i32); 2]> {
    let size = select(t, CFG_EV_BITS, EV_ABS as u8);
    // ABS_X and ABS_Y are bits 0 and 1 of the first byte.
    if size == 0 || t.config::<u8>(CFG_DATA) & 3 != 3 {
        return None;
    }
    let mut axes = [(0, 0); 2];
    for (axis, range) in axes.iter_mut().enumerate() {
        if select(t, CFG_ABS_INFO, axis as u8) < 8 {
            return None;
        }
        *range = (
            t.config::<u32>(CFG_DATA) as i32,
            t.config::<u32>(CFG_DATA + 4) as i32,
        );
    }
    Some(axes)
}

/// Pointer state between reports.
#[derive(Default)]
struct Pointer {
    axes: [(i32, i32); 2],
    x: u16,
    y: u16,
    moved: bool,
}

impl Pointer {
    /// Turns one virtio-input event into `vros_input` events.
    fn feed(&mut self, kind: u16, code: u16, value: u32, events: &mut Vec<Event>) {
        match kind {
            // value 2 is auto-repeat: not a new key change.
            EV_KEY if matches!(code, BTN_GEAR_DOWN | BTN_GEAR_UP) => {
                if value == 1 {
                    self.flush(events);
                    let delta = if code == BTN_GEAR_UP { 1 } else { -1 };
                    events.push(Event::wheel(delta, self.x, self.y));
                }
            }
            EV_REL if code == REL_WHEEL => {
                self.flush(events);
                let delta = (value as i32).clamp(-127, 127) as i8;
                if delta != 0 {
                    events.push(Event::wheel(delta, self.x, self.y));
                }
            }
            EV_KEY if value < 2 => {
                if let Some(usage) = usage_from_linux(code) {
                    events.push(Event::key(usage, value == 1));
                } else if let Some(button) = button_from_linux(code) {
                    self.flush(events);
                    events.push(Event::button(button, value == 1, self.x, self.y));
                }
            }
            EV_ABS if code < 2 => {
                let (min, max) = self.axes[usize::from(code)];
                let v = scale_axis(value as i32, min, max);
                if code == 0 {
                    self.x = v;
                } else {
                    self.y = v;
                }
                self.moved = true;
            }
            EV_SYN => self.flush(events),
            _ => {}
        }
    }

    /// The pending move, if any.
    fn flush(&mut self, events: &mut Vec<Event>) {
        if core::mem::take(&mut self.moved) {
            events.push(Event::pointer(self.x, self.y));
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
