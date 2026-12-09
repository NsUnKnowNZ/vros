//! The USB protocols (ARCHITECTURE.md §8.3, docs/plans/M11.md).
//!
//! **Bus** (a host controller driver and `devmgr`): a driver whose manifest
//! entry says `bus = "usb"` gets a `bus` channel. For each interface of a
//! device it has configured it sends one [`Attach`] message with one
//! handle, the interface's **opener** channel. `devmgr` starts the class
//! driver the manifest matches and sends, on the opener, [`SESSION`] with
//! one handle: the controller's end of a new session channel, whose other
//! end the class driver gets as capability `usb`. When the device leaves,
//! the controller closes the opener and every session of the interface.
//!
//! **Session** (a class driver and the controller): messages, not calls.
//! Each request is a [`Head`] (and for [`op::CONTROL`], the setup packet
//! and any data to send); each gets one answer, a [`Head`] with the same
//! `op` and `tag`, `status` ([`status`]) and `len` (bytes moved), then any
//! data read ([`op::CONTROL`] IN) or the [`Info`] body ([`op::INFO`]).
//! Answers come in the order transfers complete, not the order asked.

/// Message on an opener: the controller's end of a new session follows
/// as the one handle.
pub const SESSION: &[u8] = b"session";

/// Device speeds (as xHCI numbers them).
pub mod speed {
    pub const FULL: u8 = 1;
    pub const LOW: u8 = 2;
    pub const HIGH: u8 = 3;
    pub const SUPER: u8 = 4;

    /// A word for a speed.
    pub fn name(s: u8) -> &'static str {
        match s {
            FULL => "full speed",
            LOW => "low speed",
            HIGH => "high speed",
            SUPER => "SuperSpeed",
            _ => "unknown speed",
        }
    }
}

/// Session request operations.
pub mod op {
    /// The interface: [`Info`](super::Info) and the descriptors.
    pub const INFO: u8 = 1;
    /// A DMA buffer of `len` bytes (rounded up to 4 KiB) for transfers;
    /// the answer carries it as a memory object, and `offset` holds its
    /// number (what [`TRANSFER`] names in `buffer`). At most
    /// [`MAX_BUFFERS`](super::MAX_BUFFERS) per session.
    pub const BUFFER: u8 = 2;
    /// A control transfer on endpoint 0: the request carries the 8-byte
    /// setup packet, then for OUT the data; an IN answer carries the data.
    pub const CONTROL: u8 = 3;
    /// A bulk or interrupt transfer on `endpoint` (bit 7 set: IN), of
    /// `len` bytes at `offset` in buffer `buffer`.
    pub const TRANSFER: u8 = 4;
    /// Clears a halted (stalled) endpoint, in the controller and with
    /// `CLEAR_FEATURE(ENDPOINT_HALT)` on the device.
    pub const CLEAR_HALT: u8 = 5;
}

/// Answer statuses: 0, or a negative number.
pub mod status {
    pub const OK: i32 = 0;
    /// The device stalled the endpoint (clear it with `CLEAR_HALT`).
    pub const STALL: i32 = -32;
    /// The transfer failed (transaction error, babble, ...).
    pub const IO: i32 = -5;
    /// The device has gone.
    pub const GONE: i32 = -19;
    /// The request was malformed or names something that does not exist.
    pub const INVALID: i32 = -22;
}

/// Most buffers one session may hold.
pub const MAX_BUFFERS: usize = 8;
/// Most bytes of control data in one message.
pub const CONTROL_MAX: usize = 4096;
/// Most bytes one [`op::TRANSFER`] may move.
pub const TRANSFER_MAX: u32 = 1 << 20;

/// A request or answer header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Head {
    /// One of [`op`].
    pub op: u8,
    /// Endpoint address (bit 7: IN) for [`op::TRANSFER`] and
    /// [`op::CLEAR_HALT`].
    pub endpoint: u8,
    /// Buffer number for [`op::TRANSFER`].
    pub buffer: u8,
    /// The requester's number, repeated in the answer.
    pub tag: u32,
    /// Request: byte offset in the buffer. Answer: the status
    /// ([`status`]) as `u32`.
    pub offset: u32,
    /// Request: bytes to move (or the buffer size). Answer: bytes moved.
    pub len: u32,
}

impl Head {
    /// Encoded size in bytes.
    pub const SIZE: usize = 16;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out.fill(0);
        out[0] = self.op;
        out[1] = self.endpoint;
        out[2] = self.buffer;
        out[4..8].copy_from_slice(&self.tag.to_le_bytes());
        out[8..12].copy_from_slice(&self.offset.to_le_bytes());
        out[12..16].copy_from_slice(&self.len.to_le_bytes());
    }

    /// Decodes; `None` if `b` is too short.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let w = |i: usize| -> Option<u32> {
            Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
        };
        Some(Self {
            op: *b.first()?,
            endpoint: *b.get(1)?,
            buffer: *b.get(2)?,
            tag: w(4)?,
            offset: w(8)?,
            len: w(12)?,
        })
    }

    /// An answer's status.
    pub fn status(&self) -> i32 {
        self.offset as i32
    }

    /// The answer to this request: `status` and `len` bytes moved.
    pub fn answer(&self, status: i32, len: u32) -> Self {
        Self {
            offset: status as u32,
            len,
            ..*self
        }
    }
}

/// An [`Attach`] or [`Info`] path: root port, then hub ports, `.`
/// between them, then `:` and the interface number (`1.3:0`).
pub const PATH_MAX: usize = 32;

/// What a controller announces on `bus` for an interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attach {
    pub vendor: u16,
    pub product: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub interface: u8,
    /// One of [`speed`].
    pub speed: u8,
    pub path: [u8; PATH_MAX],
    pub path_len: u8,
}

impl Attach {
    /// Encoded size in bytes.
    pub const SIZE: usize = 16 + PATH_MAX;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out.fill(0);
        out[0..2].copy_from_slice(&self.vendor.to_le_bytes());
        out[2..4].copy_from_slice(&self.product.to_le_bytes());
        out[4] = self.class;
        out[5] = self.subclass;
        out[6] = self.protocol;
        out[7] = self.interface;
        out[8] = self.speed;
        out[9] = self.path_len;
        out[16..].copy_from_slice(&self.path);
    }

    /// Decodes; `None` if `b` is too short or the path too long.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b: &[u8; Self::SIZE] = b.get(..Self::SIZE)?.try_into().ok()?;
        let path_len = b[9];
        if usize::from(path_len) > PATH_MAX {
            return None;
        }
        let mut path = [0u8; PATH_MAX];
        path.copy_from_slice(&b[16..]);
        Some(Self {
            vendor: u16::from_le_bytes([b[0], b[1]]),
            product: u16::from_le_bytes([b[2], b[3]]),
            class: b[4],
            subclass: b[5],
            protocol: b[6],
            interface: b[7],
            speed: b[8],
            path,
            path_len,
        })
    }

    /// Sets the path (cut to [`PATH_MAX`] bytes).
    pub fn set_path(&mut self, p: &[u8]) {
        let n = p.len().min(PATH_MAX);
        self.path = [0; PATH_MAX];
        self.path[..n].copy_from_slice(&p[..n]);
        self.path_len = n as u8;
    }

    /// The path.
    pub fn path(&self) -> &[u8] {
        &self.path[..usize::from(self.path_len)]
    }
}

/// The body of an [`op::INFO`] answer: this fixed part, then the device
/// descriptor (18 bytes), then the whole configuration descriptor
/// (`config_len` bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub attach: Attach,
    /// Bytes of the configuration descriptor that follow.
    pub config_len: u16,
}

impl Info {
    /// Encoded size of the fixed part.
    pub const SIZE: usize = Attach::SIZE + 4;
    /// Bytes of the device descriptor.
    pub const DEVICE_DESCRIPTOR: usize = 18;

    /// Encodes the fixed part into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        let mut a = [0u8; Attach::SIZE];
        self.attach.encode(&mut a);
        out[..Attach::SIZE].copy_from_slice(&a);
        out[Attach::SIZE..Attach::SIZE + 2].copy_from_slice(&self.config_len.to_le_bytes());
        out[Attach::SIZE + 2..].fill(0);
    }

    /// Decodes the fixed part; `None` if `b` is too short.
    pub fn decode(b: &[u8]) -> Option<Self> {
        Some(Self {
            attach: Attach::decode(b)?,
            config_len: u16::from_le_bytes(b.get(Attach::SIZE..Attach::SIZE + 2)?.try_into().ok()?),
        })
    }
}

/// Standard requests and descriptor types.
pub mod std_request {
    pub const GET_STATUS: u8 = 0;
    pub const CLEAR_FEATURE: u8 = 1;
    pub const SET_FEATURE: u8 = 3;
    pub const SET_ADDRESS: u8 = 5;
    pub const GET_DESCRIPTOR: u8 = 6;
    pub const SET_CONFIGURATION: u8 = 9;
    /// `CLEAR_FEATURE` selector for an endpoint.
    pub const ENDPOINT_HALT: u16 = 0;
    pub const DESC_DEVICE: u8 = 1;
    pub const DESC_CONFIGURATION: u8 = 2;
    pub const DESC_INTERFACE: u8 = 4;
    pub const DESC_ENDPOINT: u8 = 5;
    pub const DESC_HID: u8 = 0x21;
    pub const DESC_REPORT: u8 = 0x22;
    pub const DESC_HUB: u8 = 0x29;
    pub const DESC_SS_ENDPOINT_COMPANION: u8 = 0x30;
}

/// An endpoint descriptor of interface `interface` (alternate setting 0)
/// in a configuration descriptor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Endpoint {
    /// Address (bit 7: IN).
    pub address: u8,
    /// Transfer type: 0 control, 1 isochronous, 2 bulk, 3 interrupt.
    pub kind: u8,
    pub max_packet: u16,
    pub interval: u8,
    /// SuperSpeed companion: max burst (0 if none).
    pub max_burst: u8,
}

/// Endpoint transfer types.
pub mod kind {
    pub const CONTROL: u8 = 0;
    pub const ISOCHRONOUS: u8 = 1;
    pub const BULK: u8 = 2;
    pub const INTERRUPT: u8 = 3;
}

/// The descriptors in a configuration descriptor, as (type, bytes).
pub fn descriptors(config: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut at = 0;
    core::iter::from_fn(move || {
        let len = usize::from(*config.get(at)?);
        if len < 2 || at + len > config.len() {
            return None;
        }
        let d = &config[at..at + len];
        at += len;
        Some((d[1], d))
    })
}

/// The endpoints of interface `interface` (alternate setting 0).
pub fn endpoints(config: &[u8], interface: u8) -> impl Iterator<Item = Endpoint> + '_ {
    let mut inside = false;
    let mut last: Option<Endpoint> = None;
    let mut list = descriptors(config).peekable();
    core::iter::from_fn(move || {
        loop {
            let Some((t, d)) = list.next() else {
                return last.take();
            };
            match t {
                std_request::DESC_INTERFACE if d.len() >= 9 => {
                    inside = d[2] == interface && d[3] == 0;
                    if let Some(e) = last.take() {
                        return Some(e);
                    }
                }
                std_request::DESC_ENDPOINT if inside && d.len() >= 7 => {
                    let e = Endpoint {
                        address: d[2],
                        kind: d[3] & 3,
                        max_packet: u16::from_le_bytes([d[4], d[5]]) & 0x7FF,
                        interval: d[6],
                        max_burst: 0,
                    };
                    if let Some(prev) = last.replace(e) {
                        return Some(prev);
                    }
                }
                std_request::DESC_SS_ENDPOINT_COMPANION if inside && d.len() >= 3 => {
                    if let Some(e) = last.as_mut() {
                        e.max_burst = d[2];
                    }
                }
                _ => {}
            }
        }
    })
}
