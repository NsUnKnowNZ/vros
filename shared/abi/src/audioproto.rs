//! The audio protocols (ARCHITECTURE.md §8.3, docs/plans/M10.md).
//!
//! **PCM** (between an audio driver and `audio`, from `devmgr`, class
//! `audio`): see [`pcm`]. **Streams** (between `audio` and its clients):
//! see [`stream`].
//!
//! Samples everywhere are 48 kHz, signed 16-bit little endian, two
//! channels interleaved (a frame is [`FRAME_BYTES`] bytes).

/// Frames per second.
pub const RATE: u32 = 48_000;
/// Channels per frame.
pub const CHANNELS: u32 = 2;
/// Bytes per frame.
pub const FRAME_BYTES: usize = 4;

/// The PCM protocol: a driver's one output stream.
///
/// Requests are [`pcm::Request`] calls; replies are an `i32` status, then
/// a body. [`pcm::op::OPEN`] answers with [`pcm::Info`] and one handle: a
/// memory object holding the sample ring (bytes `0..ring_bytes`, which the
/// device reads) and, at `position_at`, the `u32` byte offset in the ring
/// the device has read up to, which the controller writes. The client
/// writes samples ahead of that position and calls [`pcm::op::START`];
/// [`pcm::op::STOP`] stops the device. One client at a time: a new
/// connection replaces the old one.
pub mod pcm {
    /// Request operations.
    pub mod op {
        /// Set up the stream: `period_frames` and `periods` (a ring of
        /// `periods` equal parts).
        pub const OPEN: u8 = 1;
        /// Start the device reading the ring from its beginning.
        pub const START: u8 = 2;
        /// Stop the device.
        pub const STOP: u8 = 3;
        /// Text describing the controller, codec and path.
        pub const STATUS: u8 = 4;
    }

    /// A request.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Request {
        /// One of [`op`].
        pub op: u8,
        /// Frames per period ([`op::OPEN`]).
        pub period_frames: u32,
        /// Periods in the ring ([`op::OPEN`]).
        pub periods: u32,
    }

    impl Request {
        /// Encoded size in bytes.
        pub const SIZE: usize = 12;

        /// Encodes into `out`.
        pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
            out.fill(0);
            out[0] = self.op;
            out[4..8].copy_from_slice(&self.period_frames.to_le_bytes());
            out[8..12].copy_from_slice(&self.periods.to_le_bytes());
        }

        /// Decodes; `None` if `b` is too short.
        pub fn decode(b: &[u8]) -> Option<Self> {
            let w = |i: usize| -> Option<u32> {
                Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
            };
            Some(Self {
                op: *b.first()?,
                period_frames: w(4)?,
                periods: w(8)?,
            })
        }
    }

    /// What [`op::OPEN`] returns after the status.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Info {
        /// Frames per period.
        pub period_frames: u32,
        /// Periods in the ring.
        pub periods: u32,
        /// Bytes of samples at the start of the memory object.
        pub ring_bytes: u32,
        /// Where the device's read position (`u32`, bytes into the ring)
        /// is in the memory object.
        pub position_at: u32,
        /// Bytes to map.
        pub map_bytes: u32,
    }

    impl Info {
        /// Encoded size in bytes.
        pub const SIZE: usize = 20;

        /// Encodes into `out`.
        pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
            for (i, v) in [
                self.period_frames,
                self.periods,
                self.ring_bytes,
                self.position_at,
                self.map_bytes,
            ]
            .into_iter()
            .enumerate()
            {
                out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        }

        /// Decodes; `None` if `b` is too short.
        pub fn decode(b: &[u8]) -> Option<Self> {
            let w = |i: usize| -> Option<u32> {
                Some(u32::from_le_bytes(
                    b.get(i * 4..i * 4 + 4)?.try_into().ok()?,
                ))
            };
            Some(Self {
                period_frames: w(0)?,
                periods: w(1)?,
                ring_bytes: w(2)?,
                position_at: w(3)?,
                map_bytes: w(4)?,
            })
        }
    }
}

/// The stream protocol: what programs that play sound speak to `audio`.
///
/// Requests are a [`stream::Head`] and its data; replies are an `i32`
/// status, then a body. [`stream::op::OPEN`] (data: the stream's name)
/// answers with [`stream::Opened`] and two handles: a memory object (a
/// [`stream::HEADER`]-byte header, then a ring of `capacity` frames) and an
/// event `audio` signals each time it takes frames. The client writes
/// frames at ring index `written % capacity`, then stores the new
/// `written` total at [`stream::WRITTEN`]; `audio` stores what it has taken
/// at [`stream::TAKEN`]. Room is `capacity - (written - taken)`.
pub mod stream {
    /// Request operations.
    pub mod op {
        /// Open a stream (data: its name, at most 32 bytes).
        pub const OPEN: u8 = 1;
        /// Close `stream` once its frames have played.
        pub const CLOSE: u8 = 2;
        /// Set a volume, `value` percent (0-100): of `stream` if it is not
        /// 0, else of the stream named by the data (`client/name`, only for
        /// the client named `shell`), or the master volume for `master`.
        pub const VOLUME: u8 = 3;
        /// The audio panel as text (the whole panel for the client named
        /// `shell`, else this client's streams).
        pub const STATUS: u8 = 4;
    }

    /// Bytes of the shared header before the ring.
    pub const HEADER: usize = 64;
    /// Header: frames the client has written (`u64`).
    pub const WRITTEN: usize = 0;
    /// Header: frames `audio` has taken (`u64`).
    pub const TAKEN: usize = 8;
    /// Header: times `audio` found less than a period to take (`u64`).
    pub const UNDERRUNS: usize = 16;
    /// Header: volume percent (`u32`, set by `audio`).
    pub const VOLUME: usize = 24;
    /// Longest stream name.
    pub const NAME_MAX: usize = 32;

    /// A request's head.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Head {
        /// One of [`op`].
        pub op: u8,
        /// A stream number from [`Opened`], or 0.
        pub stream: u32,
        /// An operation's value.
        pub value: u32,
        /// Bytes of data after the head.
        pub len: u32,
    }

    impl Head {
        /// Encoded size in bytes.
        pub const SIZE: usize = 16;

        /// Encodes into `out`.
        pub fn encode(&self, out: &mut [u8]) {
            out[..Self::SIZE].fill(0);
            out[0] = self.op;
            out[4..8].copy_from_slice(&self.stream.to_le_bytes());
            out[8..12].copy_from_slice(&self.value.to_le_bytes());
            out[12..16].copy_from_slice(&self.len.to_le_bytes());
        }

        /// Decodes; `None` if `b` is too short.
        pub fn decode(b: &[u8]) -> Option<Self> {
            let w = |i: usize| -> Option<u32> {
                Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
            };
            Some(Self {
                op: *b.first()?,
                stream: w(4)?,
                value: w(8)?,
                len: w(12)?,
            })
        }
    }

    /// What [`op::OPEN`] returns after the status.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Opened {
        /// The stream's number on this connection.
        pub stream: u32,
        /// Frames in the ring.
        pub capacity: u32,
        /// Frames `audio` takes each period.
        pub period_frames: u32,
        /// Bytes to map (header and ring).
        pub map_bytes: u32,
    }

    impl Opened {
        /// Encoded size in bytes.
        pub const SIZE: usize = 16;

        /// Encodes into `out`.
        pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
            for (i, v) in [
                self.stream,
                self.capacity,
                self.period_frames,
                self.map_bytes,
            ]
            .into_iter()
            .enumerate()
            {
                out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        }

        /// Decodes; `None` if `b` is too short.
        pub fn decode(b: &[u8]) -> Option<Self> {
            let w = |i: usize| -> Option<u32> {
                Some(u32::from_le_bytes(
                    b.get(i * 4..i * 4 + 4)?.try_into().ok()?,
                ))
            };
            Some(Self {
                stream: w(0)?,
                capacity: w(1)?,
                period_frames: w(2)?,
                map_bytes: w(3)?,
            })
        }
    }
}
