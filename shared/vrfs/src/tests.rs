//! Host tests: operations against a model, remounts, a full checker run
//! after each, and crashes at every write of a commit sequence.

extern crate std;

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::sync::{Arc, Mutex};

use crate::format::BLOCK;
use crate::{BlockDevice, Error, Fs, Id, Kind, ROOT};

/// A device in memory; with a log of every write and flush, shared so a
/// test can look at it after the filesystem is gone.
#[derive(Clone)]
struct Ram {
    data: Arc<Mutex<Vec<u8>>>,
    log: Option<Arc<Mutex<Vec<Op>>>>,
}

#[derive(Clone)]
enum Op {
    Write(u64, Vec<u8>),
    Flush,
}

impl Ram {
    fn new(blocks: u64) -> Self {
        Self {
            data: Arc::new(Mutex::new(alloc::vec![0; blocks as usize * BLOCK])),
            log: None,
        }
    }

    fn logged(&self) -> Self {
        Self {
            data: Arc::new(Mutex::new(self.data.lock().unwrap().clone())),
            log: Some(Arc::new(Mutex::new(Vec::new()))),
        }
    }

    fn image(&self) -> Vec<u8> {
        self.data.lock().unwrap().clone()
    }

    fn from_image(image: Vec<u8>) -> Self {
        Self {
            data: Arc::new(Mutex::new(image)),
            log: None,
        }
    }
}

impl BlockDevice for Ram {
    fn blocks(&self) -> u64 {
        (self.data.lock().unwrap().len() / BLOCK) as u64
    }

    fn read(&mut self, start: u64, buf: &mut [u8]) -> Result<(), Error> {
        let d = self.data.lock().unwrap();
        let at = start as usize * BLOCK;
        let src = d.get(at..at + buf.len()).ok_or(Error::Io)?;
        buf.copy_from_slice(src);
        Ok(())
    }

    fn write(&mut self, start: u64, buf: &[u8]) -> Result<(), Error> {
        let mut d = self.data.lock().unwrap();
        let at = start as usize * BLOCK;
        d.get_mut(at..at + buf.len())
            .ok_or(Error::Io)?
            .copy_from_slice(buf);
        if let Some(log) = &self.log {
            for (i, b) in buf.chunks(BLOCK).enumerate() {
                log.lock()
                    .unwrap()
                    .push(Op::Write(start + i as u64, b.to_vec()));
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        if let Some(log) = &self.log {
            log.lock().unwrap().push(Op::Flush);
        }
        Ok(())
    }
}

/// A small deterministic random generator (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        let seed = self.next();
        (0..n)
            .map(|i| (seed.wrapping_mul(i as u64 + 7) >> 11) as u8)
            .collect()
    }
}

/// The model: every file by path ("a", "d/b"), and the directories.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Model {
    files: BTreeMap<String, Vec<u8>>,
    dirs: Vec<String>,
}

fn new_fs(blocks: u64) -> Fs<Ram> {
    Fs::format(Ram::new(blocks), [7; 16], 1).unwrap()
}

fn clean(fs: &mut Fs<Ram>) {
    let r = fs.check(true).unwrap();
    assert!(r.problems.is_empty(), "problems: {:#?}", r.problems);
}

fn resolve(fs: &mut Fs<Ram>, path: &str) -> (Id, String) {
    match path.split_once('/') {
        Some((d, n)) => (fs.lookup(ROOT, d).unwrap(), n.to_string()),
        None => (ROOT, path.to_string()),
    }
}

fn read_all(fs: &mut Fs<Ram>, id: Id) -> Vec<u8> {
    let size = fs.stat(id).unwrap().size as usize;
    let mut b = alloc::vec![0xAA; size];
    assert_eq!(fs.read(id, 0, &mut b).unwrap(), size);
    b
}

/// What the volume holds, in model form.
fn snapshot(fs: &mut Fs<Ram>) -> Model {
    let mut m = Model::default();
    for e in fs.readdir(ROOT).unwrap() {
        match e.kind {
            Kind::File => {
                let data = read_all(fs, e.id);
                m.files.insert(e.name, data);
            }
            Kind::Dir => {
                for f in fs.readdir(e.id).unwrap() {
                    assert_eq!(f.kind, Kind::File);
                    let data = read_all(fs, f.id);
                    m.files
                        .insert(alloc::format!("{}/{}", e.name, f.name), data);
                }
                m.dirs.push(e.name);
            }
        }
    }
    m.dirs.sort();
    m
}

/// One random operation on both the volume and the model.
fn step(fs: &mut Fs<Ram>, m: &mut Model, rng: &mut Rng, max_write: usize) {
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let dirs = ["x", "y"];
    let pick_dir = |rng: &mut Rng, m: &Model| -> Option<String> {
        if m.dirs.is_empty() || rng.below(3) == 0 {
            None
        } else {
            Some(m.dirs[rng.below(m.dirs.len() as u64) as usize].clone())
        }
    };
    let path = |d: &Option<String>, n: &str| match d {
        Some(d) => alloc::format!("{d}/{n}"),
        None => n.to_string(),
    };
    match rng.below(10) {
        0 => {
            let d = dirs[rng.below(2) as usize];
            if !m.dirs.iter().any(|x| x == d) && !m.files.contains_key(d) {
                fs.create(ROOT, d, Kind::Dir).unwrap();
                m.dirs.push(d.to_string());
                m.dirs.sort();
            }
        }
        1..=4 => {
            // Write somewhere in a file (creating it).
            let d = pick_dir(rng, m);
            let n = names[rng.below(names.len() as u64) as usize];
            let p = path(&d, n);
            if m.dirs.contains(&p) {
                return;
            }
            let (dir, name) = resolve(fs, &p);
            let id = match fs.lookup(dir, &name) {
                Ok(id) => id,
                Err(Error::NotFound) => fs.create(dir, &name, Kind::File).unwrap(),
                Err(e) => panic!("{e:?}"),
            };
            let cur = m.files.entry(p).or_default();
            let len = rng.below(max_write as u64 + 1) as usize;
            let off = rng.below(cur.len() as u64 + 9000) as usize;
            let data = rng.bytes(len);
            fs.write(id, off as u64, &data).unwrap();
            if len > 0 {
                if cur.len() < off + len {
                    cur.resize(off + len, 0);
                }
                cur[off..off + len].copy_from_slice(&data);
            }
        }
        5 => {
            let Some(p) = m
                .files
                .keys()
                .nth(rng.below(m.files.len() as u64) as usize)
                .cloned()
            else {
                return;
            };
            let (dir, name) = resolve(fs, &p);
            fs.remove(dir, &name).unwrap();
            m.files.remove(&p);
        }
        6 | 7 => {
            let Some(p) = m
                .files
                .keys()
                .nth(rng.below(m.files.len() as u64) as usize)
                .cloned()
            else {
                return;
            };
            let d = pick_dir(rng, m);
            let to = path(&d, names[rng.below(names.len() as u64) as usize]);
            if m.dirs.contains(&to) {
                return;
            }
            let (fd, fname) = resolve(fs, &p);
            let (td, tname) = resolve(fs, &to);
            fs.rename(fd, &fname, td, &tname).unwrap();
            let data = m.files.remove(&p).unwrap();
            m.files.insert(to, data);
        }
        8 => {
            let Some(p) = m
                .files
                .keys()
                .nth(rng.below(m.files.len() as u64) as usize)
                .cloned()
            else {
                return;
            };
            let (dir, name) = resolve(fs, &p);
            let id = fs.lookup(dir, &name).unwrap();
            let cur = m.files.get_mut(&p).unwrap();
            let size = rng.below(cur.len() as u64 * 2 + 10) as usize;
            fs.truncate(id, size as u64).unwrap();
            cur.resize(size, 0);
        }
        _ => {
            // Remove an empty directory, if one is.
            if let Some(d) = m.dirs.first().cloned()
                && !m
                    .files
                    .keys()
                    .any(|k| k.starts_with(&alloc::format!("{d}/")))
            {
                fs.remove(ROOT, &d).unwrap();
                m.dirs.retain(|x| *x != d);
            }
        }
    }
}

#[test]
fn format_mount_and_check() {
    let mut fs = new_fs(256);
    clean(&mut fs);
    let dev = fs.into_device();
    let mut fs = Fs::mount(dev).unwrap();
    assert_eq!(fs.generation(), 1);
    assert_eq!(fs.readdir(ROOT).unwrap(), Vec::new());
    clean(&mut fs);
}

#[test]
fn not_a_volume() {
    assert_eq!(Fs::mount(Ram::new(64)).err(), Some(Error::NotVrfs));
}

#[test]
fn files_and_directories() {
    let mut fs = new_fs(4096);
    let d = fs.create(ROOT, "docs", Kind::Dir).unwrap();
    let f = fs.create(d, "notes.txt", Kind::File).unwrap();
    assert_eq!(fs.create(d, "notes.txt", Kind::File), Err(Error::Exists));
    assert_eq!(fs.create(d, "a/b", Kind::File), Err(Error::BadName));
    fs.write(f, 0, b"hello").unwrap();
    fs.write(f, 3, b"p me").unwrap();
    let mut b = [0u8; 16];
    assert_eq!(fs.read(f, 0, &mut b).unwrap(), 7);
    assert_eq!(&b[..7], b"help me");
    // Big: past the inline limit, unaligned, with a hole.
    let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    fs.write(f, 10_001, &big).unwrap();
    let all = read_all(&mut fs, f);
    assert_eq!(&all[..7], b"help me");
    assert!(all[7..10_001].iter().all(|&x| x == 0));
    assert_eq!(&all[10_001..], &big[..]);
    assert_eq!(fs.remove(ROOT, "docs"), Err(Error::NotEmpty));
    fs.rename(d, "notes.txt", ROOT, "moved").unwrap();
    assert_eq!(fs.lookup(ROOT, "moved").unwrap(), f);
    assert_eq!(fs.rename(ROOT, "docs", d, "inside"), Err(Error::Invalid));
    fs.truncate(f, 5000).unwrap();
    fs.commit().unwrap();
    clean(&mut fs);
    let mut fs = Fs::mount(fs.into_device()).unwrap();
    let all = read_all(&mut fs, f);
    assert_eq!(&all[..7], b"help me");
    assert_eq!(all.len(), 5000);
    fs.remove(ROOT, "moved").unwrap();
    fs.remove(ROOT, "docs").unwrap();
    fs.commit().unwrap();
    let r = fs.check(true).unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(r.files, 0);
    assert_eq!(r.dirs, 1);
}

#[test]
fn many_names_split_the_tree() {
    let mut fs = new_fs(8192);
    for i in 0..3000 {
        let id = fs
            .create(ROOT, &alloc::format!("file-{i:05}"), Kind::File)
            .unwrap();
        fs.write(id, 0, alloc::format!("{i}").as_bytes()).unwrap();
        if i % 500 == 0 {
            fs.commit().unwrap();
        }
    }
    fs.commit().unwrap();
    clean(&mut fs);
    let mut fs = Fs::mount(fs.into_device()).unwrap();
    let list = fs.readdir(ROOT).unwrap();
    assert_eq!(list.len(), 3000);
    assert_eq!(list[1234].name, "file-01234");
    for i in (0..3000).step_by(2) {
        fs.remove(ROOT, &alloc::format!("file-{i:05}")).unwrap();
    }
    fs.commit().unwrap();
    clean(&mut fs);
    let id = fs.lookup(ROOT, "file-02999").unwrap();
    assert_eq!(read_all(&mut fs, id), b"2999");
}

#[test]
fn random_operations_match_the_model() {
    for seed in 1..=6u64 {
        let mut fs = new_fs(16384);
        let mut m = Model::default();
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        for i in 0..400 {
            step(&mut fs, &mut m, &mut rng, 20_000);
            if i % 37 == 0 {
                fs.commit().unwrap();
            }
            if i % 101 == 0 {
                fs.commit().unwrap();
                clean(&mut fs);
                fs = Fs::mount(fs.into_device()).unwrap();
                assert_eq!(snapshot(&mut fs), m, "seed {seed} step {i}");
            }
        }
        fs.commit().unwrap();
        clean(&mut fs);
        assert_eq!(snapshot(&mut fs), m);
    }
}

#[test]
fn full_volume_says_no_space_and_deletes_still_work() {
    let mut fs = new_fs(512);
    let f = fs.create(ROOT, "big", Kind::File).unwrap();
    let chunk = alloc::vec![1u8; 64 * 1024];
    let mut off = 0;
    loop {
        match fs.write(f, off, &chunk) {
            Ok(()) => off += chunk.len() as u64,
            Err(Error::NoSpace) => break,
            Err(e) => panic!("{e:?}"),
        }
        fs.commit().unwrap();
    }
    fs.commit().unwrap();
    clean(&mut fs);
    fs.remove(ROOT, "big").unwrap();
    fs.commit().unwrap();
    clean(&mut fs);
    let g = fs.create(ROOT, "again", Kind::File).unwrap();
    fs.write(g, 0, &chunk).unwrap();
    fs.commit().unwrap();
    clean(&mut fs);
}

/// Replays the first `n` entries of `log` on `base` as a crash would
/// leave them: everything up to the last flush before `n`, and a random
/// part of what came after it.
fn crashed(base: &[u8], log: &[Op], n: usize, rng: &mut Rng) -> Vec<u8> {
    let mut image = base.to_vec();
    let durable = log[..n]
        .iter()
        .rposition(|o| matches!(o, Op::Flush))
        .map_or(0, |i| i + 1);
    for (i, op) in log[..n].iter().enumerate() {
        if let Op::Write(b, data) = op
            && (i < durable || rng.below(2) == 0)
        {
            let at = *b as usize * BLOCK;
            image[at..at + BLOCK].copy_from_slice(data);
        }
    }
    image
}

#[test]
fn a_crash_at_any_write_leaves_a_committed_state() {
    let blocks = 2048;
    let fs = new_fs(blocks);
    let base = fs.into_device().image();
    let dev = Ram::from_image(base.clone()).logged();
    let log = dev.log.clone().unwrap();
    let mut fs = Fs::mount(dev).unwrap();
    let mut rng = Rng(0xC0FFEE);
    let mut m = Model::default();
    // The state of each generation, and where in the log it landed.
    let mut states: BTreeMap<u64, Model> = BTreeMap::new();
    states.insert(fs.generation(), m.clone());
    let mut landed: Vec<(usize, u64)> = alloc::vec![(0, fs.generation())];
    for i in 0..120 {
        step(&mut fs, &mut m, &mut rng, 30_000);
        if i % 8 == 7 {
            fs.commit().unwrap();
            states.insert(fs.generation(), m.clone());
            landed.push((log.lock().unwrap().len(), fs.generation()));
        }
    }
    let log = log.lock().unwrap().clone();
    let mut crash_rng = Rng(42);
    let mut seen = BTreeMap::new();
    for n in 0..=log.len() {
        let image = crashed(&base, &log, n, &mut crash_rng);
        let mut fs =
            Fs::mount(Ram::from_image(image)).unwrap_or_else(|e| panic!("crash at {n}: {e:?}"));
        let g = fs.generation();
        // At least the last commit whose final flush happened before n.
        let floor = landed
            .iter()
            .filter(|l| l.0 <= n)
            .map(|l| l.1)
            .max()
            .unwrap_or(0);
        assert!(
            g >= floor,
            "crash at {n}: generation {g}, but {floor} had landed"
        );
        let want = states
            .get(&g)
            .unwrap_or_else(|| panic!("crash at {n}: unknown generation {g}"));
        let r = fs.check(false).unwrap();
        assert!(r.problems.is_empty(), "crash at {n}: {:?}", r.problems);
        assert_eq!(&snapshot(&mut fs), want, "crash at {n}, generation {g}");
        *seen.entry(g).or_insert(0) += 1;
    }
    assert!(
        seen.len() > 10,
        "crashes landed in only {} generations",
        seen.len()
    );
}

#[test]
fn corruption_is_reported_not_returned() {
    let mut fs = new_fs(1024);
    let f = fs.create(ROOT, "f", Kind::File).unwrap();
    fs.write(f, 0, &alloc::vec![9u8; 40_000]).unwrap();
    fs.commit().unwrap();
    let dev = fs.into_device();
    // Flip a byte in every data block (they are after the first nodes).
    let mut image = dev.image();
    let mut fs = Fs::mount(Ram::from_image(image.clone())).unwrap();
    let r = fs.check(true).unwrap();
    assert!(r.problems.is_empty());
    let mut hit = 0;
    for b in 3..1024 {
        let at = b * BLOCK;
        if image[at..at + BLOCK].iter().all(|&x| x == 9) {
            image[at + 100] ^= 1;
            hit += 1;
        }
    }
    assert!(hit >= 9);
    let mut fs = Fs::mount(Ram::from_image(image)).unwrap();
    let mut buf = alloc::vec![0u8; 40_000];
    assert!(matches!(fs.read(f, 0, &mut buf), Err(Error::Corrupt(_))));
    let r = fs.check(true).unwrap();
    assert!(!r.problems.is_empty());
}

/// Many files written, overwritten, renamed and deleted in turn, 128 MiB
/// of data in all, with commits along the way; the volume checks clean
/// and holds what the model says.
#[test]
fn stress_128_mib() {
    let mut fs = new_fs(16384); // 64 MiB
    let mut rng = Rng(0x5EED);
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut written = 0usize;
    let mut i = 0u64;
    while written < 128 << 20 {
        i += 1;
        let name = alloc::format!("f{}", rng.below(64));
        match rng.below(6) {
            0 if m.contains_key(&name) => {
                fs.remove(ROOT, &name).unwrap();
                m.remove(&name);
            }
            1 if m.contains_key(&name) => {
                let to = alloc::format!("f{}", rng.below(64));
                fs.rename(ROOT, &name, ROOT, &to).unwrap();
                let d = m.remove(&name).unwrap();
                m.insert(to, d);
            }
            _ => {
                let id = match fs.lookup(ROOT, &name) {
                    Ok(id) => id,
                    Err(_) => fs.create(ROOT, &name, Kind::File).unwrap(),
                };
                let len = 1 + rng.below(1 << 20) as usize;
                let cur = m.entry(name).or_default();
                let off = rng.below(cur.len() as u64 + 1) as usize;
                let data = rng.bytes(len);
                match fs.write(id, off as u64, &data) {
                    Ok(()) => {
                        if cur.len() < off + len {
                            cur.resize(off + len, 0);
                        }
                        cur[off..off + len].copy_from_slice(&data);
                        written += len;
                    }
                    Err(Error::NoSpace) => {
                        // Make room: drop the largest file.
                        let big = m
                            .iter()
                            .max_by_key(|e| e.1.len())
                            .map(|e| e.0.clone())
                            .unwrap();
                        fs.remove(ROOT, &big).unwrap();
                        m.remove(&big);
                    }
                    Err(e) => panic!("{e:?}"),
                }
            }
        }
        if i % 16 == 0 {
            fs.commit().unwrap();
        }
    }
    fs.commit().unwrap();
    clean(&mut fs);
    let mut fs = Fs::mount(fs.into_device()).unwrap();
    for (name, data) in &m {
        let id = fs.lookup(ROOT, name).unwrap();
        assert!(read_all(&mut fs, id) == *data, "{name} differs");
    }
}
