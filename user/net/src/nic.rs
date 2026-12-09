//! The network card as `smoltcp` sees it: a frame-protocol connection to
//! the driver (`vros_abi::netproto::frame`). Slots `0..RX_SLOTS` of the data
//! area are receive buffers, kept posted; the rest carry frames out.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use smoltcp::phy::{self, DeviceCapabilities, Medium};
use smoltcp::time::Instant;
use vros_block::{Client, Request};
use vros_rt::blkproto::ENTRIES;
use vros_rt::netproto::frame::{FRAME_MAX, Info, SLOT, op};

/// Receive slots (the rest of [`ENTRIES`] transmit).
const RX_SLOTS: u32 = 48;

pub struct Nic {
    pub client: Client<Info>,
    /// Received frames not yet handed to the stack: slot and length.
    ready: VecDeque<(u32, usize)>,
    /// Transmit slots the driver is done with.
    tx_free: Vec<u32>,
    /// Requests pushed since the last doorbell.
    unkicked: bool,
    pub rx_frames: u64,
    pub tx_frames: u64,
}

impl Nic {
    pub fn new(client: Client<Info>) -> Self {
        let mut nic = Self {
            client,
            ready: VecDeque::new(),
            tx_free: (RX_SLOTS..ENTRIES).collect(),
            unkicked: false,
            rx_frames: 0,
            tx_frames: 0,
        };
        for slot in 0..RX_SLOTS {
            nic.post(slot);
        }
        nic.kick();
        nic
    }

    fn post(&mut self, slot: u32) {
        let r = Request {
            op: op::RECEIVE,
            id: slot,
            lba: 0,
            sectors: SLOT as u32,
            offset: u64::from(slot) * SLOT as u64,
        };
        if self.client.push(r).is_ok() {
            self.unkicked = true;
        }
    }

    /// Rings the driver's doorbell if requests were added.
    pub fn kick(&mut self) {
        if self.unkicked {
            self.unkicked = false;
            let _ = self.client.kick();
        }
    }

    /// Takes the driver's completions.
    pub fn reap(&mut self) {
        while let Some(c) = self.client.poll() {
            if c.id < RX_SLOTS {
                if c.status == 0 && c.bytes > 0 {
                    self.ready.push_back((c.id, c.bytes as usize));
                } else {
                    self.post(c.id);
                }
            } else if c.id < ENTRIES {
                self.tx_free.push(c.id);
            }
        }
    }
}

pub struct Rx {
    frame: [u8; SLOT],
    len: usize,
}

pub struct Tx<'a> {
    nic: &'a mut Nic,
}

impl phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.frame[..self.len])
    }
}

impl phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = [0u8; SLOT];
        let len = len.min(FRAME_MAX);
        let result = f(&mut frame[..len]);
        // `transmit` only hands out a token when a slot is free.
        if let Some(slot) = self.nic.tx_free.pop() {
            let offset = u64::from(slot) * SLOT as u64;
            self.nic
                .client
                .data()
                .copy_in(offset as usize, &frame[..len]);
            let r = Request {
                op: op::TRANSMIT,
                id: slot,
                lba: 0,
                sectors: len as u32,
                offset,
            };
            if self.nic.client.push(r).is_ok() {
                self.nic.unkicked = true;
                self.nic.tx_frames += 1;
            } else {
                self.nic.tx_free.push(slot);
            }
        }
        result
    }
}

impl phy::Device for Nic {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _now: Instant) -> Option<(Rx, Tx<'_>)> {
        if self.tx_free.is_empty() {
            return None;
        }
        let (slot, len) = self.ready.pop_front()?;
        let mut rx = Rx {
            frame: [0; SLOT],
            len: len.min(SLOT),
        };
        self.client
            .data()
            .copy_out(slot as usize * SLOT, &mut rx.frame[..rx.len]);
        self.post(slot);
        self.rx_frames += 1;
        Some((rx, Tx { nic: self }))
    }

    fn transmit(&mut self, _now: Instant) -> Option<Tx<'_>> {
        if self.tx_free.is_empty() {
            None
        } else {
            Some(Tx { nic: self })
        }
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = FRAME_MAX;
        caps
    }
}
