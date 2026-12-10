//! Host tests against volumes made and read by an independent FAT
//! implementation (the `fatfs` crate, test-only).

use super::*;
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::string::ToString;

struct MemDisk(Vec<u8>);

impl Disk for MemDisk {
    fn sectors(&self) -> u64 {
        (self.0.len() / SECTOR) as u64
    }
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        let at = lba as usize * SECTOR;
        let src = self.0.get(at..at + buf.len()).ok_or(Error::Io)?;
        buf.copy_from_slice(src);
        Ok(())
    }
    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        let at = lba as usize * SECTOR;
        self.0
            .get_mut(at..at + buf.len())
            .ok_or(Error::Io)?
            .copy_from_slice(buf);
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// A fresh FAT32 volume made by `fatfs`.
fn volume(mib: usize, cluster: u32) -> Vec<u8> {
    let mut c = Cursor::new(vec![0u8; mib << 20]);
    fatfs::format_volume(
        &mut c,
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_cluster(cluster)
            .volume_label(*b"VROSTEST   "),
    )
    .expect("format");
    c.into_inner()
}

fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed;
    (0..len)
        .map(|_| {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (s >> 33) as u8
        })
        .collect()
}

fn split(path: &str) -> Vec<&str> {
    path.split('/').filter(|s| !s.is_empty()).collect()
}

/// Every file and directory as `fatfs` sees it: path -> contents (None
/// for a directory).
fn listing(img: Vec<u8>) -> BTreeMap<String, Option<Vec<u8>>> {
    let fs =
        fatfs::FileSystem::new(Cursor::new(img), fatfs::FsOptions::new()).expect("fatfs mount");
    let mut out = BTreeMap::new();
    let mut stack = vec![(String::new(), fs.root_dir())];
    while let Some((prefix, dir)) = stack.pop() {
        for e in dir.iter() {
            let e = e.expect("entry");
            let name = e.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let path = std::format!("{prefix}/{name}");
            if e.is_dir() {
                out.insert(path.clone(), None);
                stack.push((path, e.to_dir()));
            } else {
                let mut data = Vec::new();
                e.to_file().read_to_end(&mut data).expect("read");
                assert_eq!(data.len() as u64, e.len());
                out.insert(path, Some(data));
            }
        }
    }
    out
}

/// Every file and directory as this module sees it.
fn our_listing(fat: &mut Fat<MemDisk>) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![String::new()];
    while let Some(prefix) = stack.pop() {
        for e in fat.readdir(&split(&prefix)).expect("readdir") {
            let path = std::format!("{prefix}/{}", e.name);
            if e.dir {
                out.insert(path.clone(), None);
                stack.push(path);
            } else {
                let mut data = vec![0u8; e.size as usize];
                let n = fat.read(&split(&path), 0, &mut data).expect("read");
                assert_eq!(n, data.len());
                out.insert(path, Some(data));
            }
        }
    }
    out
}

#[test]
fn reads_what_fatfs_wrote() {
    for cluster in [512, 4096] {
        let mib = if cluster == 512 { 40 } else { 300 };
        let img = volume(mib, cluster);
        let mut c = Cursor::new(img);
        {
            let fs = fatfs::FileSystem::new(&mut c, fatfs::FsOptions::new()).unwrap();
            let root = fs.root_dir();
            root.create_file("README.TXT")
                .unwrap()
                .write_all(b"hello")
                .unwrap();
            root.create_file("a long file name.text")
                .unwrap()
                .write_all(&bytes(1, 3000))
                .unwrap();
            let sub = root.create_dir("Sub Dir").unwrap();
            sub.create_file("nested.bin")
                .unwrap()
                .write_all(&bytes(2, 100_000))
                .unwrap();
            let many = root.create_dir("many").unwrap();
            for i in 0..300 {
                many.create_file(&std::format!("file number {i}.dat"))
                    .unwrap()
                    .write_all(&bytes(i, i as usize * 7))
                    .unwrap();
            }
        }
        let img = c.into_inner();
        let want = listing(img.clone());
        let mut fat = Fat::mount(MemDisk(img)).expect("mount");
        assert_eq!(fat.label(), "VROSTEST");
        assert_eq!(our_listing(&mut fat), want);
        // Names compare without case; short aliases work too.
        assert_eq!(fat.stat(&["readme.txt"]).unwrap().size, 5);
        assert!(fat.stat(&["sub dir"]).unwrap().dir);
        assert_eq!(fat.stat(&["SUBDIR~1", "NESTED.BIN"]).unwrap().size, 100_000);
        let mut part = [0u8; 10];
        assert_eq!(
            fat.read(&["Sub Dir", "nested.bin"], 99_995, &mut part)
                .unwrap(),
            5
        );
        assert_eq!(&part[..5], &bytes(2, 100_000)[99_995..]);
    }
}

#[test]
fn fatfs_reads_what_we_wrote() {
    let mut fat = Fat::mount(MemDisk(volume(40, 512))).unwrap();
    let (_, free_before) = fat.clusters();
    fat.create(&["docs"], true).unwrap();
    fat.create(&["docs", "Ünïcødé name.txt"], false).unwrap();
    fat.write(&["docs", "Ünïcødé name.txt"], 0, b"unicode")
        .unwrap();
    fat.create(&["BIG.BIN"], false).unwrap();
    let big = bytes(3, 3 << 20);
    for (i, chunk) in big.chunks(60 * 1024 + 7).enumerate() {
        fat.write(&["BIG.BIN"], (i * (60 * 1024 + 7)) as u64, chunk)
            .unwrap();
    }
    fat.create(&["sparse.dat"], false).unwrap();
    fat.write(&["sparse.dat"], 10_000, b"end").unwrap();
    fat.create(&["cut.dat"], false).unwrap();
    fat.write(&["cut.dat"], 0, &bytes(4, 50_000)).unwrap();
    fat.truncate(&["cut.dat"], 1234).unwrap();
    fat.create(&["a"], true).unwrap();
    fat.create(&["a", "b"], true).unwrap();
    fat.create(&["a", "b", "deep file.txt"], false).unwrap();
    fat.write(&["a", "b", "deep file.txt"], 0, b"deep").unwrap();
    // A directory moves (its `..` follows), a file is renamed over another.
    fat.rename(&["a", "b"], &["docs", "moved b"]).unwrap();
    fat.create(&["docs", "old.txt"], false).unwrap();
    fat.write(&["docs", "old.txt"], 0, b"old").unwrap();
    fat.rename(&["docs", "Ünïcødé name.txt"], &["docs", "old.txt"])
        .unwrap();
    fat.rename(&["cut.dat"], &["CUT.DAT"]).unwrap();
    assert_eq!(
        fat.rename(&["docs"], &["docs", "moved b", "x"]),
        Err(Error::Invalid)
    );
    assert_eq!(fat.remove(&["a", "nothing"]), Err(Error::NotFound));
    assert_eq!(fat.remove(&["docs"]), Err(Error::NotEmpty));
    fat.remove(&["a"]).unwrap();
    fat.flush().unwrap();
    let img = fat.into_disk().0;
    let mut want: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    want.insert("/docs".into(), None);
    want.insert("/docs/old.txt".into(), Some(b"unicode".to_vec()));
    want.insert("/docs/moved b".into(), None);
    want.insert("/docs/moved b/deep file.txt".into(), Some(b"deep".to_vec()));
    want.insert("/BIG.BIN".into(), Some(big));
    let mut sparse = vec![0u8; 10_003];
    sparse[10_000..].copy_from_slice(b"end");
    want.insert("/sparse.dat".into(), Some(sparse));
    want.insert("/CUT.DAT".into(), Some(bytes(4, 50_000)[..1234].to_vec()));
    assert_eq!(listing(img.clone()), want);
    // `..` of the moved directory names its new parent.
    let fs = fatfs::FileSystem::new(Cursor::new(img.clone()), fatfs::FsOptions::new()).unwrap();
    let up = fs.root_dir().open_dir("docs/moved b/..").unwrap();
    assert!(up.iter().any(|e| e.unwrap().file_name() == "old.txt"));
    // The table and the hint agree with a fresh count.
    let used: u64 = 3 + (3u64 << 20).div_ceil(512) + 20 + 3 + 1 + 2 + 2;
    let mut again = Fat::mount(MemDisk(img)).unwrap();
    let (_, free_after) = again.clusters();
    assert!(
        u64::from(free_before - free_after) <= used,
        "{free_before} {free_after}"
    );
    assert_eq!(our_listing(&mut again), want);
}

#[test]
fn random_operations_match_a_model() {
    let mut fat = Fat::mount(MemDisk(volume(40, 512))).unwrap();
    let mut model: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    let mut s = 7u64;
    let mut rnd = |n: u64| {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (s >> 33) % n
    };
    let dirs = ["", "/d1", "/d2", "/d1/d3"];
    for d in &dirs[1..] {
        fat.create(&split(d), true).unwrap();
        model.insert(d.to_string(), None);
    }
    for step in 0..3000u64 {
        let dir = dirs[rnd(4) as usize];
        let path = std::format!("{dir}/name with spaces {}", rnd(40));
        match rnd(6) {
            0 | 1 => {
                let off = rnd(9000);
                let data = bytes(step, rnd(5000) as usize);
                if !model.contains_key(&path) {
                    fat.create(&split(&path), false).unwrap();
                    model.insert(path.clone(), Some(Vec::new()));
                }
                fat.write(&split(&path), off, &data).unwrap();
                let f = model.get_mut(&path).unwrap().as_mut().unwrap();
                if !data.is_empty() {
                    let end = off as usize + data.len();
                    if f.len() < end {
                        f.resize(end, 0);
                    }
                    f[off as usize..end].copy_from_slice(&data);
                }
            }
            2 => {
                let r = fat.truncate(&split(&path), rnd(7000));
                match model.get_mut(&path) {
                    Some(Some(f)) => {
                        r.unwrap();
                        let size = fat.stat(&split(&path)).unwrap().size;
                        f.resize(size as usize, 0);
                    }
                    _ => assert_eq!(r, Err(Error::NotFound)),
                }
            }
            3 => {
                let r = fat.remove(&split(&path));
                match model.remove(&path) {
                    Some(_) => r.unwrap(),
                    None => assert_eq!(r, Err(Error::NotFound)),
                }
            }
            4 => {
                let to = std::format!("{}/renamed {}", dirs[rnd(4) as usize], rnd(40));
                let r = fat.rename(&split(&path), &split(&to));
                match model.get(&path).cloned() {
                    Some(v) if to != path => {
                        r.unwrap();
                        model.remove(&path);
                        model.insert(to, v);
                    }
                    Some(_) => {}
                    None => assert_eq!(r, Err(Error::NotFound)),
                }
            }
            _ => {
                if let Some(Some(f)) = model.get(&path) {
                    let off = rnd(f.len() as u64 + 10);
                    let mut buf = vec![0u8; rnd(6000) as usize];
                    let n = fat.read(&split(&path), off, &mut buf).unwrap();
                    let want = f.get(off as usize..).unwrap_or(&[]);
                    let want = &want[..want.len().min(buf.len())];
                    assert_eq!(&buf[..n], want, "step {step}");
                }
            }
        }
        if step % 500 == 0 {
            fat.flush().unwrap();
        }
    }
    fat.flush().unwrap();
    assert_eq!(our_listing(&mut fat), model);
    let img = fat.into_disk().0;
    assert_eq!(listing(img.clone()), model);
    // fatfs keeps working on it.
    let fs = fatfs::FileSystem::new(Cursor::new(img), fatfs::FsOptions::new()).unwrap();
    fs.root_dir()
        .create_file("after.txt")
        .unwrap()
        .write_all(b"ok")
        .unwrap();
}

#[test]
fn a_full_volume_fails_then_recovers() {
    let mut fat = Fat::mount(MemDisk(volume(40, 512))).unwrap();
    fat.create(&["fill"], false).unwrap();
    let chunk = vec![0xAB; 1 << 20];
    let mut at = 0u64;
    let err = loop {
        match fat.write(&["fill"], at, &chunk) {
            Ok(()) => at += chunk.len() as u64,
            Err(e) => break e,
        }
    };
    assert_eq!(err, Error::NoSpace);
    // A failed write takes nothing.
    let size = fat.stat(&["fill"]).unwrap().size;
    assert_eq!(size, at);
    fat.remove(&["fill"]).unwrap();
    fat.create(&["after"], false).unwrap();
    fat.write(&["after"], 0, &chunk).unwrap();
    fat.flush().unwrap();
    let img = fat.into_disk().0;
    let l = listing(img);
    assert_eq!(l.len(), 1);
    assert_eq!(l["/after"].as_ref().unwrap().len(), 1 << 20);
}

#[test]
fn refuses_what_is_not_fat32() {
    assert_eq!(
        Fat::mount(MemDisk(vec![0u8; 1 << 20])).err(),
        Some(Error::NotFat)
    );
    // FAT16 (too few clusters).
    let mut c = Cursor::new(vec![0u8; 16 << 20]);
    fatfs::format_volume(&mut c, fatfs::FormatVolumeOptions::new()).unwrap();
    assert_eq!(
        Fat::mount(MemDisk(c.into_inner())).err(),
        Some(Error::NotFat)
    );
}

/// Counts the requests a disk gets.
struct Counting(MemDisk, usize, usize);

impl Disk for Counting {
    fn sectors(&self) -> u64 {
        self.0.sectors()
    }
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        self.1 += 1;
        self.0.read(lba, buf)
    }
    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        self.2 += 1;
        self.0.write(lba, buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[test]
fn clusters_in_a_row_are_moved_in_one_request() {
    // 512-byte clusters, as on a small stick: a 100 000-byte file is 196
    // clusters.
    let data = bytes(9, 100_000);
    let mut fat = Fat::mount(Counting(MemDisk(volume(40, 512)), 0, 0)).expect("mount");
    fat.create(&["big.bin"], false).unwrap();
    let before = fat.disk.2;
    fat.write(&["big.bin"], 0, &data).unwrap();
    let writes = fat.disk.2 - before;
    assert!(writes < 20, "{writes} write requests for 196 clusters");
    // Read back whole, then from odd offsets in odd sizes.
    let mut back = vec![0u8; data.len()];
    let before = fat.disk.1;
    assert_eq!(fat.read(&["big.bin"], 0, &mut back).unwrap(), data.len());
    let reads = fat.disk.1 - before;
    assert!(back == data, "read back differs");
    assert!(
        reads <= 3,
        "{reads} read requests for 196 clusters in a row"
    );
    for (offset, len) in [
        (1usize, 1000usize),
        (511, 2),
        (512, 512),
        (700, 60_000),
        (99_000, 5000),
    ] {
        let mut part = vec![0u8; len];
        let n = fat.read(&["big.bin"], offset as u64, &mut part).unwrap();
        assert_eq!(n, len.min(data.len() - offset));
        assert_eq!(part[..n], data[offset..offset + n], "{offset}+{len}");
    }
    // A file whose clusters do not follow each other reads the same: two
    // files grown in turns.
    fat.create(&["a.bin"], false).unwrap();
    fat.create(&["b.bin"], false).unwrap();
    let (a, b) = (bytes(3, 8 * 512), bytes(4, 8 * 512));
    for i in 0..8 {
        fat.write(&["a.bin"], i * 512, &a[i as usize * 512..][..512])
            .unwrap();
        fat.write(&["b.bin"], i * 512, &b[i as usize * 512..][..512])
            .unwrap();
    }
    let mut back = vec![0u8; a.len()];
    fat.read(&["a.bin"], 0, &mut back).unwrap();
    assert_eq!(back, a);
    fat.read(&["b.bin"], 0, &mut back).unwrap();
    assert_eq!(back, b);
    // An independent reader agrees, once the table is written out.
    fat.flush().unwrap();
    let img = fat.disk.0.0.clone();
    let fs = fatfs::FileSystem::new(Cursor::new(img), fatfs::FsOptions::new()).unwrap();
    let mut got = Vec::new();
    fs.root_dir()
        .open_file("big.bin")
        .unwrap()
        .read_to_end(&mut got)
        .unwrap();
    assert!(
        got == data,
        "big.bin: {} of {} bytes or other bytes",
        got.len(),
        data.len()
    );
    let mut got = Vec::new();
    fs.root_dir()
        .open_file("b.bin")
        .unwrap()
        .read_to_end(&mut got)
        .unwrap();
    assert!(
        got == b,
        "b.bin: {} of {} bytes or other bytes",
        got.len(),
        b.len()
    );
}
