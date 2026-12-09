use super::*;

/// A base block like QEMU's for a 2560×1440 head: the preferred mode as a
/// detailed timing at 75 Hz, two established timings, three standard ones.
fn block() -> [u8; 128] {
    let mut b = [0u8; 128];
    b[..8].copy_from_slice(&HEADER);
    b[18] = 1;
    b[19] = 4;
    // Established: 640×480@60 (byte 35 bit 5), 1024×768@60 (byte 36 bit 3).
    b[35] = 1 << 5;
    b[36] = 1 << 3;
    // Standard: 1920×1080@60 (16:9), 1280×1024@60 (5:4), 1920×1200@60
    // (16:10), the rest unused.
    let std = [(1920u32, 3u8), (1280, 2), (1920, 0)];
    for s in 0..8 {
        let (a, c) = match std.get(s) {
            Some(&(w, aspect)) => ((w / 8 - 31) as u8, aspect << 6),
            None => (1, 1),
        };
        b[38 + 2 * s] = a;
        b[39 + 2 * s] = c;
    }
    // Detailed timing: 2560×1440, blanking 160×41, 302.12 MHz.
    let d = &mut b[54..72];
    d[0..2].copy_from_slice(&30212u16.to_le_bytes());
    d[2] = (2560 & 0xFF) as u8;
    d[3] = 160;
    d[4] = ((2560 >> 8) << 4) as u8;
    d[5] = (1440 & 0xFF) as u8;
    d[6] = 41;
    d[7] = ((1440 >> 8) << 4) as u8;
    // A display name descriptor (not a timing).
    b[72 + 3] = 0xFC;
    let sum = b.iter().fold(0u8, |s, &x| s.wrapping_add(x));
    b[127] = 0u8.wrapping_sub(sum);
    b
}

#[test]
fn qemu_like_block_lists_its_modes() {
    let e = parse(&block()).expect("a valid block");
    let preferred = e.preferred.expect("a preferred mode");
    assert_eq!((preferred.width, preferred.height), (2560, 1440));
    assert_eq!(preferred.refresh_mhz, 74_999);
    let sizes: Vec<(u32, u32, u32)> = e
        .modes
        .iter()
        .map(|m| (m.width, m.height, m.refresh_mhz / 1000))
        .collect();
    assert_eq!(
        sizes,
        [
            (2560, 1440, 74),
            (1920, 1200, 60),
            (1920, 1080, 60),
            (1280, 1024, 60),
            (1024, 768, 60),
            (640, 480, 60),
        ]
    );
}

#[test]
fn bad_blocks_are_refused() {
    let mut b = block();
    b[127] = b[127].wrapping_add(1);
    assert_eq!(parse(&b), None);
    let mut b = block();
    b[0] = 1;
    assert_eq!(parse(&b), None);
    assert_eq!(parse(&b[..100]), None);
}
