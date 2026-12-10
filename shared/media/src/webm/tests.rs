//! The reader against the files of `tests/data` (whose packets and
//! pictures `cargo xtask media-check --bless` wrote down from ffmpeg's
//! reader and decoder) and against files built here element by element
//! for what ffmpeg does not write.

extern crate std;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use std::path::PathBuf;

use super::*;
use crate::ebml::write::{el, id, open, uint, unknown, vint};

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

/// The kept files, by name.
fn files() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(data_dir()).expect("tests/data") {
        let path = entry.expect("an entry").path();
        if path.extension().is_some_and(|e| e == "webm") {
            let name = path
                .file_name()
                .expect("a name")
                .to_string_lossy()
                .into_owned();
            out.push((name, std::fs::read(&path).expect("reading a file")));
        }
    }
    out.sort();
    assert!(out.len() >= 4, "the test files are missing");
    out
}

/// FNV-1a, 64 bits: the checksum of `expected.txt`.
fn checksum(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in data {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The same bytes per packet as `tools/xtask/src/media.rs` checksums.
fn packets_checksum(packets: &[Packet]) -> u64 {
    let mut bytes = Vec::new();
    for p in packets {
        bytes.extend(p.track.to_le_bytes());
        bytes.extend(p.time.to_le_bytes());
        bytes.extend(p.duration.unwrap_or(u64::MAX).to_le_bytes());
        bytes.push(u8::from(p.key));
        bytes.extend(p.discard.to_le_bytes());
        bytes.extend((p.data.len() as u64).to_le_bytes());
        bytes.extend(&p.data);
    }
    checksum(&bytes)
}

/// Everything a reader gives for `data` pushed in pieces of the sizes
/// `piece` names (it is asked again and again).
fn events_in(data: &[u8], mut piece: impl FnMut() -> usize) -> Result<Vec<Event>, Error> {
    let mut reader = Reader::new();
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let n = piece().clamp(1, rest.len());
        reader.push(&rest[..n]);
        rest = &rest[n..];
        while let Some(event) = reader.pull()? {
            out.push(event);
        }
    }
    assert_eq!(reader.held(), 0, "bytes left unread");
    assert_eq!(reader.position(), data.len() as u64);
    Ok(out)
}

fn events(data: &[u8]) -> Result<Vec<Event>, Error> {
    events_in(data, || usize::MAX)
}

fn packets(events: &[Event]) -> Vec<Packet> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Packet(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

fn head(events: &[Event]) -> Head {
    events
        .iter()
        .find_map(|e| match e {
            Event::Head(h) => Some((**h).clone()),
            _ => None,
        })
        .expect("a head")
}

/// A small generator of numbers for the tests (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn kept_files_read_as_the_reference_reader_reads_them() {
    let expected = std::fs::read_to_string(data_dir().join("expected.txt")).expect("expected.txt");
    let files = files();
    let mut lines = 0;
    for line in expected
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        lines += 1;
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [name, count, sum, pictures, picture_sum] = fields[..] else {
            panic!("a line of expected.txt is not five fields: {line}");
        };
        let (_, file) = files
            .iter()
            .find(|(n, _)| n == name)
            .expect("a file named in expected.txt");
        let events = events(file).unwrap_or_else(|e| panic!("{name}: {e}"));
        let packets = packets(&events);
        assert_eq!(format!("{}", packets.len()), count, "{name}: packets");
        assert_eq!(
            format!("{:016x}", packets_checksum(&packets)),
            sum,
            "{name}: what the packets hold"
        );

        // Its video through the decoder, as a page would play it.
        let head = head(&events);
        let mut raw = Vec::new();
        let mut shown = Vec::new();
        let mut seen = 0;
        if let Some(video) = head.tracks.iter().find(|t| t.codec == Codec::Vp9) {
            let mut decoder = vros_vp9::Decoder::new();
            for packet in packets.iter().filter(|p| p.track == video.number) {
                decoder
                    .decode(&packet.data, &mut shown)
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                seen += shown.len();
                for picture in shown.drain(..) {
                    picture.write_to(&mut raw);
                }
            }
        }
        assert_eq!(format!("{seen}"), pictures, "{name}: pictures");
        assert_eq!(
            format!("{:016x}", checksum(&raw)),
            picture_sum,
            "{name}: the pictures' samples"
        );
    }
    assert_eq!(
        lines,
        files.len(),
        "expected.txt and the files do not match up"
    );
}

#[test]
fn kept_files_say_what_they_hold() {
    let files = files();
    let file = |name: &str| &files.iter().find(|(n, _)| n == name).expect("the file").1;

    let plain = events(file("plain.webm")).expect("plain.webm");
    let h = head(&plain);
    assert_eq!(h.scale, 1_000_000);
    assert_eq!(h.duration, Some(2_008_000_000));
    assert_eq!(h.tracks.len(), 2);
    let Kind::Video(video) = &h.tracks[0].kind else {
        panic!("track 1 is the video")
    };
    assert_eq!(
        (
            video.width,
            video.height,
            video.display_width,
            video.display_height
        ),
        (64, 48, 64, 48)
    );
    assert_eq!(h.tracks[0].codec, Codec::Vp9);
    let Kind::Audio(audio) = &h.tracks[1].kind else {
        panic!("track 2 is the sound")
    };
    assert_eq!((audio.rate, audio.channels), (48000.0, 1));
    assert_eq!(h.tracks[1].codec, Codec::Opus);
    assert_eq!(h.tracks[1].codec_delay, 6_500_000);
    assert_eq!(h.tracks[1].seek_pre_roll, 80_000_000);
    assert_eq!(&h.tracks[1].private[..8], b"OpusHead");
    // The last packet of the sound says how much of it is padding.
    let last = packets(&plain)
        .into_iter()
        .rfind(|p| p.track == 2)
        .expect("sound");
    assert_eq!(last.discard, 13_500_000);

    // A stream written as it is made knows neither its length nor where
    // to jump to.
    let live = events(file("live.webm")).expect("live.webm");
    assert_eq!(head(&live).duration, None);
    assert!(!live.iter().any(|e| matches!(e, Event::Cues(_))));
    assert_eq!(packets(&live).len(), packets(&plain).len());
}

#[test]
fn pieces_of_any_size_give_the_same() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for (name, file) in files() {
        let whole = events(&file).unwrap_or_else(|e| panic!("{name}: {e}"));
        for size in [1, 2, 3, 7, 100, 4096] {
            assert!(
                events_in(&file, || size).as_ref() == Ok(&whole),
                "{name} in pieces of {size}"
            );
        }
        for _ in 0..8 {
            let pieces = events_in(&file, || (rng.next() % 600) as usize);
            assert!(
                pieces.as_ref() == Ok(&whole),
                "{name} in pieces of any size"
            );
        }
    }
}

#[test]
fn every_cue_leads_to_the_key_frame_of_its_time() {
    let mut cues_seen = 0;
    for (name, file) in files() {
        let all = events(&file).unwrap_or_else(|e| panic!("{name}: {e}"));
        let Some(cues) = all.iter().find_map(|e| match e {
            Event::Cues(c) => Some(c.clone()),
            _ => None,
        }) else {
            continue;
        };
        assert!(!cues.is_empty(), "{name}: no cues in its list");
        // A reader that has read only the file's start.
        let mut reader = Reader::new();
        let mut at = 0;
        let h = loop {
            reader.push(&file[at..at + 1]);
            at += 1;
            if let Some(Event::Head(h)) = reader.pull().expect("the start") {
                break h;
            }
        };
        // The head says where the cues are, and they are there.
        let cues_at = h
            .cues_at
            .unwrap_or_else(|| panic!("{name}: the head does not say where the cues are"));
        reader.jump(cues_at);
        reader.push(&file[cues_at as usize..]);
        assert_eq!(
            reader.pull(),
            Ok(Some(Event::Cues(cues.clone()))),
            "{name}: the cues at their place"
        );
        for cue in &cues {
            cues_seen += 1;
            reader.jump(cue.cluster);
            reader.push(&file[cue.cluster as usize..]);
            // The cluster may begin before the cue's frame (a writer need
            // not start one at every key frame): the frame is in it.
            let found = loop {
                match reader.pull().expect("the cluster") {
                    Some(Event::Packet(p)) if p.track == cue.track && p.time >= cue.time as i64 => {
                        break p;
                    }
                    Some(_) => {}
                    None => panic!("{name}: no packet of the cue's track at its place"),
                }
            };
            assert!(
                found.key,
                "{name}: the cue at {} leads to a frame that is not key",
                cue.time
            );
            assert_eq!(found.time, cue.time as i64, "{name}: the cue's time");
        }
    }
    assert!(cues_seen >= 8, "too few cues tried: {cues_seen}");
}

// ------------------------------------------------ files built by hand

fn start() -> Vec<u8> {
    let mut body = uint(DOC_TYPE_READ_VERSION, 2);
    body.extend(el(DOC_TYPE, b"webm"));
    el(EBML, &body)
}

fn info(scale: u64) -> Vec<u8> {
    el(INFO, &uint(TIMESTAMP_SCALE, scale))
}

/// A video track 1 and a sound track 2 whose frames last 20 ms.
fn tracks() -> Vec<u8> {
    let mut video = uint(TRACK_NUMBER, 1);
    video.extend(uint(TRACK_TYPE, 1));
    video.extend(el(CODEC_ID, b"V_VP9"));
    let mut size = uint(PIXEL_WIDTH, 64);
    size.extend(uint(PIXEL_HEIGHT, 48));
    video.extend(el(VIDEO, &size));
    let mut sound = uint(TRACK_NUMBER, 2);
    sound.extend(uint(TRACK_TYPE, 2));
    sound.extend(el(CODEC_ID, b"A_OPUS"));
    sound.extend(uint(DEFAULT_DURATION, 20_000_000));
    let mut shape = el(SAMPLING_FREQUENCY, &48000f32.to_be_bytes());
    shape.extend(uint(CHANNELS, 2));
    sound.extend(el(AUDIO, &shape));
    let mut body = el(TRACK_ENTRY, &video);
    body.extend(el(TRACK_ENTRY, &sound));
    el(TRACKS, &body)
}

/// The inside of a block: track, time within the cluster, flags, data.
fn block(track: u64, time: i16, flags: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vint(track, 1);
    out.extend(time.to_be_bytes());
    out.push(flags);
    out.extend_from_slice(data);
    out
}

fn simple(track: u64, time: i16, flags: u8, data: &[u8]) -> Vec<u8> {
    el(SIMPLE_BLOCK, &block(track, time, flags, data))
}

fn cluster(time: u64, blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut body = uint(TIMESTAMP, time);
    for b in blocks {
        body.extend_from_slice(b);
    }
    el(CLUSTER, &body)
}

/// A file: the start, then a segment of `parts`.
fn file(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = start();
    out.extend(el(SEGMENT, &parts.concat()));
    out
}

/// What each packet is, in short: track, time, key, data.
fn short(events: &[Event]) -> Vec<(u64, i64, bool, Vec<u8>)> {
    packets(events)
        .into_iter()
        .map(|p| (p.track, p.time, p.key, p.data))
        .collect()
}

#[test]
fn a_file_built_by_hand_reads_back() {
    let data = file(&[
        info(1_000_000),
        tracks(),
        cluster(
            1000,
            &[
                simple(1, 0, 0x80, b"key"),
                simple(2, 3, 0x80, b"s0"),
                simple(1, 33, 0, b"next"),
            ],
        ),
        cluster(2000, &[simple(1, -5, 0, b"early")]),
    ]);
    let events = events(&data).expect("the file");
    assert!(matches!(events[0], Event::Head(_)));
    assert_eq!(
        short(&events),
        vec![
            (1, 1_000_000_000, true, b"key".to_vec()),
            (2, 1_003_000_000, true, b"s0".to_vec()),
            (1, 1_033_000_000, false, b"next".to_vec()),
            (1, 1_995_000_000, false, b"early".to_vec()),
        ]
    );
    // The sound's frames last what the track says; the video's are not said.
    let p = packets(&events);
    assert_eq!((p[0].duration, p[1].duration), (None, Some(20_000_000)));
}

#[test]
fn another_time_scale_is_followed() {
    // Units of 100 microseconds.
    let data = file(&[
        info(100_000),
        tracks(),
        cluster(50, &[simple(1, 7, 0x80, b"x")]),
    ]);
    assert_eq!(
        short(&events(&data).expect("the file")),
        vec![(1, 5_700_000, true, b"x".to_vec())]
    );
}

#[test]
fn laced_frames_come_apart() {
    // Xiph: sizes as runs of bytes; 300 = 255 + 45.
    let a = vec![1u8; 300];
    let mut xiph = vec![2, 255, 45, 2];
    xiph.extend(&a);
    xiph.extend(b"bb");
    xiph.extend(b"last");
    // Equal sizes.
    let mut fixed = vec![2];
    fixed.extend(b"aabbcc");
    // EBML: a size, then differences (+2 and -3) as numbers less half
    // their range: one byte holds -63..=63 around 63.
    let mut laced = vec![3];
    laced.extend(vint(3, 1));
    laced.extend(vint(63 + 2, 1));
    laced.extend(vint(63 - 3, 1));
    laced.extend(b"aaa");
    laced.extend(b"bbbbb");
    laced.extend(b"cc");
    laced.extend(b"dddd");
    // A difference in two bytes: +200 around 8191.
    let mut wide = vec![1];
    wide.extend(vint(1, 1));
    wide.push(b'a');
    wide.extend(vec![b'z'; 9]);
    let mut wide2 = vec![2];
    wide2.extend(vint(1, 1));
    wide2.extend(vint(8191 + 200, 2));
    wide2.push(b'a');
    wide2.extend(vec![b'b'; 201]);
    wide2.extend(b"end");

    let data = file(&[
        info(1_000_000),
        tracks(),
        cluster(
            0,
            &[
                simple(2, 0, 0x80 | 0x02, &xiph),
                simple(2, 60, 0x80 | 0x04, &fixed),
                simple(2, 120, 0x80 | 0x06, &laced),
                simple(2, 200, 0x80 | 0x06, &wide),
                simple(2, 240, 0x80 | 0x06, &wide2),
            ],
        ),
    ]);
    let ms = 1_000_000;
    assert_eq!(
        short(&events(&data).expect("the file")),
        vec![
            (2, 0, true, a),
            (2, 20 * ms, true, b"bb".to_vec()),
            (2, 40 * ms, true, b"last".to_vec()),
            (2, 60 * ms, true, b"aa".to_vec()),
            (2, 80 * ms, true, b"bb".to_vec()),
            (2, 100 * ms, true, b"cc".to_vec()),
            (2, 120 * ms, true, b"aaa".to_vec()),
            (2, 140 * ms, true, b"bbbbb".to_vec()),
            (2, 160 * ms, true, b"cc".to_vec()),
            (2, 180 * ms, true, b"dddd".to_vec()),
            (2, 200 * ms, true, b"a".to_vec()),
            (2, 220 * ms, true, vec![b'z'; 9]),
            (2, 240 * ms, true, b"a".to_vec()),
            (2, 260 * ms, true, vec![b'b'; 201]),
            (2, 280 * ms, true, b"end".to_vec()),
        ]
    );

    // Laces that do not fit are refused, each kind.
    for (flags, body) in [
        (0x02, vec![1, 200, 1, 2]),
        (0x02, vec![3, 255]),
        (0x04, vec![2, 1, 2, 3, 4]),
        (0x06, vec![1, 0x85, 1, 2]),
        (0x06, vec![2, 0x81, 0x80, 1, 2]),
        (0x06, vec![]),
    ] {
        let data = file(&[
            info(1_000_000),
            tracks(),
            cluster(0, &[simple(2, 0, flags, &body)]),
        ]);
        assert_eq!(
            events(&data),
            Err(Error::Invalid("a block's laced frames do not fit in it")),
            "lacing {flags:#x} with {body:?}"
        );
    }
}

#[test]
fn block_groups_say_key_duration_and_discard() {
    let group = |parts: &[Vec<u8>]| el(BLOCK_GROUP, &parts.concat());
    let data = file(&[
        info(1_000_000),
        tracks(),
        cluster(
            10,
            &[
                // No reference to another block: a key frame.
                group(&[el(BLOCK, &block(1, 0, 0, b"k"))]),
                // A reference (to the block 33 units before): not one.
                group(&[
                    el(BLOCK, &block(1, 33, 0, b"p")),
                    el(REFERENCE_BLOCK, &[0xDF]),
                ]),
                // A duration in the file's units and padding to drop.
                group(&[
                    uint(BLOCK_DURATION, 7),
                    el(BLOCK, &block(2, 40, 0, b"s")),
                    el(DISCARD_PADDING, &13_500_000i64.to_be_bytes()[4..]),
                ]),
                // Padding counted from the start is negative.
                group(&[
                    el(BLOCK, &block(2, 60, 0, b"t")),
                    el(DISCARD_PADDING, &(-250_000i32).to_be_bytes()),
                ]),
            ],
        ),
    ]);
    let p = packets(&events(&data).expect("the file"));
    assert_eq!(p.len(), 4);
    assert_eq!((p[0].key, p[1].key, p[2].key), (true, false, true));
    assert_eq!(
        (p[2].duration, p[2].discard, p[2].time),
        (Some(7_000_000), 13_500_000, 50_000_000)
    );
    assert_eq!((p[3].duration, p[3].discard), (Some(20_000_000), -250_000));

    let none = file(&[
        info(1_000_000),
        tracks(),
        cluster(0, &[group(&[uint(BLOCK_DURATION, 7)])]),
    ]);
    assert_eq!(
        events(&none),
        Err(Error::Invalid("a block group without a block"))
    );
}

#[test]
fn sizes_not_known_end_where_the_next_part_begins() {
    // A stream as it is made: neither the segment nor its clusters say
    // their sizes. Then, as a page switching quality appends it, another
    // file's start and a cluster of that file.
    let mut one = uint(TIMESTAMP, 0);
    one.extend(simple(1, 0, 0x80, b"a"));
    one.extend(simple(1, 33, 0, b"b"));
    let mut two = uint(TIMESTAMP, 100);
    two.extend(simple(1, 0, 0x80, b"c"));
    let mut data = start();
    data.extend(open(
        SEGMENT,
        &[
            info(1_000_000),
            tracks(),
            open(CLUSTER, &one),
            open(CLUSTER, &two),
        ]
        .concat(),
    ));
    data.extend(start());
    data.extend(open(
        SEGMENT,
        &[
            info(2_000_000),
            tracks(),
            cluster(5, &[simple(1, 0, 0x80, b"d")]),
        ]
        .concat(),
    ));

    let whole = events(&data).expect("the stream");
    let heads = whole.iter().filter(|e| matches!(e, Event::Head(_))).count();
    assert_eq!(heads, 2, "each file's start gives its head");
    assert_eq!(
        short(&whole),
        vec![
            (1, 0, true, b"a".to_vec()),
            (1, 33_000_000, false, b"b".to_vec()),
            (1, 100_000_000, true, b"c".to_vec()),
            (1, 10_000_000, true, b"d".to_vec()),
        ]
    );
    assert!(
        matches!(whole[4], Event::Head(_)),
        "the second head comes before the second file's packets"
    );
    assert!(events_in(&data, || 1).as_ref() == Ok(&whole));

    // Shorter ways to write "not known" are the same.
    for len in 1..=8 {
        let mut data = start();
        data.extend(id(SEGMENT));
        data.extend(unknown(len));
        data.extend([info(1_000_000), tracks()].concat());
        data.extend(id(CLUSTER));
        data.extend(unknown(len));
        data.extend(&one);
        assert_eq!(
            packets(&events(&data).expect("the stream")).len(),
            2,
            "a size of {len} bytes"
        );
    }
}

#[test]
fn parts_not_read_are_passed_over_without_being_kept() {
    const TAGS: u32 = 0x1254_C367;
    const VOID: u32 = 0xEC;
    let big = vec![0xA3u8; 300_000];
    let data = file(&[
        el(VOID, &[0; 40]),
        info(1_000_000),
        el(TAGS, &big),
        tracks(),
        cluster(
            0,
            &[
                el(VOID, &big),
                simple(1, 0, 0x80, b"a"),
                el(0x75A1, b"more"),
                simple(1, 1, 0, b"b"),
            ],
        ),
        el(TAGS, &big),
        cluster(9, &[simple(1, 0, 0x80, b"c")]),
    ]);
    // Even a reader that may hold only a little reads it.
    let mut reader = Reader::with_limit(1000);
    let mut seen = Vec::new();
    for piece in data.chunks(1500) {
        reader.push(piece);
        while let Some(event) = reader.pull().expect("the file") {
            seen.push(event);
        }
        assert!(reader.held() < 1500, "{} bytes held", reader.held());
    }
    assert_eq!(packets(&seen).len(), 3);
    assert_eq!(reader.position(), data.len() as u64);
}

#[test]
fn what_is_not_webm_is_refused() {
    assert_eq!(events(b""), Ok(vec![]));
    assert_eq!(
        events(b"RIFF....WAVEfmt "),
        Err(Error::Invalid("not a WebM file"))
    );
    assert_eq!(
        events(&[0u8; 64]),
        Err(Error::Invalid("an element id longer than four bytes"))
    );
    assert_eq!(
        events(&cluster(0, &[])),
        Err(Error::Invalid("not a WebM file"))
    );
    assert_eq!(
        events(&el(SEGMENT, &tracks())),
        Err(Error::Invalid("not a WebM file"))
    );

    let other = el(EBML, &el(DOC_TYPE, b"other"));
    assert_eq!(
        events(&other),
        Err(Error::Unsupported("an EBML file that is not WebM"))
    );
    let newer = el(
        EBML,
        &[el(DOC_TYPE, b"webm"), uint(DOC_TYPE_READ_VERSION, 9)].concat(),
    );
    assert_eq!(
        events(&newer),
        Err(Error::Unsupported("a newer WebM than this reader knows"))
    );

    let early = file(&[info(1_000_000), cluster(0, &[])]);
    assert_eq!(
        events(&early),
        Err(Error::Invalid("a cluster before the tracks"))
    );

    let untimed = file(&[
        info(1_000_000),
        tracks(),
        el(CLUSTER, &simple(1, 0, 0x80, b"a")),
    ]);
    assert_eq!(
        events(&untimed),
        Err(Error::Invalid("a block before its cluster's time"))
    );

    // A block that says it is longer than its cluster.
    let mut body = uint(TIMESTAMP, 0);
    body.extend(id(SIMPLE_BLOCK));
    body.extend(vint(100, 1));
    body.extend(block(1, 0, 0x80, b"a"));
    let past = file(&[info(1_000_000), tracks(), el(CLUSTER, &body)]);
    assert_eq!(
        events(&past),
        Err(Error::Invalid(
            "an element runs past the end of its cluster"
        ))
    );

    // An element inside the tracks that runs past them.
    let cut = file(&[info(1_000_000), el(TRACKS, &[0xAE, 0x90, 1, 2])]);
    assert_eq!(
        events(&cut),
        Err(Error::Invalid(
            "an element runs past the end of the one it is in"
        ))
    );

    let twice = el(TRACKS, &[&tracks()[5..], &tracks()[5..]].concat());
    assert_eq!(
        events(&file(&[twice])),
        Err(Error::Invalid("two tracks with one number"))
    );

    // A frame larger than the reader may hold.
    let big = file(&[
        info(1_000_000),
        tracks(),
        cluster(0, &[simple(1, 0, 0x80, &[0; 5000])]),
    ]);
    let mut reader = Reader::with_limit(4096);
    reader.push(&big);
    assert!(matches!(reader.pull(), Ok(Some(Event::Head(_)))));
    assert_eq!(reader.pull(), Err(Error::TooLarge));
    // And the error stays until the reader is told to start again.
    reader.push(&cluster(0, &[simple(1, 0, 0x80, b"a")]));
    assert_eq!(reader.pull(), Err(Error::TooLarge));
    reader.reset();
    reader.push(&cluster(7, &[simple(1, 0, 0x80, b"a")]));
    assert!(matches!(reader.pull(), Ok(Some(Event::Packet(p))) if p.time == 7_000_000));
}

#[test]
fn starting_again_in_the_middle_takes_the_next_cluster() {
    let first = cluster(0, &[simple(1, 0, 0x80, b"aaaa"), simple(1, 33, 0, b"bbbb")]);
    let second = cluster(500, &[simple(1, 0, 0x80, b"c")]);
    let mut reader = Reader::new();
    reader.push(&file(&[info(1_000_000), tracks()]));
    assert!(matches!(reader.pull(), Ok(Some(Event::Head(_)))));
    assert_eq!(reader.pull(), Ok(None));
    // Part of a cluster, then the page gives up on it and appends another.
    reader.push(&first[..first.len() - 3]);
    assert!(matches!(reader.pull(), Ok(Some(Event::Packet(p))) if p.data == b"aaaa"));
    assert_eq!(reader.pull(), Ok(None));
    reader.reset();
    reader.push(&second);
    assert!(
        matches!(reader.pull(), Ok(Some(Event::Packet(p))) if p.data == b"c" && p.time == 500_000_000)
    );
    assert_eq!(reader.pull(), Ok(None));
    // Before any tracks, starting again waits for a file's start.
    let mut reader = Reader::new();
    reader.push(&start()[..3]);
    assert_eq!(reader.pull(), Ok(None));
    reader.reset();
    reader.push(&second);
    assert_eq!(reader.pull(), Err(Error::Invalid("not a WebM file")));
}

#[test]
fn cues_count_from_the_segment() {
    let point = |time: u64, track: u64, place: u64| {
        let mut at = uint(CUE_TRACK, track);
        at.extend(uint(CUE_CLUSTER_POSITION, place));
        let mut body = uint(CUE_TIME, time);
        body.extend(el(CUE_TRACK_POSITIONS, &at));
        el(CUE_POINT, &body)
    };
    let cues = el(CUES, &[point(0, 1, 200), point(5000, 1, 90_000)].concat());
    let data = file(&[info(1_000_000), tracks(), cues]);
    let segment_at =
        (start().len() + 4 + 1 + usize::from(data.len() - start().len() - 5 > 126)) as u64;
    let events = events(&data).expect("the file");
    let Some(Event::Cues(cues)) = events.last() else {
        panic!("the cues")
    };
    assert_eq!(
        cues,
        &vec![
            Cue {
                time: 0,
                track: 1,
                cluster: segment_at + 200
            },
            Cue {
                time: 5_000_000_000,
                track: 1,
                cluster: segment_at + 90_000
            },
        ]
    );
}

#[test]
fn damaged_files_are_refused_or_read() {
    // Whatever is done to a file, the reader gives packets or an error:
    // it does not stop the program or hold more than it was given.
    let mut rng = Rng(0x1234_5678_9abc_def1);
    for (_, file) in files() {
        for round in 0..400 {
            let mut data = file.clone();
            match round % 4 {
                0 => {
                    let at = (rng.next() % data.len() as u64) as usize;
                    data[at] ^= 1 << (rng.next() % 8);
                }
                1 => {
                    for _ in 0..4 {
                        let at = (rng.next() % data.len() as u64) as usize;
                        data[at] = rng.next() as u8;
                    }
                }
                2 => data.truncate((rng.next() % data.len() as u64) as usize),
                _ => {
                    let at = (rng.next() % data.len() as u64) as usize;
                    let n = (rng.next() % 64) as usize;
                    data.drain(at..(at + n).min(data.len()));
                }
            }
            let mut reader = Reader::with_limit(1 << 20);
            for piece in data.chunks(997) {
                reader.push(piece);
                while let Ok(Some(_)) = reader.pull() {}
                assert!(reader.held() <= (1 << 20) + 997 + 16);
            }
        }
    }
}

#[test]
fn numbers_read_as_written() {
    use crate::ebml;
    assert_eq!(ebml::vint(&[0x81]), Ok(Some((Some(1), 1))));
    assert_eq!(ebml::vint(&[0x40, 0x7F]), Ok(Some((Some(127), 2))));
    assert_eq!(ebml::vint(&[0xFF]), Ok(Some((None, 1))));
    assert_eq!(ebml::vint(&[0x7F, 0xFF]), Ok(Some((None, 2))));
    assert_eq!(
        ebml::vint(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]),
        Ok(Some((None, 8)))
    );
    assert_eq!(
        ebml::vint(&[0x01, 0, 0, 0, 0, 0, 0, 5]),
        Ok(Some((Some(5), 8)))
    );
    assert_eq!(ebml::vint(&[0x40]), Ok(None));
    assert!(ebml::vint(&[0x00, 0x80]).is_err());
    assert_eq!(ebml::id(&[0x1A, 0x45, 0xDF, 0xA3, 9]), Ok(Some((EBML, 4))));
    assert_eq!(ebml::id(&[0x1A, 0x45]), Ok(None));
    assert!(ebml::id(&[0x08, 0, 0, 0, 0]).is_err());
    assert_eq!(ebml::sint(&[]), Ok(0));
    assert_eq!(ebml::sint(&[0xFF]), Ok(-1));
    assert_eq!(ebml::sint(&[0x80, 0x00]), Ok(-32768));
    assert_eq!(ebml::sint(&[0x7F, 0xFF]), Ok(32767));
    assert_eq!(ebml::sint(&[0xFF; 8]), Ok(-1));
    assert!(ebml::uint(&[0; 9]).is_err());
    assert_eq!(ebml::float(&48000f32.to_be_bytes()), Ok(48000.0));
    assert_eq!(ebml::float(&2.5f64.to_be_bytes()), Ok(2.5));
    assert!(ebml::float(&[0; 3]).is_err());
    assert_eq!(ebml::string(b"webm\0\0"), "webm");
}
