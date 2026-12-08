//! Host tests: `cargo test -p vros-abi`.

use crate::block::{self, Block, Handles};

#[test]
fn block_round_trip() {
    let handles = Handles {
        stdin: 4,
        stdout: 5,
        stderr: 0,
        namespace: 6,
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
