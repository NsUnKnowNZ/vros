use super::*;
use alloc::vec::Vec;

/// A deterministic test image exercising every op: runs, small and
/// large steps, repeats (index) and alpha changes.
fn image(w: u32, h: u32) -> Vec<u8> {
    let mut seed = 0x1234_5678u32;
    let mut px = Vec::new();
    let mut last = [10u8, 20, 30, 255];
    for i in 0..w * h {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        let r = seed >> 16;
        let p = match r % 7 {
            0 => last,
            1 => [
                last[0].wrapping_add(1),
                last[1],
                last[2].wrapping_sub(2),
                last[3],
            ],
            2 => [
                last[0].wrapping_add(9),
                last[1].wrapping_add(20),
                last[2].wrapping_add(15),
                last[3],
            ],
            3 => [r as u8, (r >> 3) as u8, (r >> 7) as u8, last[3]],
            4 => [(i % 3) as u8, 0, 0, 255],
            5 => [last[0], last[1], last[2], (r >> 5) as u8],
            _ => [0, 0, 0, 255],
        };
        last = p;
        px.extend_from_slice(&p);
    }
    px
}

#[test]
fn round_trips() {
    for (w, h) in [(1, 1), (7, 3), (64, 65), (200, 3)] {
        let px = image(w, h);
        let q = encode(w, h, 4, &px).unwrap();
        let mut d = Decoder::new(&q).unwrap();
        assert_eq!(
            d.header(),
            Header {
                width: w,
                height: h,
                channels: 4,
                colorspace: 0
            }
        );
        let back: Vec<u8> = (0..w * h).flat_map(|_| d.next_rgba()).collect();
        assert_eq!(back, px, "{w}x{h}");
    }
}

#[test]
fn encodes_the_reference_ops() {
    // Black (the start pixel) twice is a run of 2; then a small diff, a
    // luma step, a full RGB, and an index back to the first colour.
    let px = [
        0, 0, 0, 0, 0, 0, //
        1, 0, 255, //
        11, 10, 9, //
        200, 100, 50, //
        1, 0, 255,
    ];
    let q = encode(6, 1, 3, &px).unwrap();
    let body = &q[14..q.len() - 8];
    assert_eq!(body[0], 0xc0 | 1, "run of 2");
    assert_eq!(body[1], 0x40 | 3 << 4 | 2 << 2 | 1, "diff +1 0 -1");
    assert_eq!(&body[2..4], &[0x80 | 42, 8 << 4 | 8], "luma +10");
    assert_eq!(&body[4..8], &[0xfe, 200, 100, 50], "rgb");
    assert_eq!(body[8], hash([1, 0, 255, 255]) as u8, "index");
    assert_eq!(&q[q.len() - 8..], &END);
}

#[test]
fn refuses_what_is_not_qoi() {
    assert!(Decoder::new(b"qoif").is_none());
    let mut q = encode(2, 2, 3, &[0; 12]).unwrap();
    q[12] = 5;
    assert!(Decoder::new(&q).is_none(), "5 channels");
    q[12] = 3;
    q[4..8].copy_from_slice(&0u32.to_be_bytes());
    assert!(Decoder::new(&q).is_none(), "zero width");
    assert!(encode(2, 2, 3, &[0; 11]).is_none());
}

fn rgb(p: u32) -> [u8; 3] {
    [(p >> 16) as u8, (p >> 8) as u8, p as u8]
}

fn covered(q: &[u8], c: Cover) -> Vec<u32> {
    let d = Decoder::new(q).unwrap();
    let mut out = Vec::new();
    let mut next = 0;
    cover(d, c, |y, row| {
        assert_eq!(y, next);
        next += 1;
        out.extend_from_slice(row);
    });
    assert_eq!(next, c.height);
    out
}

#[test]
fn cover_at_the_same_size_is_the_image() {
    let (w, h) = (9, 5);
    let px = image(w, h);
    let q = encode(w, h, 4, &px).unwrap();
    let out = covered(
        &q,
        Cover {
            width: w,
            height: h,
            focus: [0.5, 0.5],
            dim: 0.0,
        },
    );
    let want: Vec<[u8; 3]> = px.chunks(4).map(|c| [c[0], c[1], c[2]]).collect();
    let got: Vec<[u8; 3]> = out.iter().map(|&p| rgb(p)).collect();
    assert_eq!(got, want);
}

#[test]
fn cover_averages_in_linear_light() {
    // Black and white columns halved: linear 0.5 is sRGB 188, not 128.
    let px: Vec<u8> = (0..4 * 2)
        .flat_map(|i| if i % 2 == 0 { [0, 0, 0] } else { [255; 3] })
        .collect();
    let q = encode(4, 2, 3, &px).unwrap();
    let out = covered(
        &q,
        Cover {
            width: 2,
            height: 1,
            focus: [0.5, 0.5],
            dim: 0.0,
        },
    );
    assert_eq!(
        out.iter().map(|&p| rgb(p)).collect::<Vec<_>>(),
        [[188; 3]; 2]
    );
    let dimmed = covered(
        &q,
        Cover {
            width: 2,
            height: 1,
            focus: [0.5, 0.5],
            dim: 0.5,
        },
    );
    // Half of linear 0.5 is 0.25: sRGB 137.
    assert_eq!(rgb(dimmed[0]), [137; 3]);
}

#[test]
fn cover_crops_around_the_focus() {
    // Left half red, right half blue; a square output covers half the width.
    let px: Vec<u8> = (0..8 * 4)
        .flat_map(|i| if i % 8 < 4 { [255, 0, 0] } else { [0, 0, 255] })
        .collect();
    let q = encode(8, 4, 3, &px).unwrap();
    let at = |f: f32| {
        covered(
            &q,
            Cover {
                width: 2,
                height: 2,
                focus: [f, 0.5],
                dim: 0.0,
            },
        )
    };
    assert!(at(0.0).iter().all(|&p| rgb(p) == [255, 0, 0]));
    assert!(at(1.0).iter().all(|&p| rgb(p) == [0, 0, 255]));
    assert!(
        at(0.2).iter().all(|&p| rgb(p) == [255, 0, 0]),
        "clamped to the edge"
    );
}

#[test]
fn cover_scales_up_by_repeating() {
    let q = encode(2, 1, 3, &[10, 20, 30, 40, 50, 60]).unwrap();
    let out = covered(
        &q,
        Cover {
            width: 4,
            height: 2,
            focus: [0.5, 0.5],
            dim: 0.0,
        },
    );
    let got: Vec<[u8; 3]> = out.iter().map(|&p| rgb(p)).collect();
    let (a, b) = ([10, 20, 30], [40, 50, 60]);
    assert_eq!(got, [a, a, b, b, a, a, b, b]);
}
