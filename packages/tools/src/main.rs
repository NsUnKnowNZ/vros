//! `tools`: command-line tools for files (docs/plans/M16.md step 4), one
//! program; the name it runs as (`ls`, `cat`, ...) says which. Paths are
//! in the home directory (permission `home`): `/` is home. Written here,
//! with std only: no dependencies.
#![forbid(unsafe_code)]

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

type Result<T> = std::result::Result<T, String>;

fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    let name = args.first().cloned().unwrap_or_default();
    let tool = name.rsplit('/').next().unwrap_or(&name).to_string();
    args.remove(0);
    let out = io::stdout();
    let mut out = io::BufWriter::new(out.lock());
    let r = match tool.as_str() {
        "ls" => ls(&args, &mut out),
        "cat" => cat(&args, &mut out),
        "head" => ends(&args, &mut out, true),
        "tail" => ends(&args, &mut out, false),
        "wc" => wc(&args, &mut out),
        "grep" => grep(&args, &mut out),
        "find" => find(&args, &mut out),
        "cp" => cp(&args, &mut out),
        "mv" => mv(&args, &mut out),
        "rm" => rm(&args, &mut out),
        "mkdir" => mkdir(&args, &mut out),
        "touch" => touch(&args, &mut out),
        "du" => du(&args, &mut out),
        "date" => date(&mut out),
        other => Err(format!(
            "{other}: not one of ls cat head tail wc grep find cp mv rm mkdir touch du date"
        )),
    };
    let _ = out.flush();
    drop(out);
    if let Err(why) = r {
        println!("{tool}: {why}");
        std::process::exit(1);
    }
}

/// Splits `-x` flags (and `-n N` style options in `with_value`) from
/// the other arguments.
fn flags<'a>(
    args: &'a [String],
    with_value: &[&str],
) -> (Vec<(String, Option<&'a str>)>, Vec<&'a str>) {
    let mut f = Vec::new();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a.len() > 1 && a.starts_with('-') && rest.is_empty() {
            if with_value.contains(&a) {
                f.push((a.to_string(), args.get(i + 1).map(String::as_str)));
                i += 1;
            } else {
                for c in a[1..].chars() {
                    f.push((format!("-{c}"), None));
                }
            }
        } else {
            rest.push(a);
        }
        i += 1;
    }
    (f, rest)
}

fn has(f: &[(String, Option<&str>)], name: &str) -> bool {
    f.iter().any(|(n, _)| n == name)
}

fn value<'a>(f: &[(String, Option<&'a str>)], name: &str) -> Option<&'a str> {
    f.iter().find(|(n, _)| n == name).and_then(|(_, v)| *v)
}

fn err(path: &str, e: io::Error) -> String {
    format!("{path}: {e}")
}

fn human(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1}G", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1}M", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1}K", n as f64 / 1024.0),
        n => format!("{n}"),
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// A folder's entries, sorted: (name, is folder, size).
fn entries(dir: &str) -> Result<Vec<(String, bool, u64)>> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir).map_err(|e| err(dir, e))? {
        let e = e.map_err(|e| err(dir, e))?;
        let name = e.file_name().to_string_lossy().into_owned();
        let meta = fs::metadata(join(dir, &name));
        let is_dir = meta.as_ref().is_ok_and(|m| m.is_dir());
        v.push((name, is_dir, meta.map_or(0, |m| m.len())));
    }
    v.sort();
    Ok(v)
}

fn ls(args: &[String], out: &mut impl Write) -> Result<()> {
    let (f, paths) = flags(args, &[]);
    let long = has(&f, "-l");
    let paths = if paths.is_empty() { vec!["/"] } else { paths };
    for (i, p) in paths.iter().enumerate() {
        let meta = fs::metadata(p).map_err(|e| err(p, e))?;
        if !meta.is_dir() {
            if long {
                let _ = writeln!(out, "{:>8}  {p}", human(meta.len()));
            } else {
                let _ = writeln!(out, "{p}");
            }
            continue;
        }
        if paths.len() > 1 {
            let _ = writeln!(out, "{}{p}:", if i > 0 { "\n" } else { "" });
        }
        for (name, dir, size) in entries(p)? {
            let shown = if dir { format!("{name}/") } else { name };
            if long {
                let size = if dir { "-".into() } else { human(size) };
                let _ = writeln!(out, "{size:>8}  {shown}");
            } else {
                let _ = writeln!(out, "{shown}");
            }
        }
    }
    Ok(())
}

fn read(path: &str) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    fs::File::open(path)
        .and_then(|mut f| f.read_to_end(&mut v))
        .map_err(|e| err(path, e))?;
    Ok(v)
}

fn cat(args: &[String], out: &mut impl Write) -> Result<()> {
    if args.is_empty() {
        return Err("usage: cat FILE...".into());
    }
    for p in args {
        let _ = out.write_all(&read(p)?);
    }
    Ok(())
}

fn ends(args: &[String], out: &mut impl Write, head: bool) -> Result<()> {
    let (f, files) = flags(args, &["-n"]);
    let n: usize = match value(&f, "-n") {
        Some(v) => v.parse().map_err(|_| format!("-n {v}: not a number"))?,
        None => 10,
    };
    if files.is_empty() {
        return Err(format!(
            "usage: {} [-n N] FILE...",
            if head { "head" } else { "tail" }
        ));
    }
    for (i, p) in files.iter().enumerate() {
        if files.len() > 1 {
            let _ = writeln!(out, "{}==> {p} <==", if i > 0 { "\n" } else { "" });
        }
        let text = String::from_utf8_lossy(&read(p)?).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        let part = if head {
            &lines[..n.min(lines.len())]
        } else {
            &lines[lines.len().saturating_sub(n)..]
        };
        for l in part {
            let _ = writeln!(out, "{l}");
        }
    }
    Ok(())
}

fn wc(args: &[String], out: &mut impl Write) -> Result<()> {
    if args.is_empty() {
        return Err("usage: wc FILE...".into());
    }
    let mut total = (0, 0, 0);
    for p in args {
        let b = read(p)?;
        let lines = b.iter().filter(|&&c| c == b'\n').count();
        let words = String::from_utf8_lossy(&b).split_whitespace().count();
        let _ = writeln!(out, "{lines:>7} {words:>7} {:>9} {p}", b.len());
        total = (total.0 + lines, total.1 + words, total.2 + b.len());
    }
    if args.len() > 1 {
        let _ = writeln!(out, "{:>7} {:>7} {:>9} total", total.0, total.1, total.2);
    }
    Ok(())
}

/// Every file under `path` (itself if it is a file).
fn walk(path: &str, files: &mut Vec<String>, dirs: &mut Vec<String>) -> Result<()> {
    let meta = fs::metadata(path).map_err(|e| err(path, e))?;
    if meta.is_dir() {
        dirs.push(path.to_string());
        for (name, _, _) in entries(path)? {
            walk(&join(path, &name), files, dirs)?;
        }
    } else {
        files.push(path.to_string());
    }
    Ok(())
}

fn grep(args: &[String], out: &mut impl Write) -> Result<()> {
    let (f, rest) = flags(args, &[]);
    let Some((&needle, paths)) = rest.split_first() else {
        return Err("usage: grep [-i] [-n] [-r] TEXT PATH...".into());
    };
    let (ignore, numbers, recurse) = (has(&f, "-i"), has(&f, "-n"), has(&f, "-r"));
    let paths = if paths.is_empty() && recurse {
        vec!["/"]
    } else {
        paths.to_vec()
    };
    if paths.is_empty() {
        return Err("grep: which files? (grep TEXT FILE, or -r)".into());
    }
    let mut files = Vec::new();
    for p in &paths {
        if recurse {
            walk(p, &mut files, &mut Vec::new())?;
        } else {
            files.push(p.to_string());
        }
    }
    let needle_l = needle.to_lowercase();
    let many = files.len() > 1;
    let mut found = 0;
    for file in &files {
        let Ok(b) = read(file) else { continue };
        if b.contains(&0) {
            continue;
        }
        for (i, line) in String::from_utf8_lossy(&b).lines().enumerate() {
            let hit = if ignore {
                line.to_lowercase().contains(&needle_l)
            } else {
                line.contains(needle)
            };
            if hit {
                found += 1;
                let mut prefix = String::new();
                if many {
                    prefix.push_str(file);
                    prefix.push(':');
                }
                if numbers {
                    prefix.push_str(&format!("{}:", i + 1));
                }
                let _ = writeln!(out, "{prefix}{line}");
            }
        }
    }
    if found == 0 {
        return Err(format!("no line has {needle:?}"));
    }
    Ok(())
}

/// Whether `name` matches `pattern` (`*` any run, `?` one character).
fn glob(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

fn find(args: &[String], out: &mut impl Write) -> Result<()> {
    let mut start = "/".to_string();
    let mut name = None;
    let mut kind = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-name" => {
                name = Some(args.get(i + 1).ok_or("-name needs a pattern")?.clone());
                i += 1;
            }
            "-type" => {
                kind = Some(args.get(i + 1).ok_or("-type needs f or d")?.clone());
                i += 1;
            }
            p if !p.starts_with('-') => start = p.to_string(),
            other => {
                return Err(format!(
                    "{other}: unknown (find [PATH] [-name PATTERN] [-type f|d])"
                ));
            }
        }
        i += 1;
    }
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    walk(&start, &mut files, &mut dirs)?;
    let mut all: Vec<(String, bool)> = files
        .into_iter()
        .map(|f| (f, false))
        .chain(dirs.into_iter().map(|d| (d, true)))
        .collect();
    all.sort();
    for (path, dir) in all {
        let base = path.rsplit('/').next().unwrap_or(&path);
        let kind_ok = match kind.as_deref() {
            Some("f") => !dir,
            Some("d") => dir,
            _ => true,
        };
        if kind_ok && name.as_deref().is_none_or(|n| glob(n, base)) {
            let _ = writeln!(out, "{path}");
        }
    }
    Ok(())
}

/// Copies a file, or with `recurse` a folder; bytes copied.
fn copy(from: &str, to: &str, recurse: bool) -> Result<u64> {
    let meta = fs::metadata(from).map_err(|e| err(from, e))?;
    // Into a folder that exists: keep the name.
    let to = if fs::metadata(to).is_ok_and(|m| m.is_dir()) {
        join(
            to,
            Path::new(from)
                .file_name()
                .map_or("", |n| n.to_str().unwrap_or("")),
        )
    } else {
        to.to_string()
    };
    if meta.is_dir() {
        if !recurse {
            return Err(format!("{from} is a folder (cp -r copies folders)"));
        }
        fs::create_dir(&to).map_err(|e| err(&to, e))?;
        let mut n = 0;
        for (name, _, _) in entries(from)? {
            n += copy(&join(from, &name), &join(&to, &name), true)?;
        }
        Ok(n)
    } else {
        fs::copy(from, &to).map_err(|e| err(&to, e))
    }
}

fn cp(args: &[String], out: &mut impl Write) -> Result<()> {
    let (f, rest) = flags(args, &[]);
    let [from, to] = rest[..] else {
        return Err("usage: cp [-r] FROM TO".into());
    };
    let n = copy(from, to, has(&f, "-r"))?;
    let _ = writeln!(out, "copied {from} to {to} ({} bytes)", n);
    Ok(())
}

fn mv(args: &[String], out: &mut impl Write) -> Result<()> {
    let [from, to] = args else {
        return Err("usage: mv FROM TO".into());
    };
    let to = if fs::metadata(to).is_ok_and(|m| m.is_dir()) {
        join(
            to,
            Path::new(from)
                .file_name()
                .map_or("", |n| n.to_str().unwrap_or("")),
        )
    } else {
        to.clone()
    };
    fs::rename(from, &to).map_err(|e| err(from, e))?;
    let _ = writeln!(out, "moved {from} to {to}");
    Ok(())
}

fn rm(args: &[String], out: &mut impl Write) -> Result<()> {
    let (f, paths) = flags(args, &[]);
    if paths.is_empty() {
        return Err("usage: rm [-r] PATH...".into());
    }
    for p in paths {
        if p == "/" {
            return Err("will not delete the whole home directory".into());
        }
        let meta = fs::metadata(p).map_err(|e| err(p, e))?;
        if meta.is_dir() {
            if !has(&f, "-r") {
                return Err(format!("{p} is a folder (rm -r deletes folders)"));
            }
            fs::remove_dir_all(p).map_err(|e| err(p, e))?;
        } else {
            fs::remove_file(p).map_err(|e| err(p, e))?;
        }
        let _ = writeln!(out, "deleted {p}");
    }
    Ok(())
}

fn mkdir(args: &[String], out: &mut impl Write) -> Result<()> {
    let (f, dirs) = flags(args, &[]);
    if dirs.is_empty() {
        return Err("usage: mkdir [-p] DIR...".into());
    }
    for d in dirs {
        let r = if has(&f, "-p") {
            fs::create_dir_all(d)
        } else {
            fs::create_dir(d)
        };
        r.map_err(|e| err(d, e))?;
        let _ = writeln!(out, "made {d}");
    }
    Ok(())
}

fn touch(args: &[String], _out: &mut impl Write) -> Result<()> {
    if args.is_empty() {
        return Err("usage: touch FILE...".into());
    }
    for p in args {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .map_err(|e| err(p, e))?;
    }
    Ok(())
}

fn du(args: &[String], out: &mut impl Write) -> Result<()> {
    let paths: Vec<&str> = if args.is_empty() {
        vec!["/"]
    } else {
        args.iter().map(String::as_str).collect()
    };
    for p in paths {
        let (mut files, mut dirs) = (Vec::new(), Vec::new());
        walk(p, &mut files, &mut dirs)?;
        let total: u64 = files
            .iter()
            .filter_map(|f| fs::metadata(f).ok())
            .map(|m| m.len())
            .sum();
        let _ = writeln!(
            out,
            "{:>8}  {p}  ({} file(s), {} folder(s))",
            human(total),
            files.len(),
            dirs.len()
        );
    }
    Ok(())
}

/// Year, month, day of a day count since 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `date`: the time now, UTC.
fn date(out: &mut impl Write) -> Result<()> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    // Before 2020: VROS counts from boot (the firmware gave no time).
    if secs < 1_577_836_800 {
        return Err(format!(
            "the time is not known (no firmware clock); up {secs} s"
        ));
    }
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    writeln!(
        out,
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        t / 3600,
        t / 60 % 60,
        t % 60
    )
    .map_err(|e| e.to_string())
}
