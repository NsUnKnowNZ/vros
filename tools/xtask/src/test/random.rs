//! `cargo xtask test --random [--seed S] [--minutes N]` (docs/plans/
//! M18.md §8): the desktop used at random.
//!
//! One boot of the soak image (the default system; `init` prints the
//! system's memory each minute) on a fresh volume that carries the
//! everyday apps. Bursts of input from the seed go in whenever the
//! machine has been quiet for half a second: an app opened by name, text
//! typed at whatever has the focus, a `Super` key, the pointer moved and
//! clicked, a harmless `vros` line. The run has two halves. Every few
//! bursts, and at the end of each half, the test brings the desktop to a
//! known state (`Esc`, `Esc`, `Super+Space`) and waits for the shell to
//! say so: that is the check for a hang, and there the shell's count of
//! key presses must equal the count sent. At the end of each half every
//! window and task is closed by command and the memory in use is read
//! from the second minute report after that.
//!
//! Left out on purpose, because they do what they say and the test
//! would then report it: the Lens latched (`Super+I`: its `k` stops a
//! process), the monitor (the same), `vros svc off`, `vros proc stop`,
//! and passwords (a random one would lock the test out).
//!
//! Checks: the run ends when asked with every wait met; no fault, panic,
//! restart or service gone; every refusal says why; memory after the
//! second half within 2 MiB of memory after the first; no key lost.

use super::m13::{command, lines, open_command, quit};
use super::soak::{memory, used};
use super::{Check, accel_label, boot_driven, print_report, qmp_keys, session_report};
use crate::{Result, build, package, qemu, root, volume};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Apps opened by name (the monitor is left out: see the top).
const APPS: [&str; 6] = ["term", "edit", "files", "view", "web", "settings"];
/// Words typed into Command: they find actions, settings and panels.
const WORDS: [&str; 8] = ["lo", "keys", "res", "set", "net", "wel", "not", "clo"];
/// Lines that change nothing that lasts, or put it back.
const LINES: [&str; 20] = [
    "vros ps",
    "vros display",
    "vros settings",
    "vros net",
    "vros audio",
    "vros clock",
    "vros notifications",
    "vros task new",
    "vros close",
    "vros notify random-use",
    "vros welcome",
    "vros clip",
    "vros generations",
    "vros display 0 scale 1.25",
    "vros display 0 scale 1",
    "vros display 0 mode 1600x900@60",
    "vros display 0 mode 1920x1080@30",
    "vros display 0 mode 1920x1080@60",
    "vros theme list",
    "vros theme use graphite",
];
/// Keys typed at whatever has the focus.
const KEYS: [&str; 52] = [
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "0",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "spc",
    "spc",
    "ret",
    "ret",
    "backspace",
    "tab",
    "up",
    "down",
    "left",
    "right",
    "dot",
    "comma",
    "slash",
    "minus",
    "equal",
    "esc",
];
/// Keys pressed with `Super` (not `i`: the Lens latched).
const SUPER: [&str; 22] = [
    "spc",
    "ret",
    "tab",
    "tab",
    "w",
    "w",
    "h",
    "l",
    "left",
    "right",
    "bracket_left",
    "bracket_right",
    "1",
    "2",
    "3",
    "4",
    "n",
    "o",
    "grave_accent",
    "esc",
    "1",
    "2",
];
/// Keys pressed with `Super+Shift`.
const SUPER_SHIFT: [&str; 6] = ["h", "l", "1", "2", "3", "left"];

/// Programs that start and end by themselves or on purpose (not the
/// system's services and drivers).
const PROGRAMS: [&str; 10] = [
    "term", "edit", "files", "view", "web", "settings", "monitor", "tools", "theme", "vros",
];

/// Typed before everything is closed: what the lines above may have
/// left changed, put back, so that memory is compared like with like.
const RESET: [&str; 3] = [
    "vros display 0 mode 1920x1080@60",
    "vros display 0 scale 1",
    "vros theme use graphite",
];

/// A known state is asked for after this many bursts.
const PROBE_EVERY: u32 = 8;
/// A wait not met after this long is a hang.
const WAIT_LIMIT: Duration = Duration::from_secs(60);
/// Closing everything takes at most this many lines.
const CLOSE_LIMIT: u32 = 80;
/// Memory is read from this minute report after everything is closed
/// (the first can fall in the middle of the closing).
const MINUTES_AFTER: u8 = 2;
/// Memory may differ by this much between the two halves' ends.
const SLACK_KIB: u64 = 2048;

/// xorshift64*: the same bursts from the same seed, everywhere.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len() as u64) as usize]
    }
}

/// One burst: what it is (for the report) and its commands.
fn burst(rng: &mut Rng) -> (String, Vec<String>) {
    let key = |keys: &[&str]| vec![qmp_keys(keys, 40), "sleep:120".into()];
    match rng.below(100) {
        // An app by name.
        0..20 => {
            let app = rng.pick(&APPS);
            let mut c = open_command();
            c.push("sleep:400".into());
            c.extend(command(app));
            (format!("open {app}"), c)
        }
        // Text at the focus.
        20..45 => {
            let n = 3 + rng.below(10);
            let keys: Vec<&str> = (0..n).map(|_| rng.pick(&KEYS)).collect();
            let c = keys.iter().flat_map(|k| key(&[k])).collect();
            (format!("type {}", keys.join(" ")), c)
        }
        // A Super key.
        45..65 => {
            let k = rng.pick(&SUPER);
            (format!("Super+{k}"), key(&["meta_l", k]))
        }
        65..70 => {
            let k = rng.pick(&SUPER_SHIFT);
            (format!("Super+Shift+{k}"), key(&["meta_l", "shift", k]))
        }
        // The window in front closed, once or twice (apps are opened
        // more often than anything else closes them).
        70..75 => {
            let n = 1 + rng.below(2);
            let c = (0..n).flat_map(|_| key(&["meta_l", "w"])).collect();
            (format!("close {n}"), c)
        }
        // The pointer: a move, most often a click, now and then the wheel.
        75..88 => {
            let (x, y) = (rng.below(32768) as u32, rng.below(32768) as u32);
            let mut c = vec![super::qmp_move(x, y), "sleep:80".into()];
            let what = match rng.below(4) {
                0 => "move",
                1 => {
                    let down = rng.below(2) == 0;
                    for _ in 0..3 {
                        c.push(wheel(down));
                        c.push("sleep:60".into());
                    }
                    "wheel"
                }
                _ => {
                    c.push(super::qmp_button(true));
                    c.push("sleep:60".into());
                    c.push(super::qmp_button(false));
                    "click"
                }
            };
            (format!("{what} at {x},{y}"), c)
        }
        // A word in Command, and Enter on what it finds.
        88..93 => {
            let word = rng.pick(&WORDS);
            let mut c = open_command();
            c.push("sleep:400".into());
            c.extend(command(word));
            (format!("find {word}"), c)
        }
        // A line.
        _ => {
            let line = rng.pick(&LINES);
            let mut c = open_command();
            c.push("sleep:400".into());
            c.extend(command(line));
            (line.to_string(), c)
        }
    }
}

/// QMP: one notch of the wheel.
fn wheel(down: bool) -> String {
    let button = if down { "wheel-down" } else { "wheel-up" };
    format!(
        "{{\"execute\":\"input-send-event\",\"arguments\":{{\"events\":[{{\"type\":\"btn\",\"data\":{{\"button\":\"{button}\",\"down\":true}}}}]}}}}"
    )
}

/// What a wait is for.
enum Wait {
    /// A settled line with Command open and empty, every key sent so far
    /// counted by the shell.
    Known,
    /// A settled line that has this.
    Settled(&'static str),
    /// The answer (or refusal) of this line.
    Answered(String),
    /// A line that has this.
    Line(String),
}

/// What the run is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Until the desktop is up and the minute-1 memory report is in.
    Start,
    /// Bursts of half `n` (0 or 1).
    Bursts(usize),
    /// Closing everything after half `n`.
    Closing(usize),
    /// Waiting for minute reports after half `n`; `left` more to come.
    Measure(usize, u8),
    Done,
}

struct Run {
    rng: Rng,
    phase: Phase,
    /// What is waited for, and what to send when it comes.
    waits: VecDeque<(Wait, Vec<String>)>,
    wait_since: Instant,
    half: Duration,
    half_start: Instant,
    /// Key presses sent.
    sent: u64,
    bursts: u32,
    since_probe: u32,
    closes: u32,
    /// How many of [`RESET`] were typed in this closing.
    resets: usize,
    /// Every burst, for the report.
    log: Vec<String>,
    /// Memory in use (KiB): before the first burst, after each half.
    baseline: Option<u64>,
    after: [Option<(u64, u64)>; 2],
    /// Why the run was given up.
    failed: Option<String>,
    /// The shell's count beside the count sent, at each known state.
    counts: Vec<(u64, u64)>,
    last_settled: String,
}

/// The number after `key ` in a settled line.
fn number_after(line: &str, key: &str) -> Option<u64> {
    let rest = &line[line.find(key)? + key.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

impl Run {
    /// Counts the key presses in `commands` as sent.
    fn send(&mut self, commands: Vec<String>) -> Vec<String> {
        self.sent += commands
            .iter()
            .map(|c| c.matches("\"type\":\"qcode\"").count() as u64)
            .sum::<u64>();
        commands
    }

    fn wait(&mut self, wait: Wait, then: Vec<String>) {
        if self.waits.is_empty() {
            self.wait_since = Instant::now();
        }
        self.waits.push_back((wait, then));
    }

    fn give_up(&mut self, why: String) -> Vec<String> {
        self.failed.get_or_insert(why);
        self.phase = Phase::Done;
        self.waits.clear();
        quit()
    }

    /// Asks for the known state: Command open and empty.
    fn probe(&mut self) -> Vec<String> {
        self.since_probe = 0;
        let mut c = Vec::new();
        for _ in 0..2 {
            c.push(qmp_keys(&["esc"], 40));
            c.push("sleep:300".into());
        }
        c.extend(open_command());
        self.wait(Wait::Known, Vec::new());
        self.send(c)
    }

    /// With Command open and empty: the next line that closes something,
    /// or none when one empty task is left.
    fn close_next(&mut self, line: &str) -> Vec<String> {
        let (Some(task), Some(tasks), Some(windows)) = (
            number_after(line, ": task "),
            number_after(line, " of "),
            number_after(
                line,
                &format!(" of {}, ", number_after(line, " of ").unwrap_or(0)),
            ),
        ) else {
            return self.give_up(format!("a settled line without its counts: {line}"));
        };
        let typed_line = if let Some(line) = RESET.get(self.resets) {
            self.resets += 1;
            line.to_string()
        } else if tasks > 1 && task != 1 {
            "vros task switch 1".to_string()
        } else if tasks > 1 {
            format!("vros task stop {tasks}")
        } else if windows > 0 {
            "vros close".to_string()
        } else {
            // All closed: Command too, then the minute reports.
            let Phase::Closing(n) = self.phase else {
                return Vec::new();
            };
            self.phase = Phase::Measure(n, MINUTES_AFTER);
            return self.send(vec![qmp_keys(&["esc"], 40)]);
        };
        self.closes += 1;
        if self.closes > CLOSE_LIMIT {
            return self.give_up(format!(
                "not everything closed after {CLOSE_LIMIT} lines; last: {line}"
            ));
        }
        self.wait(Wait::Answered(typed_line.clone()), Vec::new());
        self.wait(Wait::Settled("command open"), vec![qmp_keys(&["esc"], 40)]);
        self.wait(Wait::Settled("command closed"), open_command());
        self.wait(Wait::Known, Vec::new());
        self.send(command(&typed_line))
    }

    /// A serial line.
    fn line(&mut self, line: &str) -> Vec<String> {
        if line.contains("shell: settled") {
            self.last_settled = line.trim().to_string();
            if line.contains("locked") {
                return self.give_up("the screen is locked: the random keys set a password".into());
            }
        }
        if let Phase::Measure(n, left) = self.phase
            && line.contains("soak: minute ")
        {
            if left > 1 {
                self.phase = Phase::Measure(n, left - 1);
                return Vec::new();
            }
            let minute = number_after(line, "soak: minute ").unwrap_or(0);
            let kib = number_after(line, "used_kib ").unwrap_or(0);
            self.after[n] = Some((minute, kib));
            if n == 0 {
                self.phase = Phase::Bursts(1);
                self.half_start = Instant::now();
                return Vec::new();
            }
            // The per-process lines of that minute follow it.
            self.phase = Phase::Done;
            self.wait(
                Wait::Line(format!("soak: mem {minute} ")),
                vec!["sleep:1500".into(), "{\"execute\":\"quit\"}".into()],
            );
            return Vec::new();
        }
        let Some((wait, _)) = self.waits.front() else {
            return Vec::new();
        };
        let met = match wait {
            Wait::Known => {
                line.contains("shell: settled")
                    && line.contains("command open \"\"")
                    && number_after(line, ", keys ") == Some(self.sent)
            }
            Wait::Settled(what) => line.contains("shell: settled") && line.contains(what),
            Wait::Answered(l) => {
                line.contains(&format!("shell: {l}"))
                    && (line.contains(" answered:") || line.contains(" refused:"))
            }
            Wait::Line(what) => line.contains(what.as_str()),
        };
        if !met {
            return Vec::new();
        }
        let Some((wait, then)) = self.waits.pop_front() else {
            return Vec::new();
        };
        self.wait_since = Instant::now();
        let mut out = self.send(then);
        match (wait, self.phase) {
            (Wait::Line(_), Phase::Start) if self.waits.is_empty() => {
                self.baseline = number_after(line, "used_kib ");
                self.phase = Phase::Bursts(0);
                self.half_start = Instant::now();
            }
            (Wait::Known, phase) => {
                self.counts
                    .push((number_after(line, ", keys ").unwrap_or(0), self.sent));
                match phase {
                    Phase::Closing(_) => out.extend(self.close_next(line)),
                    // Back to the bursts, Command closed.
                    _ => out.extend(self.send(vec![qmp_keys(&["esc"], 40)])),
                }
            }
            _ => {}
        }
        out
    }

    /// Half a second without a line.
    fn idle(&mut self) -> Vec<String> {
        if !self.waits.is_empty() {
            // A minute report can be a minute away.
            let limit = match self.waits.front() {
                Some((Wait::Line(_), _)) => WAIT_LIMIT * 3,
                _ => WAIT_LIMIT,
            };
            if self.wait_since.elapsed() > limit {
                let what = match self.waits.front() {
                    Some((Wait::Known, _)) => {
                        format!("Command open and empty with {} keys counted", self.sent)
                    }
                    Some((Wait::Settled(s), _)) => format!("a settled line with {s:?}"),
                    Some((Wait::Answered(l), _)) => format!("the answer to {l:?}"),
                    Some((Wait::Line(l), _)) => format!("a line with {l:?}"),
                    None => String::new(),
                };
                return self.give_up(format!(
                    "no {what} within {} s, after burst {} ({}); last: {}",
                    limit.as_secs(),
                    self.bursts,
                    self.log.last().map_or("none", String::as_str),
                    self.last_settled
                ));
            }
            return Vec::new();
        }
        let Phase::Bursts(n) = self.phase else {
            return Vec::new();
        };
        if self.half_start.elapsed() >= self.half {
            self.phase = Phase::Closing(n);
            self.closes = 0;
            self.resets = 0;
            return self.probe();
        }
        if self.since_probe >= PROBE_EVERY {
            return self.probe();
        }
        let (what, commands) = burst(&mut self.rng);
        self.bursts += 1;
        self.since_probe += 1;
        self.log.push(what);
        self.send(commands)
    }
}

/// The value after `flag` in the arguments.
fn value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

pub fn run(args: &[String]) -> Result<()> {
    let seed = match value(args, "--seed") {
        Some(s) => s.parse::<u64>().map_err(|_| "--seed wants a number")?,
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_secs()),
    }
    .max(1);
    let minutes = match value(args, "--minutes") {
        Some(m) => m.parse::<f64>().map_err(|_| "--minutes wants a number")?,
        None => 4.0,
    };
    if !(0.5..=600.0).contains(&minutes) {
        return Err("--minutes: from 0.5 to 600".into());
    }
    let image = build::image(build::Kind::Soak, None)?;
    println!("random-use image: {}", image.summary());
    println!(
        "random use: seed {seed}, {minutes} minute(s) of bursts, {} (replay: cargo xtask test --random --seed {seed} --minutes {minutes})",
        accel_label()
    );
    let disk = root().join("build").join("random-volume.img");
    volume::mkfs(&disk, Some(128))?;
    volume::bundle(&disk, &package::bundled()?)?;
    qemu::set_disks(vec![disk]);
    qemu::set_audio_silent(true);
    let result = session(&image, seed, minutes);
    qemu::set_audio_silent(false);
    qemu::set_disks(Vec::new());
    if result? {
        println!("random-use checks: PASSED (build/random-report.txt)");
        Ok(())
    } else {
        Err(format!(
            "random-use checks FAILED (build/random-report.txt); replay: cargo xtask test --random --seed {seed} --minutes {minutes}"
        ))
    }
}

fn session(image: &build::Image, seed: u64, minutes: f64) -> Result<bool> {
    let length = Duration::from_secs_f64(minutes * 60.0);
    let now = Instant::now();
    let mut run = Run {
        rng: Rng(seed),
        phase: Phase::Start,
        waits: VecDeque::new(),
        wait_since: now,
        half: length / 2,
        half_start: now,
        sent: 0,
        bursts: 0,
        since_probe: 0,
        closes: 0,
        resets: 0,
        log: Vec::new(),
        baseline: None,
        after: [None, None],
        failed: None,
        counts: Vec::new(),
        last_settled: String::new(),
    };
    // The desktop comes up with Command open (the welcome lines in it on
    // a new volume): Esc puts both away. The bursts start at the next
    // minute report, when the store has long installed the apps.
    run.wait(
        Wait::Settled("command open"),
        vec!["sleep:1000".into(), qmp_keys(&["esc"], 40)],
    );
    run.wait(Wait::Settled("command closed"), Vec::new());
    run.wait(Wait::Line("soak: minute ".into()), Vec::new());
    let run = RefCell::new(run);
    // Start-up, the bursts, two closings and four minute reports.
    let extra = length + Duration::from_secs(900);
    let s = boot_driven(
        &image.path,
        4,
        false,
        extra,
        &mut |line: &str| run.borrow_mut().line(line),
        &mut || run.borrow_mut().idle(),
    )?;
    let run = run.into_inner();
    let _ = std::fs::write(
        root().join("build").join("random-bursts.txt"),
        run.log
            .iter()
            .enumerate()
            .map(|(i, b)| format!("{}: {b}\n", i + 1))
            .collect::<String>(),
    );
    let text = lines(&s, "");
    let mut checks = Vec::new();

    checks.push(Check {
        name: "the run ends when asked: every known state reached, everything closed twice",
        ok: s.failure.is_none() && run.failed.is_none() && run.phase == Phase::Done,
        detail: format!(
            "{}{} burst(s), {} key press(es), {} known state(s) in {:.1} min{}",
            s.failure
                .as_ref()
                .map(|f| format!("{f}; "))
                .unwrap_or_default(),
            run.bursts,
            run.sent,
            run.counts.len(),
            s.elapsed / 60.0,
            run.failed
                .as_ref()
                .map(|f| format!("; gave up: {f}"))
                .unwrap_or_default()
        ),
    });

    let bad: Vec<&str> = text
        .iter()
        .filter(|l| {
            l.contains("fault")
                || l.contains("panicked")
                || l.contains("PANIC")
                || l.contains("FATAL")
                || l.contains(", restart ")
                || l.contains("could not start")
        })
        .copied()
        .collect();
    checks.push(Check {
        name: "no fault, panic or restart",
        ok: bad.is_empty(),
        detail: bad.iter().take(5).copied().collect::<Vec<_>>().join(" | "),
    });

    // The processes of the first per-process report (before any burst)
    // are the system's: all there at the end, same pids.
    let last_mem = lines(&s, "soak: mem ")
        .last()
        .and_then(|l| number_after(l, "soak: mem "))
        .unwrap_or(0);
    let (mut first, end) = (memory(&s, 0), memory(&s, last_mem));
    first.retain(|(name, _), _| !PROGRAMS.contains(&name.as_str()));
    let gone: Vec<String> = first
        .keys()
        .filter(|k| !end.contains_key(*k))
        .map(|(name, pid)| format!("{name}/{pid}"))
        .collect();
    checks.push(Check {
        name: "every service and driver of the first report is there at the end, same pid",
        ok: !first.is_empty() && last_mem > 0 && gone.is_empty(),
        detail: if gone.is_empty() {
            format!(
                "{} process(es), minute 0 and minute {last_mem}",
                first.len()
            )
        } else {
            format!("gone: {}", gone.join(" "))
        },
    });

    let refused: Vec<&str> = text
        .iter()
        .filter(|l| l.contains(" refused:"))
        .copied()
        .collect();
    let silent: Vec<&str> = refused
        .iter()
        .filter(|l| {
            l.split(" refused:")
                .nth(1)
                .is_none_or(|why| why.trim().is_empty())
        })
        .copied()
        .collect();
    let limits = lines(&s, "shell: limit: ");
    let mut kinds: Vec<String> = refused
        .iter()
        .filter_map(|l| l.split(" refused:").nth(1))
        .map(|why| why.trim().chars().take(60).collect())
        .collect();
    kinds.sort();
    kinds.dedup();
    checks.push(Check {
        name: "every refusal says why (limits reached are listed)",
        ok: silent.is_empty(),
        detail: format!(
            "{} refusal(s), {} without a reason, {} limit notice(s){}; kinds: {}",
            refused.len(),
            silent.len(),
            limits.len(),
            limits
                .first()
                .map(|l| format!(" ({l})"))
                .unwrap_or_default(),
            kinds
                .iter()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join(" | ")
        ),
    });

    let growth: Vec<String> = match run.after {
        [Some((m1, _)), Some((m2, _))] => {
            let (a, b) = (memory(&s, m1), memory(&s, m2));
            let mut g: Vec<(i64, String)> = b
                .iter()
                .filter_map(|(k, &kib)| {
                    let d = kib as i64 - *a.get(k)? as i64;
                    (d != 0).then(|| (d, format!("{}/{} {d:+} KiB", k.0, k.1)))
                })
                .collect();
            g.sort_by_key(|(d, _)| -d.abs());
            g.into_iter().take(6).map(|(_, s)| s).collect()
        }
        _ => Vec::new(),
    };
    let memory_ok = matches!(
        run.after,
        [Some((_, a)), Some((_, b))] if b <= a + SLACK_KIB
    );
    let kib = |m: Option<(u64, u64)>| m.map_or("none".to_string(), |(_, k)| format!("{k} KiB"));
    checks.push(Check {
        name: "memory in use with everything closed: after the second half within 2 MiB of after the first",
        ok: memory_ok,
        detail: format!(
            "before the first burst {}, after half 1 {}, after half 2 {}; per process between the two: {}",
            run.baseline
                .or_else(|| used(&s, 1))
                .map_or("none".to_string(), |k| format!("{k} KiB")),
            kib(run.after[0]),
            kib(run.after[1]),
            if growth.is_empty() {
                "no change".to_string()
            } else {
                growth.join(", ")
            }
        ),
    });

    let lost: Vec<String> = run
        .counts
        .iter()
        .filter(|(seen, sent)| seen != sent)
        .map(|(seen, sent)| format!("{seen} of {sent}"))
        .collect();
    let final_count = number_after(&run.last_settled, ", keys ");
    checks.push(Check {
        name: "no key lost: the shell's count equals the count sent",
        ok: lost.is_empty() && !run.counts.is_empty() && final_count == Some(run.sent),
        detail: format!(
            "sent {}, the shell's last count {:?}, equal at {} known state(s){}",
            run.sent,
            final_count,
            run.counts.len() - lost.len(),
            if lost.is_empty() {
                String::new()
            } else {
                format!("; differing: {}", lost.join(", "))
            }
        ),
    });

    let passed = checks.iter().all(|c| c.ok);
    let title = format!(
        "VROS random use, seed {seed}, {minutes} minute(s) of bursts, 4 CPU(s) ({}); bursts in build/random-bursts.txt",
        accel_label()
    );
    print_report(
        "random-report.txt",
        &session_report(&title, &s, &checks),
        passed,
    );
    Ok(passed)
}
