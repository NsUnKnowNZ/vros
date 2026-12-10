//! Host tests: `cargo test -p vros-abi`.

use crate::block::{self, Block, Handles};

#[test]
fn block_round_trip() {
    let handles = Handles {
        stdin: 4,
        stdout: 5,
        stderr: 0,
        namespace: 6,
        account: block::NULL,
        network: 7,
    };
    let args: [&[u8]; 3] = [b"prog", b"", b"--flag=\xff"];
    let env: [(&[u8], &[u8]); 2] = [(b"HOME", b"/"), (b"EMPTY", b"")];
    let mut out = [0u8; 128];
    let len = block::encode(handles, &args, &env, &mut out).unwrap();
    assert_eq!(len, block::encoded_len(&args, &env));
    let b = Block::parse(&out[..len]).unwrap();
    assert_eq!(b.handles, handles);
    assert_eq!(b.argc(), 3);
    assert!(b.args().eq(args.iter().copied()));
    assert!(b.env().eq(env.iter().copied()));
    // Trailing bytes after a valid block are ignored.
    assert!(Block::parse(&out).is_some());
    assert_eq!(Block::length(&out[..block::HEADER]), Some(len));
}

#[test]
fn block_rejects_malformed() {
    let mut out = [0u8; 64];
    let len = block::encode(Handles::default(), &[b"abc"], &[], &mut out).unwrap();
    for cut in 0..len {
        assert!(Block::parse(&out[..cut]).is_none(), "cut at {cut}");
    }
    let mut bad = out;
    bad[0] ^= 1;
    assert!(Block::parse(&bad).is_none());
    // An argument length running past the end.
    let mut long = out;
    long[block::HEADER] = 200;
    assert!(Block::parse(&long[..len]).is_none());
    // Too small a buffer.
    assert!(block::encode(Handles::default(), &[b"abc"], &[], &mut out[..len - 1]).is_none());
}

#[test]
fn paths_normalize() {
    use crate::fsproto::normalize;
    let mut out = [0u8; 64];
    let mut n = |p: &str| {
        normalize(p.as_bytes(), &mut out).map(|l| String::from_utf8(out[..l].to_vec()).unwrap())
    };
    assert_eq!(n("/bin/fs").as_deref(), Some("bin/fs"));
    assert_eq!(n("bin//./fs/").as_deref(), Some("bin/fs"));
    assert_eq!(n("/").as_deref(), Some(""));
    assert_eq!(n("a/b/../c").as_deref(), Some("a/c"));
    assert_eq!(n("../../x").as_deref(), Some("x"));
    assert_eq!(n("a/..").as_deref(), Some(""));
    let mut small = [0u8; 4];
    assert_eq!(normalize(b"abcde", &mut small), None);
}

#[test]
fn stat_and_dir_entries() {
    use crate::fsproto::{Stat, dir_entries, kind, reply_status};
    let s = Stat {
        kind: kind::FILE,
        executable: true,
        writable: true,
        size: 1 << 40,
    };
    let mut b = [0u8; Stat::SIZE];
    s.encode(&mut b);
    assert_eq!(Stat::decode(&b), s);
    let mut body = 2u32.to_le_bytes().to_vec();
    for (k, name) in [(kind::DIR, "bin"), (kind::FILE, "x.txt")] {
        body.push(k);
        body.extend_from_slice(&(name.len() as u16).to_le_bytes());
        body.extend_from_slice(name.as_bytes());
    }
    let names: Vec<_> = dir_entries(&body).map(|e| (e.kind, e.name)).collect();
    assert_eq!(names, [(kind::DIR, &b"bin"[..]), (kind::FILE, b"x.txt")]);
    assert_eq!(dir_entries(&body[..10]).count(), 1);
    assert_eq!(
        reply_status(&14i32.to_le_bytes()),
        Err(crate::Error::NotFound)
    );
    assert_eq!(reply_status(&[0, 0, 0, 0, 7]), Ok(&[7u8][..]));
}

#[test]
fn region_info_round_trip() {
    let r = crate::RegionInfo {
        kind: crate::RegionInfo::MEMORY,
        flags: crate::RegionInfo::PREFETCHABLE,
        base: 0x0000_00C0_0000_4000,
        len: 0x4000,
    };
    let mut out = [0u8; crate::RegionInfo::SIZE];
    r.encode(&mut out);
    assert_eq!(crate::RegionInfo::decode(&out), r);
}

#[test]
fn reservation_stats_round_trip() {
    let r = crate::ReservationStats {
        budget_ns: 4_000_000,
        period_ns: 16_666_667,
        cpu: 3,
        threads: 1,
        periods: 3600,
        overruns: 2,
        used_ns: 9_000_000_000,
    };
    let mut out = [0u8; crate::ReservationStats::SIZE];
    r.encode(&mut out);
    assert_eq!(crate::ReservationStats::decode(&out), r);
}

#[test]
fn pci_address_packs_fields() {
    assert_eq!(crate::pci::address(0, 0, 0, 0), 0);
    assert_eq!(crate::pci::address(1, 2, 3, 4), 0x0001_021C);
    assert_eq!(crate::pci::address(0xFFFF, 0xFF, 31, 7), 0xFFFF_FFFF);
}

#[test]
fn block_info_round_trips_and_ring_fits() {
    use crate::blkproto::{CQ, CQ_ENTRY, ENTRIES, Info, RING_BYTES};
    let info = Info {
        sectors: 524_288,
        sector_size: 512,
        max_transfer: 256 << 10,
        data_bytes: 1 << 20,
        read_only: true,
    };
    let mut buf = [0u8; Info::SIZE];
    info.encode(&mut buf);
    assert_eq!(Info::decode(&buf), info);
    assert!(CQ + ENTRIES as usize * CQ_ENTRY <= RING_BYTES);
}

#[test]
fn display_records_round_trip() {
    use crate::dispproto::{Mode, Output, OutputInfo, Stats, Writer};
    let o = Output {
        width: 1920,
        height: 1080,
        scale_milli: 1500,
        refresh_mhz: 60_000,
    };
    assert_eq!(Output::decode(&o.encode()), Some(o));
    let s = Stats {
        frames: 3600,
        missed: 1,
        p50_us: 800,
        p99_us: 2100,
        max_us: 3900,
        damage_px: 120_000,
        histogram: [3000, 500, 90, 9, 1, 0, 0],
    };
    assert_eq!(Stats::decode(&s.encode()), Some(s));
    assert_eq!(Stats::decode(&[0; Stats::SIZE - 1]), None);
    let i = OutputInfo {
        index: 1,
        x: 1920,
        y: 0,
        width: 2560,
        height: 1440,
        scale_milli: 1500,
        refresh_mhz: 60_000,
        modes: 9,
    };
    assert_eq!(OutputInfo::decode(&i.encode()), Some(i));
    let m = Mode {
        width: 2560,
        height: 1440,
        refresh_mhz: 74_999,
    };
    assert_eq!(Mode::decode(&m.encode()), Some(m));
    let mut w = Writer::<8>::new();
    w.u32(7).i32(-1).u32(9);
    assert_eq!(w.bytes(), &[7, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
}

#[test]
fn input_records_round_trip() {
    use crate::inputproto::{Record, flag, modifier};
    let r = Record {
        time_ns: 0x0123_4567_89AB_CDEF,
        page: 7,
        usage: 0x04,
        flags: flag::PRESSED,
        modifiers: modifier::SHIFT | modifier::SUPER,
        x: 0,
        y: 32767,
        ch: 'A',
        delta: 0,
    };
    let mut b = [0u8; Record::SIZE];
    r.encode(&mut b);
    assert_eq!(Record::decode(&b), r);
    assert!(r.is_press());
    let repeat = Record {
        flags: flag::PRESSED | flag::REPEAT,
        ..r
    };
    assert!(!repeat.is_press());
}

#[test]
fn process_records_round_trip() {
    let r = crate::ProcessRecord {
        pid: 7,
        parent: 2,
        account: 3,
        exit_code: -1,
        state: 1,
        cpl: 3,
        name: *b"term\0\0\0\0\0\0\0\0\0\0\0\0",
        cause: crate::cause::USER_INTENT,
        cpu_ns: 123_456_789,
        memory: 8 << 20,
        wakeups: 42,
    };
    let mut b = [0u8; crate::ProcessRecord::SIZE];
    r.encode(&mut b);
    assert_eq!(crate::ProcessRecord::decode(&b), r);
}

#[test]
fn account_stats_round_trip() {
    let s = crate::AccountStats {
        id: 5,
        parent: 1,
        cpu_ns: 10,
        limits: crate::AccountLimits {
            cpu_weight: 1024,
            class: crate::class::BACKGROUND,
            ..Default::default()
        },
        suspended: 1,
        billed_cpu_ns: 7,
        cpu_for_others_ns: 3,
        net_rx_bytes: 4,
        net_tx_bytes: 5,
        ..Default::default()
    };
    let mut b = [0u8; crate::AccountStats::SIZE];
    s.encode(&mut b);
    assert_eq!(crate::AccountStats::decode(&b), s);
}

#[test]
fn net_headers_round_trip() {
    use crate::netproto::{frame, sock};
    let info = frame::Info {
        mac: [2, 0x56, 0x52, 0x4f, 0x53, 1],
        mtu: 1500,
        link_up: true,
        data_bytes: 128 << 10,
    };
    let mut b = [0u8; frame::Info::SIZE];
    info.encode(&mut b);
    assert_eq!(frame::Info::decode(&b), info);
    let head = sock::Head {
        op: sock::op::SEND_TO,
        socket: 7,
        flags: sock::flag::NONBLOCK,
        timeout_ns: 5_000_000_000,
        addr: [10, 0, 2, 2],
        port: 8080,
        len: 1234,
    };
    let mut h = [0u8; sock::HEAD];
    head.encode(&mut h);
    assert_eq!(sock::Head::decode(&h), Some(head));
    assert_eq!(sock::Head::decode(&h[..10]), None);
}

#[test]
fn audio_headers_round_trip() {
    use crate::audioproto::{pcm, stream};
    let r = pcm::Request {
        op: pcm::op::OPEN,
        period_frames: 480,
        periods: 8,
    };
    let mut b = [0u8; pcm::Request::SIZE];
    r.encode(&mut b);
    assert_eq!(pcm::Request::decode(&b), Some(r));
    assert_eq!(pcm::Request::decode(&b[..5]), None);
    let info = pcm::Info {
        period_frames: 480,
        periods: 8,
        ring_bytes: 15360,
        position_at: 15392,
        map_bytes: 16384,
    };
    let mut b = [0u8; pcm::Info::SIZE];
    info.encode(&mut b);
    assert_eq!(pcm::Info::decode(&b), Some(info));
    let head = stream::Head {
        op: stream::op::VOLUME,
        stream: 3,
        value: 50,
        len: 12,
    };
    let mut h = [0u8; stream::Head::SIZE];
    head.encode(&mut h);
    assert_eq!(stream::Head::decode(&h), Some(head));
    let opened = stream::Opened {
        stream: 1,
        capacity: 3840,
        period_frames: 480,
        map_bytes: 16384,
    };
    let mut o = [0u8; stream::Opened::SIZE];
    opened.encode(&mut o);
    assert_eq!(stream::Opened::decode(&o), Some(opened));
    // The ring starts after the header; the header's fields fit in it.
    assert!(stream::VOLUME + 4 <= stream::HEADER);
}

#[test]
fn network_errors_have_codes() {
    for code in 23..=27 {
        let e = crate::Error::from_code(code).expect("code");
        assert_eq!(e.code(), code);
        assert_eq!(crate::Error::decode(e.to_raw()), Err(e));
    }
}

#[test]
fn usb_messages_round_trip() {
    use crate::usbproto::*;
    let h = Head {
        op: op::TRANSFER,
        endpoint: 0x81,
        buffer: 2,
        tag: 77,
        offset: 4096,
        len: 512,
    };
    let mut b = [0u8; Head::SIZE];
    h.encode(&mut b);
    assert_eq!(Head::decode(&b), Some(h));
    assert_eq!(h.answer(status::STALL, 13).status(), status::STALL);
    let mut a = Attach {
        vendor: 0x46f4,
        product: 1,
        class: 8,
        subclass: 6,
        protocol: 0x50,
        interface: 0,
        speed: speed::HIGH,
        ..Attach::default()
    };
    a.set_path(b"1.3:0");
    let mut ab = [0u8; Attach::SIZE];
    a.encode(&mut ab);
    assert_eq!(Attach::decode(&ab), Some(a));
    assert_eq!(
        Attach::decode(&ab).map(|x| x.path().to_vec()),
        Some(b"1.3:0".to_vec())
    );
    let info = Info {
        attach: a,
        config_len: 32,
    };
    let mut ib = [0u8; Info::SIZE];
    info.encode(&mut ib);
    assert_eq!(Info::decode(&ib), Some(info));
}

#[test]
fn usb_endpoints_are_found_per_interface() {
    use crate::usbproto::*;
    // Configuration with interface 0 (bulk IN 0x81, bulk OUT 0x02) and
    // interface 1 (interrupt IN 0x83).
    let config = [
        9, 2, 46, 0, 2, 1, 0, 0x80, 50, // configuration
        9, 4, 0, 0, 2, 8, 6, 0x50, 0, // interface 0
        7, 5, 0x81, 2, 0, 2, 0, // bulk IN 512
        7, 5, 0x02, 2, 0, 2, 0, // bulk OUT 512
        9, 4, 1, 0, 1, 3, 1, 1, 0, // interface 1
        7, 5, 0x83, 3, 8, 0, 10, // interrupt IN 8, 10 ms
    ];
    let e0: Vec<Endpoint> = endpoints(&config, 0).collect();
    assert_eq!(e0.len(), 2);
    assert_eq!(
        (e0[0].address, e0[0].kind, e0[0].max_packet),
        (0x81, kind::BULK, 512)
    );
    assert_eq!((e0[1].address, e0[1].kind), (0x02, kind::BULK));
    let e1: Vec<Endpoint> = endpoints(&config, 1).collect();
    assert_eq!(e1.len(), 1);
    assert_eq!(
        (e1[0].address, e1[0].kind, e1[0].interval),
        (0x83, kind::INTERRUPT, 10)
    );
}

#[test]
fn a_refusal_reads_back_the_same() {
    let mut name = [0u8; 32];
    name[..6].copy_from_slice(b"devmgr");
    use crate::{Refusal, refused};
    let r = Refusal {
        time_ns: 9_000_000_123,
        account: 7,
        kind: refused::PROCESSES,
        count: 3,
        limit: 32,
        wanted: 33,
        name,
    };
    let mut bytes = [0u8; Refusal::SIZE];
    r.encode(&mut bytes);
    assert_eq!(Refusal::decode(&bytes), r);
    assert_eq!(r.name_str(), "devmgr");
}
