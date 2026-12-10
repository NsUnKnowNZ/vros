//! The WebM reader (WebM is the part of Matroska that sites use: VP8, VP9
//! or AV1 video and Opus or Vorbis sound).
//!
//! It is fed, not asked: [`Reader::push`] takes the file's bytes in
//! pieces of any size, in the order they are in the file, and
//! [`Reader::pull`] gives what those bytes held so far. That is the shape
//! a page's `SourceBuffer` needs, where the page appends a file's start
//! (its "initialization segment": the tracks) and then clusters of
//! packets from anywhere in the file, and it serves a plain file read
//! front to back just as well.
//!
//! ```ignore
//! let mut reader = vros_media::webm::Reader::new();
//! reader.push(&bytes);
//! while let Some(event) = reader.pull()? {
//!     match event {
//!         Event::Head(head) => { /* the tracks: set decoders up */ }
//!         Event::Packet(packet) => { /* one frame of one track */ }
//!         Event::Cues(cues) => { /* where to jump to for a time */ }
//!     }
//! }
//! ```
//!
//! Written from the format's documents: RFC 8794 (EBML), RFC 9559
//! (Matroska) and the WebM container guidelines.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use crate::Error;
use crate::ebml::{self, children};

#[cfg(test)]
mod tests;

// Element ids, as the documents write them.
const EBML: u32 = 0x1A45_DFA3;
const EBML_READ_VERSION: u32 = 0x42F7;
const EBML_MAX_ID_LENGTH: u32 = 0x42F2;
const EBML_MAX_SIZE_LENGTH: u32 = 0x42F3;
const DOC_TYPE: u32 = 0x4282;
const DOC_TYPE_READ_VERSION: u32 = 0x4285;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const DURATION: u32 = 0x4489;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const FLAG_ENABLED: u32 = 0xB9;
const FLAG_DEFAULT: u32 = 0x88;
const DEFAULT_DURATION: u32 = 0x23_E383;
const NAME: u32 = 0x536E;
const LANGUAGE: u32 = 0x22_B59C;
const CODEC_ID: u32 = 0x86;
const CODEC_PRIVATE: u32 = 0x63A2;
const CODEC_DELAY: u32 = 0x56AA;
const SEEK_PRE_ROLL: u32 = 0x56BB;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const DISPLAY_WIDTH: u32 = 0x54B0;
const DISPLAY_HEIGHT: u32 = 0x54BA;
const DISPLAY_UNIT: u32 = 0x54B2;
const ALPHA_MODE: u32 = 0x53C0;
const COLOUR: u32 = 0x55B0;
const MATRIX_COEFFICIENTS: u32 = 0x55B1;
const BITS_PER_CHANNEL: u32 = 0x55B2;
const RANGE: u32 = 0x55B9;
const TRANSFER_CHARACTERISTICS: u32 = 0x55BA;
const PRIMARIES: u32 = 0x55BB;
const AUDIO: u32 = 0xE1;
const SAMPLING_FREQUENCY: u32 = 0xB5;
const OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
const CHANNELS: u32 = 0x9F;
const BIT_DEPTH: u32 = 0x6264;
const CONTENT_ENCODINGS: u32 = 0x6D80;
const CLUSTER: u32 = 0x1F43_B675;
const TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const BLOCK_DURATION: u32 = 0x9B;
const REFERENCE_BLOCK: u32 = 0xFB;
const DISCARD_PADDING: u32 = 0x75A2;
const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
const CUE_CLUSTER_POSITION: u32 = 0xF1;

/// The largest element the reader holds whole (a frame, the tracks, the
/// cues) unless [`Reader::with_limit`] says otherwise. Clusters and the
/// file itself are never held whole.
pub const HELD_MAX: usize = 64 << 20;

/// What a track's data is, by its codec name in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Vp8,
    Vp9,
    Av1,
    Opus,
    Vorbis,
    /// Something WebM does not name; [`Track::codec_id`] has the name.
    Other,
}

/// How a video track says its colours are to be read. Each number is the
/// one the video standards use (ISO/IEC 23091-2); `None` where the file
/// does not say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Colour {
    /// Which matrix turns Y, Cb, Cr into red, green, blue (1 = BT.709,
    /// 5 and 6 = BT.601, 9 = BT.2020).
    pub matrix: Option<u8>,
    /// 1 = studio range (16 to 235), 2 = full range.
    pub range: Option<u8>,
    pub transfer: Option<u8>,
    pub primaries: Option<u8>,
    pub bits: Option<u8>,
}

/// The picture side of a video track.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Video {
    /// The size of the coded picture, in samples.
    pub width: u32,
    pub height: u32,
    /// The size to show it at, where it differs (in samples of a square
    /// grid); otherwise the coded size again.
    pub display_width: u32,
    pub display_height: u32,
    /// The track carries a second picture per frame that says how
    /// see-through each sample is.
    pub alpha: bool,
    pub colour: Colour,
}

/// The sound side of an audio track.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Audio {
    /// Samples per second, as stored and as to be played.
    pub rate: f64,
    pub output_rate: f64,
    pub channels: u32,
    pub bit_depth: Option<u32>,
}

/// What kind of track it is.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Video(Video),
    Audio(Audio),
    /// Subtitles and the like: named, not read.
    Other,
}

/// One track of the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// The number packets name the track by.
    pub number: u64,
    pub kind: Kind,
    pub codec: Codec,
    /// The codec's name as the file has it, such as `V_VP9`.
    pub codec_id: String,
    /// What the codec needs before its first packet (for Opus its head,
    /// for Vorbis its three headers); empty when it needs nothing.
    pub private: Vec<u8>,
    /// How long each frame lasts in nanoseconds, where every frame of the
    /// track lasts the same.
    pub default_duration: Option<u64>,
    /// Nanoseconds of sound at the start that the decoder makes and that
    /// are not to be played (Opus).
    pub codec_delay: u64,
    /// Nanoseconds to decode before a place jumped to, for the sound
    /// there to be right (Opus).
    pub seek_pre_roll: u64,
    pub name: String,
    pub language: String,
    pub enabled: bool,
    pub default: bool,
    /// The track's data is encrypted or compressed by the container,
    /// neither of which this reader undoes: its packets are not usable.
    pub encoded: bool,
}

/// What the start of a file says: its tracks and its times.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Head {
    /// Nanoseconds in one unit of the file's own times.
    pub scale: u64,
    /// How long the file plays, in nanoseconds, where it says.
    pub duration: Option<u64>,
    pub tracks: Vec<Track>,
    /// Where in the stream the cues are, where the file's start says (a
    /// position to [`Reader::jump`] to).
    pub cues_at: Option<u64>,
}

/// One frame of one track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub track: u64,
    /// When it is shown or played, in nanoseconds from the file's start.
    pub time: i64,
    /// How long it lasts in nanoseconds, where the file or the track says.
    pub duration: Option<u64>,
    /// Decoding can start here.
    pub key: bool,
    /// Nanoseconds of decoded sound to drop from the end (negative: from
    /// the start); Opus's last packet has it.
    pub discard: i64,
    pub data: Vec<u8>,
}

/// A place decoding can start from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cue {
    /// Nanoseconds from the file's start.
    pub time: u64,
    pub track: u64,
    /// Where in the stream the cluster holding that time begins (a
    /// position to [`Reader::jump`] to). The cluster may begin earlier
    /// than the time: the track's key frame of exactly this time is in it.
    pub cluster: u64,
}

/// What [`Reader::pull`] gives.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The tracks: comes before any packet, and again each time the
    /// stream starts a new file (a page switching quality appends the
    /// other file's start).
    Head(Box<Head>),
    Packet(Packet),
    Cues(Vec<Cue>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    /// Before a file's first bytes.
    Top,
    /// Among the big parts of a file: tracks, clusters, cues.
    Segment,
    /// Among a cluster's blocks.
    Cluster,
}

/// The reader. See the module's description.
pub struct Reader {
    buf: Vec<u8>,
    /// Where in `buf` the bytes not yet used start.
    start: usize,
    /// The stream position of those bytes.
    at: u64,
    /// Bytes still to pass over without looking.
    skip: u64,
    limit: usize,
    level: Level,
    /// The file said it is WebM (or Matroska) and no segment followed yet.
    opened: bool,
    /// The stream position of the segment's contents, which positions in
    /// the file count from.
    segment_at: u64,
    head: Head,
    have_info: bool,
    have_tracks: bool,
    head_sent: bool,
    /// The cluster's time in the file's units, once read.
    cluster_time: Option<u64>,
    /// Bytes of the cluster not yet read; `None` when it does not say its
    /// size and ends where the next big part begins.
    cluster_left: Option<u64>,
    ready: VecDeque<Event>,
    failed: Option<Error>,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        Self::with_limit(HELD_MAX)
    }

    /// A reader that refuses any frame, track list or cue list of more
    /// than `limit` bytes.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            start: 0,
            at: 0,
            skip: 0,
            limit,
            level: Level::Top,
            opened: false,
            segment_at: 0,
            head: Head::default(),
            have_info: false,
            have_tracks: false,
            head_sent: false,
            cluster_time: None,
            cluster_left: None,
            ready: VecDeque::new(),
            failed: None,
        }
    }

    /// The next bytes of the stream.
    pub fn push(&mut self, data: &[u8]) {
        if self.failed.is_some() {
            return;
        }
        // What is passed over need not be kept first.
        let passed = usize::try_from(self.skip).unwrap_or(usize::MAX);
        let held = self.buf.len() - self.start;
        let data = if held == 0 && passed > 0 {
            let n = passed.min(data.len());
            self.skip -= n as u64;
            self.at += n as u64;
            &data[n..]
        } else {
            data
        };
        self.buf.drain(..self.start);
        self.start = 0;
        self.buf.extend_from_slice(data);
    }

    /// The stream position of the first byte not yet read.
    pub fn position(&self) -> u64 {
        self.at
    }

    /// How many bytes are held waiting for the rest of their element.
    pub fn held(&self) -> usize {
        self.buf.len() - self.start
    }

    /// Forgets the bytes not yet read and expects the start of a cluster
    /// (or of a file) next: what a page's `abort()` asks for. The tracks
    /// stay known; an error is forgotten.
    pub fn reset(&mut self) {
        self.buf.clear();
        self.start = 0;
        self.skip = 0;
        self.ready.clear();
        self.failed = None;
        self.cluster_time = None;
        self.cluster_left = None;
        if self.level == Level::Cluster || self.have_tracks {
            self.level = Level::Segment;
        } else {
            self.level = Level::Top;
            self.opened = false;
        }
    }

    /// Like [`Reader::reset`], and says that the next bytes pushed are
    /// the stream's from `position` on: a place a cue or the head named.
    pub fn jump(&mut self, position: u64) {
        self.reset();
        self.at = position;
    }

    /// What the bytes pushed so far hold next; `None` when the rest of an
    /// element has yet to come. After an error every call gives it again,
    /// until [`Reader::reset`].
    pub fn pull(&mut self) -> Result<Option<Event>, Error> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        let result = self.run();
        if let Err(e) = result {
            self.failed = Some(e);
            self.buf.clear();
            self.start = 0;
        }
        result
    }

    fn advance(&mut self, n: usize) {
        self.start += n;
        self.at += n as u64;
    }

    fn run(&mut self) -> Result<Option<Event>, Error> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Ok(Some(event));
            }
            if self.skip > 0 {
                let n = usize::try_from(self.skip)
                    .unwrap_or(usize::MAX)
                    .min(self.held());
                self.advance(n);
                self.skip -= n as u64;
                if self.skip > 0 {
                    return Ok(None);
                }
            }
            if self.level == Level::Cluster && self.cluster_left == Some(0) {
                self.level = Level::Segment;
            }
            let data = &self.buf[self.start..];
            let Some((id, id_len)) = ebml::id(data)? else {
                return Ok(None);
            };
            // A cluster that does not say its size ends at the next big
            // part, and those are the elements with four-byte ids.
            if self.level == Level::Cluster && self.cluster_left.is_none() && id_len == 4 {
                self.level = Level::Segment;
            }
            let Some((size, size_len)) = ebml::vint(&data[id_len..])? else {
                return Ok(None);
            };
            let header = id_len + size_len;

            // What to do with the element: step into it, hold it whole,
            // or pass over it.
            enum Do {
                Enter,
                Whole,
                Pass,
            }
            let what = match (self.level, id) {
                // A new file begins, wherever the last one stopped.
                (Level::Segment, EBML) => {
                    self.level = Level::Top;
                    Do::Whole
                }
                (Level::Top, EBML) => Do::Whole,
                (Level::Top | Level::Segment, SEGMENT) => {
                    if !self.opened {
                        return Err(Error::Invalid("not a WebM file"));
                    }
                    Do::Enter
                }
                (Level::Top, _) if !self.opened => {
                    return Err(Error::Invalid("not a WebM file"));
                }
                (Level::Segment, CLUSTER) => Do::Enter,
                (Level::Segment, SEEK_HEAD | INFO | TRACKS | CUES) => Do::Whole,
                (Level::Cluster, TIMESTAMP | SIMPLE_BLOCK | BLOCK_GROUP) => Do::Whole,
                _ => Do::Pass,
            };
            // Inside a cluster of a known size, no element may run past
            // its end.
            let inside = |left: Option<u64>, total: u64| match left {
                Some(left) if total > left => Err(Error::Invalid(
                    "an element runs past the end of its cluster",
                )),
                Some(left) => Ok(Some(left - total)),
                None => Ok(None),
            };
            match what {
                Do::Enter if id == SEGMENT => {
                    self.advance(header);
                    self.level = Level::Segment;
                    self.opened = false;
                    self.segment_at = self.at;
                    self.head = Head::default();
                    self.have_info = false;
                    self.have_tracks = false;
                    self.head_sent = false;
                }
                Do::Enter => {
                    // A cluster.
                    if !self.have_tracks {
                        return Err(Error::Invalid("a cluster before the tracks"));
                    }
                    self.advance(header);
                    self.level = Level::Cluster;
                    self.cluster_time = None;
                    self.cluster_left = size;
                    self.send_head();
                }
                Do::Whole => {
                    let size =
                        size.ok_or(Error::Invalid("an element that must say its size does not"))?;
                    let size = usize::try_from(size)
                        .ok()
                        .filter(|size| *size <= self.limit)
                        .ok_or(Error::TooLarge)?;
                    let total = header + size;
                    if self.level == Level::Cluster {
                        inside(self.cluster_left, total as u64)?;
                    }
                    if self.held() < total {
                        return Ok(None);
                    }
                    if self.level == Level::Cluster {
                        self.cluster_left = inside(self.cluster_left, total as u64)?;
                    }
                    let buf = core::mem::take(&mut self.buf);
                    let body = &buf[self.start + header..self.start + total];
                    let done = self.element(id, body);
                    self.buf = buf;
                    done?;
                    self.advance(total);
                }
                Do::Pass => {
                    let size =
                        size.ok_or(Error::Invalid("an element that must say its size does not"))?;
                    let total = (header as u64)
                        .checked_add(size)
                        .ok_or(Error::Invalid("an element's size is beyond any file"))?;
                    if self.level == Level::Cluster {
                        self.cluster_left = inside(self.cluster_left, total)?;
                    }
                    self.skip = total;
                }
            }
        }
    }

    /// Queues the head if it has not gone out for this file yet.
    fn send_head(&mut self) {
        if !self.head_sent {
            self.head_sent = true;
            if self.head.scale == 0 {
                self.head.scale = 1_000_000;
            }
            self.ready
                .push_back(Event::Head(Box::new(self.head.clone())));
        }
    }

    /// Reads an element whose bytes are all here.
    fn element(&mut self, id: u32, body: &[u8]) -> Result<(), Error> {
        match id {
            EBML => self.ebml(body)?,
            SEEK_HEAD => self.seek_head(body)?,
            INFO => {
                self.info(body)?;
                self.have_info = true;
                if self.have_tracks {
                    self.send_head();
                }
            }
            TRACKS => {
                self.tracks(body)?;
                self.have_tracks = true;
                if self.have_info {
                    self.send_head();
                }
            }
            CUES => self.cues(body)?,
            TIMESTAMP => self.cluster_time = Some(ebml::uint(body)?),
            SIMPLE_BLOCK => {
                self.block(body, None, None, 0)?;
            }
            BLOCK_GROUP => {
                let mut block = None;
                let mut key = true;
                let mut duration = None;
                let mut discard = 0;
                for child in children(body) {
                    let (id, body) = child?;
                    match id {
                        BLOCK => block = Some(body),
                        REFERENCE_BLOCK => key = false,
                        BLOCK_DURATION => duration = Some(ebml::uint(body)?),
                        DISCARD_PADDING => discard = ebml::sint(body)?,
                        _ => {}
                    }
                }
                let block = block.ok_or(Error::Invalid("a block group without a block"))?;
                self.block(block, Some(key), duration, discard)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn ebml(&mut self, body: &[u8]) -> Result<(), Error> {
        let mut doc_type = String::from("matroska");
        for child in children(body) {
            let (id, body) = child?;
            match id {
                EBML_READ_VERSION if ebml::uint(body)? > 1 => {
                    return Err(Error::Unsupported("a newer EBML than version 1"));
                }
                EBML_MAX_ID_LENGTH if ebml::uint(body)? > 4 => {
                    return Err(Error::Unsupported("element ids longer than four bytes"));
                }
                EBML_MAX_SIZE_LENGTH if ebml::uint(body)? > 8 => {
                    return Err(Error::Unsupported("element sizes longer than eight bytes"));
                }
                DOC_TYPE => doc_type = ebml::string(body),
                DOC_TYPE_READ_VERSION if ebml::uint(body)? > 4 => {
                    return Err(Error::Unsupported("a newer WebM than this reader knows"));
                }
                _ => {}
            }
        }
        if doc_type != "webm" && doc_type != "matroska" {
            return Err(Error::Unsupported("an EBML file that is not WebM"));
        }
        self.opened = true;
        Ok(())
    }

    fn seek_head(&mut self, body: &[u8]) -> Result<(), Error> {
        for child in children(body) {
            let (id, body) = child?;
            if id != SEEK {
                continue;
            }
            let mut target = 0;
            let mut position = None;
            for child in children(body) {
                let (id, body) = child?;
                match id {
                    SEEK_ID => target = ebml::uint(body)?,
                    SEEK_POSITION => position = Some(ebml::uint(body)?),
                    _ => {}
                }
            }
            if target == u64::from(CUES) {
                self.head.cues_at = position.and_then(|p| self.segment_at.checked_add(p));
            }
        }
        Ok(())
    }

    fn info(&mut self, body: &[u8]) -> Result<(), Error> {
        let mut scale = 1_000_000;
        let mut duration = None;
        for child in children(body) {
            let (id, body) = child?;
            match id {
                TIMESTAMP_SCALE => scale = ebml::uint(body)?,
                DURATION => duration = Some(ebml::float(body)?),
                _ => {}
            }
        }
        if scale == 0 {
            return Err(Error::Invalid("a time scale of nothing"));
        }
        self.head.scale = scale;
        // A float to nanoseconds: `as` stops at the ends of the range.
        self.head.duration = duration
            .filter(|d| d.is_finite() && *d >= 0.0)
            .map(|d| (d * scale as f64) as u64);
        Ok(())
    }

    fn tracks(&mut self, body: &[u8]) -> Result<(), Error> {
        self.head.tracks.clear();
        for child in children(body) {
            let (id, body) = child?;
            if id == TRACK_ENTRY {
                let track = track(body)?;
                if self.head.tracks.iter().any(|t| t.number == track.number) {
                    return Err(Error::Invalid("two tracks with one number"));
                }
                self.head.tracks.push(track);
            }
        }
        Ok(())
    }

    fn cues(&mut self, body: &[u8]) -> Result<(), Error> {
        let scale = if self.head.scale == 0 {
            1_000_000
        } else {
            self.head.scale
        };
        let mut cues = Vec::new();
        for child in children(body) {
            let (id, body) = child?;
            if id != CUE_POINT {
                continue;
            }
            let mut time = 0u64;
            let start = cues.len();
            for child in children(body) {
                let (id, body) = child?;
                match id {
                    CUE_TIME => time = ebml::uint(body)?,
                    CUE_TRACK_POSITIONS => {
                        let mut track = 0;
                        let mut cluster = None;
                        for child in children(body) {
                            let (id, body) = child?;
                            match id {
                                CUE_TRACK => track = ebml::uint(body)?,
                                CUE_CLUSTER_POSITION => cluster = Some(ebml::uint(body)?),
                                _ => {}
                            }
                        }
                        let cluster = cluster
                            .and_then(|c| self.segment_at.checked_add(c))
                            .ok_or(Error::Invalid("a cue without its place"))?;
                        cues.push(Cue {
                            time: 0,
                            track,
                            cluster,
                        });
                    }
                    _ => {}
                }
            }
            let time = time.saturating_mul(scale);
            for cue in &mut cues[start..] {
                cue.time = time;
            }
        }
        self.ready.push_back(Event::Cues(cues));
        Ok(())
    }

    /// A block: the track, the time within the cluster, flags, and one
    /// frame or several laced together. `key` is what the block's group
    /// says; a block on its own says it in its flags.
    fn block(
        &mut self,
        body: &[u8],
        key: Option<bool>,
        duration: Option<u64>,
        discard: i64,
    ) -> Result<(), Error> {
        let short = Error::Invalid("a block too short for its own start");
        let (track, used) = ebml::vint(body)?.ok_or(short)?;
        let track = track.ok_or(Error::Invalid("a block for no track"))?;
        let rest = body
            .get(used..)
            .filter(|rest| rest.len() >= 3)
            .ok_or(short)?;
        let relative = i16::from_be_bytes([rest[0], rest[1]]);
        let flags = rest[2];
        let key = key.unwrap_or(flags & 0x80 != 0);
        let cluster = self
            .cluster_time
            .ok_or(Error::Invalid("a block before its cluster's time"))?;
        let scale = self.head.scale.max(1);
        // To nanoseconds, stopping at the ends of the range.
        let ns = |units: i128| {
            let wide = units.saturating_mul(i128::from(scale));
            i64::try_from(wide).unwrap_or(if wide < 0 { i64::MIN } else { i64::MAX })
        };
        let time = ns(i128::from(cluster) + i128::from(relative));
        let each = self
            .head
            .tracks
            .iter()
            .find(|t| t.number == track)
            .and_then(|t| t.default_duration);
        let frames = laces((flags >> 1) & 3, &rest[3..])?;
        let count = frames.len() as u64;
        // A block's duration covers all its frames.
        let duration = match duration {
            Some(units) => Some(u64::try_from(ns(i128::from(units))).unwrap_or(0) / count.max(1)),
            None => each,
        };
        for (i, data) in frames.into_iter().enumerate() {
            let step = duration.unwrap_or(0).saturating_mul(i as u64);
            self.ready.push_back(Event::Packet(Packet {
                track,
                time: time.saturating_add(i64::try_from(step).unwrap_or(i64::MAX)),
                duration,
                key,
                discard: if i as u64 + 1 == count { discard } else { 0 },
                data: data.to_vec(),
            }));
        }
        Ok(())
    }
}

/// The frames of a block's data, by the lacing its flags name: 0 one
/// frame, 1 sizes as runs of bytes (Xiph), 2 equal sizes, 3 sizes as
/// numbers and differences (EBML).
fn laces(lacing: u8, data: &[u8]) -> Result<Vec<&[u8]>, Error> {
    if lacing == 0 {
        return Ok(alloc::vec![data]);
    }
    let bad = Error::Invalid("a block's laced frames do not fit in it");
    let (&count, mut rest) = data.split_first().ok_or(bad)?;
    let count = usize::from(count) + 1;
    let mut sizes = Vec::with_capacity(count);
    match lacing {
        1 => {
            for _ in 1..count {
                let mut size = 0usize;
                loop {
                    let (&byte, after) = rest.split_first().ok_or(bad)?;
                    rest = after;
                    size += usize::from(byte);
                    if byte != 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        2 => {
            if rest.len() % count != 0 {
                return Err(bad);
            }
            sizes.resize(count - 1, rest.len() / count);
        }
        _ => {
            let mut last = 0i64;
            for i in 1..count {
                let (value, used) = ebml::vint(rest)?.ok_or(bad)?;
                let value = i64::try_from(value.ok_or(bad)?).map_err(|_| bad)?;
                rest = &rest[used..];
                last = if i == 1 {
                    value
                } else {
                    // A difference: the number less half its range.
                    last + value - ((1i64 << (7 * used - 1)) - 1)
                };
                sizes.push(usize::try_from(last).map_err(|_| bad)?);
            }
        }
    }
    let mut frames = Vec::with_capacity(count);
    for size in sizes {
        let frame = rest.get(..size).ok_or(bad)?;
        rest = &rest[size..];
        frames.push(frame);
    }
    frames.push(rest);
    Ok(frames)
}

fn track(body: &[u8]) -> Result<Track, Error> {
    let mut track = Track {
        number: 0,
        kind: Kind::Other,
        codec: Codec::Other,
        codec_id: String::new(),
        private: Vec::new(),
        default_duration: None,
        codec_delay: 0,
        seek_pre_roll: 0,
        name: String::new(),
        language: String::from("eng"),
        enabled: true,
        default: true,
        encoded: false,
    };
    let mut kind = 0;
    let mut video = None;
    let mut audio = None;
    for child in children(body) {
        let (id, body) = child?;
        match id {
            TRACK_NUMBER => track.number = ebml::uint(body)?,
            TRACK_TYPE => kind = ebml::uint(body)?,
            FLAG_ENABLED => track.enabled = ebml::uint(body)? != 0,
            FLAG_DEFAULT => track.default = ebml::uint(body)? != 0,
            DEFAULT_DURATION => {
                track.default_duration = Some(ebml::uint(body)?).filter(|d| *d != 0)
            }
            NAME => track.name = ebml::string(body),
            LANGUAGE => track.language = ebml::string(body),
            CODEC_ID => track.codec_id = ebml::string(body),
            CODEC_PRIVATE => track.private = body.to_vec(),
            CODEC_DELAY => track.codec_delay = ebml::uint(body)?,
            SEEK_PRE_ROLL => track.seek_pre_roll = ebml::uint(body)?,
            VIDEO => video = Some(self::video(body)?),
            AUDIO => audio = Some(self::audio(body)?),
            CONTENT_ENCODINGS => track.encoded = true,
            _ => {}
        }
    }
    if track.number == 0 {
        return Err(Error::Invalid("a track without a number"));
    }
    track.codec = match track.codec_id.as_str() {
        "V_VP8" => Codec::Vp8,
        "V_VP9" => Codec::Vp9,
        "V_AV1" => Codec::Av1,
        "A_OPUS" => Codec::Opus,
        "A_VORBIS" => Codec::Vorbis,
        _ => Codec::Other,
    };
    track.kind = match (kind, video, audio) {
        (1, Some(video), _) => Kind::Video(video),
        (2, _, Some(audio)) => Kind::Audio(audio),
        (1, None, _) => return Err(Error::Invalid("a video track without its picture size")),
        (2, _, None) => Kind::Audio(self::audio(&[])?),
        _ => Kind::Other,
    };
    Ok(track)
}

fn small(body: &[u8]) -> Result<u32, Error> {
    u32::try_from(ebml::uint(body)?)
        .map_err(|_| Error::Invalid("a number too large for what it counts"))
}

fn byte(body: &[u8]) -> Result<Option<u8>, Error> {
    Ok(u8::try_from(ebml::uint(body)?).ok())
}

fn video(body: &[u8]) -> Result<Video, Error> {
    let mut video = Video::default();
    let mut display = (None, None);
    let mut unit = 0;
    for child in children(body) {
        let (id, body) = child?;
        match id {
            PIXEL_WIDTH => video.width = small(body)?,
            PIXEL_HEIGHT => video.height = small(body)?,
            DISPLAY_WIDTH => display.0 = Some(small(body)?),
            DISPLAY_HEIGHT => display.1 = Some(small(body)?),
            DISPLAY_UNIT => unit = ebml::uint(body)?,
            ALPHA_MODE => video.alpha = ebml::uint(body)? != 0,
            COLOUR => {
                for child in children(body) {
                    let (id, body) = child?;
                    match id {
                        MATRIX_COEFFICIENTS => video.colour.matrix = byte(body)?,
                        BITS_PER_CHANNEL => video.colour.bits = byte(body)?,
                        RANGE => video.colour.range = byte(body)?,
                        TRANSFER_CHARACTERISTICS => video.colour.transfer = byte(body)?,
                        PRIMARIES => video.colour.primaries = byte(body)?,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if video.width == 0 || video.height == 0 {
        return Err(Error::Invalid("a video track without its picture size"));
    }
    // A display size in samples (unit 0) is the size to show at; in any
    // other unit it only gives a shape, which is left to the caller.
    (video.display_width, video.display_height) = match (display, unit) {
        ((Some(w), Some(h)), 0) if w != 0 && h != 0 => (w, h),
        _ => (video.width, video.height),
    };
    Ok(video)
}

fn audio(body: &[u8]) -> Result<Audio, Error> {
    let mut audio = Audio {
        rate: 8000.0,
        output_rate: 0.0,
        channels: 1,
        bit_depth: None,
    };
    for child in children(body) {
        let (id, body) = child?;
        match id {
            SAMPLING_FREQUENCY => audio.rate = ebml::float(body)?,
            OUTPUT_SAMPLING_FREQUENCY => audio.output_rate = ebml::float(body)?,
            CHANNELS => audio.channels = small(body)?,
            BIT_DEPTH => audio.bit_depth = Some(small(body)?),
            _ => {}
        }
    }
    if !(audio.rate.is_finite() && audio.rate > 0.0) || audio.channels == 0 {
        return Err(Error::Invalid("an audio track without a rate or channels"));
    }
    if !(audio.output_rate.is_finite() && audio.output_rate > 0.0) {
        audio.output_rate = audio.rate;
    }
    Ok(audio)
}
