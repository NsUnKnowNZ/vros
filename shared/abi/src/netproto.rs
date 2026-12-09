//! The network protocols (ARCHITECTURE.md §8.3, docs/plans/M9.md).
//!
//! **Frames** (between a network driver and `net`, from `devmgr`, class
//! `net`): the same shared ring, data area and doorbells as
//! [`blkproto`](crate::blkproto), with [`frame::op`] operations. A request's
//! `sectors` field carries a byte length and `lba` is unused; the data area
//! is cut into [`frame::SLOT`]-byte slots. [`frame::op::RECEIVE`] posts an
//! empty slot that the driver completes with a received frame's length;
//! [`frame::op::TRANSMIT`] sends the frame in a slot and completes once the
//! device is done with it. Frames are Ethernet frames without the frame
//! check sequence. [`frame::INFO`] answers with an `i32` status, then
//! [`frame::Info`], and the four handles of `blkproto`.
//!
//! **Sockets** (between `net` and its clients, over the channel that is the
//! network capability): see [`sock`].

/// The frame protocol.
pub mod frame {
    /// Call: the MAC address, MTU and the shared objects.
    pub const INFO: &[u8] = b"info";

    /// Request operations.
    pub mod op {
        /// Post an empty slot for a received frame.
        pub const RECEIVE: u8 = 1;
        /// Send the frame in a slot.
        pub const TRANSMIT: u8 = 2;
    }

    /// Bytes per frame slot in the data area.
    pub const SLOT: usize = 2048;
    /// Largest frame (1500-byte MTU plus the 14-byte Ethernet header).
    pub const FRAME_MAX: usize = 1514;

    /// What [`INFO`] returns after the status.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Info {
        /// The device's Ethernet address.
        pub mac: [u8; 6],
        /// Largest IP packet.
        pub mtu: u16,
        /// Whether the link is up (as the device reported at `info`).
        pub link_up: bool,
        /// Bytes in the data area.
        pub data_bytes: u64,
    }

    impl Info {
        /// Encoded size in bytes.
        pub const SIZE: usize = 32;

        /// Encodes into `out`.
        pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
            out.fill(0);
            out[0..6].copy_from_slice(&self.mac);
            out[6..8].copy_from_slice(&self.mtu.to_le_bytes());
            out[8] = u8::from(self.link_up);
            out[16..24].copy_from_slice(&self.data_bytes.to_le_bytes());
        }

        /// Decodes from `b`.
        pub fn decode(b: &[u8; Self::SIZE]) -> Self {
            let mut mac = [0; 6];
            mac.copy_from_slice(&b[0..6]);
            Self {
                mac,
                mtu: u16::from_le_bytes([b[6], b[7]]),
                link_up: b[8] != 0,
                data_bytes: u64::from_le_bytes(b[16..24].try_into().unwrap_or([0; 8])),
            }
        }
    }
}

/// The socket protocol, spoken by `net` to the holders of the network
/// capability (a channel to `net`).
///
/// Every request is a call: a [`HEAD`]-byte header (`op` u8 at 0, socket
/// id u32 at 4, flags u32 at 8, timeout in ns u64 at 16 (0: none), IPv4
/// address at 24, port u16 at 28, length u32 at 32), then data (a name, or
/// bytes to send). The reply is an `i32` status (0 or an `Error` code),
/// then the op's body. A request that cannot be answered yet (a `recv`
/// with nothing received, a `connect` in progress, an `accept` with nobody
/// waiting, a `send` with a full buffer) is answered when it can be, when
/// its timeout passes (`TimedOut`), or at once with `ShouldWait` if it has
/// [`flag::NONBLOCK`]. The caller must not give the call a deadline of its
/// own: a reply it stops waiting for would lose data.
///
/// Socket ids belong to the connection; closing the channel closes its
/// sockets.
pub mod sock {
    /// Request header bytes.
    pub const HEAD: usize = 40;
    /// Most data bytes in one request or reply.
    pub const DATA_MAX: usize = 60 << 10;

    /// Operations.
    pub mod op {
        /// Data: a host name. Body: count u32, then IPv4 addresses.
        pub const RESOLVE: u8 = 1;
        /// Address and port. Body: the new socket id u32 (answered once
        /// connected).
        pub const TCP_CONNECT: u8 = 2;
        /// Address and port (0: any). Body: socket id u32, local port u16.
        pub const TCP_LISTEN: u8 = 3;
        /// A listening socket. Body: the connection's socket id u32, the
        /// peer's address (4 bytes) and port u16.
        pub const ACCEPT: u8 = 4;
        /// Data. Body: bytes taken u32 (at least 1 unless the data was
        /// empty).
        pub const SEND: u8 = 5;
        /// Length: most bytes wanted. Body: the bytes (none: end of
        /// stream).
        pub const RECV: u8 = 6;
        /// Flags: [`super::shut`] bits.
        pub const SHUTDOWN: u8 = 7;
        /// Closes the socket (a TCP connection closes gracefully).
        pub const CLOSE: u8 = 8;
        /// Address and port (0: any). Body: socket id u32, local port u16.
        pub const UDP_BIND: u8 = 9;
        /// Address, port and data. Body: bytes sent u32.
        pub const SEND_TO: u8 = 10;
        /// Length: most bytes wanted. Body: sender address (4 bytes), port
        /// u16, 2 bytes of padding, then the datagram (cut to length).
        pub const RECV_FROM: u8 = 11;
        /// Body: local address, local port u16, 2 bytes padding, peer
        /// address, peer port u16, 2 bytes padding (zero when none).
        pub const ADDRS: u8 = 12;
        /// Body: the network panel's text (link, address, sockets).
        pub const STATUS: u8 = 13;
        /// Flags: an [`super::opt`] option; length: its value.
        pub const SET: u8 = 14;
        /// With one handle: a `Charge` on the client's account. `net`
        /// bills its work for this connection to it and reports the bytes
        /// it moves (`charge_report`). `std` sends one before its first
        /// request.
        pub const CHARGE: u8 = 15;
        /// Data: a name. Reply: one handle, a new connection to `net` (a
        /// network capability) for a program this client starts; `net`
        /// shows it as `<this client>/<name>`.
        pub const OPEN: u8 = 16;
    }

    /// Request flags.
    pub mod flag {
        /// Answer at once (`ShouldWait`) instead of waiting.
        pub const NONBLOCK: u32 = 1;
        /// `RECV`, `RECV_FROM`: leave the data queued.
        pub const PEEK: u32 = 2;
    }

    /// `SHUTDOWN` flags.
    pub mod shut {
        /// No more receiving.
        pub const READ: u32 = 1;
        /// No more sending (TCP sends FIN).
        pub const WRITE: u32 = 2;
    }

    /// `SET` options.
    pub mod opt {
        /// TCP: 1 turns Nagle's algorithm off.
        pub const NODELAY: u32 = 1;
        /// Time to live of outgoing packets (1..=255).
        pub const TTL: u32 = 2;
    }

    /// A request header.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Head {
        /// [`op`].
        pub op: u8,
        /// The socket.
        pub socket: u32,
        /// [`flag`], [`shut`] or [`opt`] bits.
        pub flags: u32,
        /// How long the request may wait, in ns (0: no limit).
        pub timeout_ns: u64,
        /// IPv4 address.
        pub addr: [u8; 4],
        /// Port.
        pub port: u16,
        /// A length.
        pub len: u32,
    }

    impl Head {
        /// Encodes into `out`.
        pub fn encode(&self, out: &mut [u8; HEAD]) {
            out.fill(0);
            out[0] = self.op;
            out[4..8].copy_from_slice(&self.socket.to_le_bytes());
            out[8..12].copy_from_slice(&self.flags.to_le_bytes());
            out[16..24].copy_from_slice(&self.timeout_ns.to_le_bytes());
            out[24..28].copy_from_slice(&self.addr);
            out[28..30].copy_from_slice(&self.port.to_le_bytes());
            out[32..36].copy_from_slice(&self.len.to_le_bytes());
        }

        /// Decodes the start of a request.
        pub fn decode(b: &[u8]) -> Option<Self> {
            let b = b.first_chunk::<HEAD>()?;
            let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
            Some(Self {
                op: b[0],
                socket: u32_at(4),
                flags: u32_at(8),
                timeout_ns: u64::from_le_bytes(b[16..24].try_into().ok()?),
                addr: [b[24], b[25], b[26], b[27]],
                port: u16::from_le_bytes([b[28], b[29]]),
                len: u32_at(32),
            })
        }
    }
}
