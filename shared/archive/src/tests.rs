//! Host tests: `cargo test -p vros-archive --features alloc`.

use super::*;
use alloc::vec::Vec;

fn sample() -> Vec<u8> {
    build(&[
        ("bin/fs", EXECUTABLE, b"\x7fELF fs"),
        ("etc/run", 0, b"bin/stdcheck\n"),
        ("bin/stdcheck", EXECUTABLE, b"\x7fELF std"),
        ("data/a.txt", 0, b"hello"),
        ("data/sub/b.txt", 0, b""),
        ("data-x", 0, b"x"),
        ("top", 0, b"t"),
    ])
    .unwrap()
}

#[test]
fn lookup_and_list() {
    let bytes = sample();
    let a = Archive::parse(&bytes).unwrap();
    assert_eq!(a.len(), 7);
    let Some(Node::File(f)) = a.lookup(b"bin/fs") else {
        panic!("bin/fs missing")
    };
    assert_eq!((f.flags, f.data), (EXECUTABLE, &b"\x7fELF fs"[..]));
    assert_eq!(a.lookup(b"data"), Some(Node::Dir));
    assert_eq!(a.lookup(b"data/sub"), Some(Node::Dir));
    assert_eq!(a.lookup(b""), Some(Node::Dir));
    assert_eq!(a.lookup(b"dat"), None);
    assert_eq!(a.lookup(b"data/missing"), None);
    assert!(matches!(a.lookup(b"data/sub/b.txt"), Some(Node::File(f)) if f.data.is_empty()));
    let root: Vec<_> = a.list(b"").map(|e| (e.name, e.dir)).collect();
    assert_eq!(
        root,
        [
            (&b"bin"[..], true),
            (b"data-x", false),
            (b"data", true),
            (b"etc", true),
            (b"top", false)
        ]
    );
    let data: Vec<_> = a.list(b"data").map(|e| (e.name, e.dir)).collect();
    assert_eq!(data, [(&b"a.txt"[..], false), (b"sub", true)]);
    assert_eq!(a.list(b"top").count(), 0);
    for f in a.files() {
        assert_eq!(f.data.as_ptr() as usize % 16, bytes.as_ptr() as usize % 16);
    }
}

#[test]
fn rejects_bad_archives() {
    let bytes = sample();
    for cut in [0, 3, 15, 16, 100, bytes.len() - 1] {
        assert!(Archive::parse(&bytes[..cut]).is_none(), "cut {cut}");
    }
    let mut bad = bytes.clone();
    bad[0] = b'X';
    assert!(Archive::parse(&bad).is_none());
    // A data length running past the end.
    let mut bad = bytes.clone();
    bad[16 + 16] = 0xFF;
    bad[16 + 23] = 0x7F;
    assert!(Archive::parse(&bad).is_none());
    assert!(build(&[("a/../b", 0, b"")]).is_err());
    assert!(build(&[("/abs", 0, b"")]).is_err());
    assert!(build(&[("x", 0, b""), ("x", 0, b"")]).is_err());
    assert!(Archive::parse(&build(&[]).unwrap()).unwrap().is_empty());
}
