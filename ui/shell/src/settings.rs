//! Settings (DESIGN.md §6.5; M13 step 4). A setting is a value some
//! `vros` command sets: the theme (`vros theme use`), each output's scale
//! (`vros display N scale`), the master volume (`vros audio volume
//! master`) and whether each service runs (`vros svc on|off`). The shell
//! keeps the last value each command set in one file, [`FILE`], and runs
//! those commands again at start, so a change made anywhere (a key, the
//! Command surface, the settings app, `vros` in a terminal) is logged,
//! replayable and kept the same way.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;
use serde::Deserialize;
use vros_command::{Command, SvcVerb, print_scale};

/// Where settings are kept (from the root of the shell's namespace).
pub const FILE: &str = "/volume/etc/settings.toml";

/// The values set so far (what is not here is the system's default).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Settings {
    pub theme: Option<String>,
    /// Scale (thousandths) by output.
    pub scales: BTreeMap<u32, u32>,
    /// Mode by output: width, height and the refresh rate in mHz when
    /// one was named (M18).
    pub modes: BTreeMap<u32, (u32, u32, Option<u32>)>,
    /// Master volume, percent.
    pub volume: Option<u32>,
    /// Services turned on (true) or off (false) by name.
    pub services: BTreeMap<String, bool>,
    /// Local time's offset from UTC, minutes east (M17).
    pub utc_offset: Option<i32>,
    /// Minutes without a key before the screen locks (0: never).
    pub lock_after: Option<u32>,
    /// The welcome lines were shown and a key followed (M18).
    pub welcomed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileForm {
    theme: Option<String>,
    volume: Option<u32>,
    utc_offset: Option<String>,
    lock_after_minutes: Option<u32>,
    welcomed: Option<bool>,
    #[serde(default)]
    scale: BTreeMap<String, f64>,
    #[serde(default)]
    mode: BTreeMap<String, String>,
    #[serde(default)]
    services: BTreeMap<String, String>,
}

impl Settings {
    /// Reads a settings file; what is wrong names the key.
    pub fn parse(text: &str) -> Result<Self, String> {
        let f: FileForm = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut s = Settings {
            theme: f.theme,
            volume: f.volume,
            welcomed: f.welcomed.unwrap_or(false),
            ..Settings::default()
        };
        if let Some(v) = s.volume
            && v > 100
        {
            return Err(alloc::format!("volume = {v}: expected 0 to 100"));
        }
        if let Some(o) = &f.utc_offset {
            s.utc_offset = Some(vros_command::parse_offset(o).ok_or_else(|| {
                alloc::format!("utc_offset = \"{o}\": expected -12:00 to +14:00")
            })?);
        }
        if let Some(n) = f.lock_after_minutes {
            if n > 1440 {
                return Err(alloc::format!(
                    "lock_after_minutes = {n}: expected 0 (never) to 1440"
                ));
            }
            s.lock_after = Some(n);
        }
        for (output, scale) in f.scale {
            let n: u32 = output
                .parse()
                .map_err(|_| alloc::format!("scale.{output}: expected an output number"))?;
            let milli = (scale * 1000.0 + 0.5) as u32;
            if !(1000..=3000).contains(&milli) || milli % 50 != 0 {
                return Err(alloc::format!(
                    "scale.{output} = {scale}: expected 1 to 3 in steps of 0.05"
                ));
            }
            s.scales.insert(n, milli);
        }
        for (output, mode) in f.mode {
            let n: u32 = output
                .parse()
                .map_err(|_| alloc::format!("mode.{output}: expected an output number"))?;
            // As the command reads it: `1920x1080` or `1920x1080@60`.
            match Command::parse(&alloc::format!("vros display {n} mode {mode}")) {
                Ok(Command::DisplayMode {
                    width,
                    height,
                    refresh_mhz,
                    ..
                }) => s.modes.insert(n, (width, height, refresh_mhz)),
                _ => {
                    return Err(alloc::format!(
                        "mode.{output} = \"{mode}\": expected a mode such as 1920x1080@60"
                    ));
                }
            };
        }
        for (name, state) in f.services {
            let on = match state.as_str() {
                "on" => true,
                "off" => false,
                _ => {
                    return Err(alloc::format!(
                        "services.{name} = \"{state}\": expected \"on\" or \"off\""
                    ));
                }
            };
            s.services.insert(name, on);
        }
        Ok(s)
    }

    /// The file's text (read back by [`Settings::parse`] as the same).
    pub fn to_toml(&self) -> String {
        let mut out = String::from(
            "# Settings, kept by the shell (DESIGN.md §6.5). Each value is what\n\
             # the last `vros` command for it set; the shell runs those commands\n\
             # again at start. `vros settings` lists them.\n",
        );
        if let Some(t) = &self.theme {
            let _ = writeln!(out, "theme = \"{t}\"");
        }
        if let Some(v) = self.volume {
            let _ = writeln!(out, "volume = {v}");
        }
        if let Some(m) = self.utc_offset {
            let _ = writeln!(out, "utc_offset = \"{}\"", vros_command::print_offset(m));
        }
        if let Some(n) = self.lock_after {
            let _ = writeln!(out, "lock_after_minutes = {n}");
        }
        if self.welcomed {
            out.push_str("welcomed = true\n");
        }
        if !self.modes.is_empty() {
            out.push_str("\n[mode]\n");
            for (n, &(width, height, refresh_mhz)) in &self.modes {
                let hz = refresh_mhz
                    .map(|r| alloc::format!("@{}", vros_command::print_scale(r)))
                    .unwrap_or_default();
                let _ = writeln!(out, "{n} = \"{width}x{height}{hz}\"");
            }
        }
        if !self.scales.is_empty() {
            out.push_str("\n[scale]\n");
            for (n, s) in &self.scales {
                let _ = writeln!(out, "{n} = {}", float(*s));
            }
        }
        if !self.services.is_empty() {
            out.push_str("\n[services]\n");
            for (name, on) in &self.services {
                let _ = writeln!(out, "{name} = \"{}\"", if *on { "on" } else { "off" });
            }
        }
        out
    }

    /// Notes what `cmd` (which ran without failing) set; whether that
    /// changed anything.
    pub fn record(&mut self, cmd: &Command) -> bool {
        match cmd {
            Command::ThemeUse(name) => {
                let new = Some(name.clone());
                core::mem::replace(&mut self.theme, new.clone()) != new
            }
            Command::DisplayScale {
                output,
                scale_milli,
            } => self.scales.insert(*output, *scale_milli) != Some(*scale_milli),
            Command::DisplayMode {
                output,
                width,
                height,
                refresh_mhz,
            } => {
                let mode = (*width, *height, *refresh_mhz);
                self.modes.insert(*output, mode) != Some(mode)
            }
            Command::AudioVolume { target, percent } if target == "master" => {
                self.volume.replace(*percent) != Some(*percent)
            }
            Command::ClockOffset(m) => self.utc_offset.replace(*m) != Some(*m),
            Command::LockAfter(n) => self.lock_after.replace(*n) != Some(*n),
            Command::Svc(verb @ (SvcVerb::On | SvcVerb::Off), name) => {
                let on = *verb == SvcVerb::On;
                self.services.insert(name.clone(), on) != Some(on)
            }
            _ => false,
        }
    }

    /// The commands that set these values, in the order they run at
    /// start (services first, then the theme, scales, volume, the clock's
    /// offset and the idle lock).
    pub fn commands(&self) -> Vec<Command> {
        let mut out: Vec<Command> = self
            .services
            .iter()
            .map(|(name, on)| {
                let verb = if *on { SvcVerb::On } else { SvcVerb::Off };
                Command::Svc(verb, name.clone())
            })
            .collect();
        out.extend(self.theme.iter().map(|t| Command::ThemeUse(t.clone())));
        // A display's mode before its scale: the scale lays out for it.
        out.extend(
            self.modes
                .iter()
                .map(
                    |(&output, &(width, height, refresh_mhz))| Command::DisplayMode {
                        output,
                        width,
                        height,
                        refresh_mhz,
                    },
                ),
        );
        out.extend(
            self.scales
                .iter()
                .map(|(&output, &scale_milli)| Command::DisplayScale {
                    output,
                    scale_milli,
                }),
        );
        out.extend(self.volume.map(|percent| Command::AudioVolume {
            target: "master".into(),
            percent,
        }));
        out.extend(self.utc_offset.map(Command::ClockOffset));
        out.extend(self.lock_after.map(Command::LockAfter));
        out
    }
}

/// `1250` as `1.25` (a TOML float: always with a decimal point).
fn float(milli: u32) -> String {
    let s = print_scale(milli);
    if s.contains('.') {
        s
    } else {
        alloc::format!("{s}.0")
    }
}

/// One row of the settings list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// What it is (`theme`, `display 1 scale`, `volume`, `service net`).
    pub name: String,
    /// Its value now.
    pub value: String,
    /// The command line that sets it to that value (edit the value and
    /// run it to change it).
    pub command: String,
    /// The file it is kept in.
    pub file: &'static str,
}

impl Setting {
    pub fn new(name: impl Into<String>, value: impl Into<String>, cmd: &Command) -> Self {
        Setting {
            name: name.into(),
            value: value.into(),
            command: cmd.to_string(),
            file: FILE,
        }
    }

    /// Whether the row matches what was typed after `:` (every word in
    /// its name, value or command).
    pub fn matches(&self, query: &str) -> bool {
        let all = alloc::format!("{} {} {}", self.name, self.value, self.command);
        crate::command::matches(&all, query)
    }
}

/// The rows as `vros settings` answers: one per line, `NAME  VALUE  COMMAND
/// FILE` in columns (the command starts with `vros `, so the line can be
/// read back with [`parse_table`]).
pub fn table(rows: &[Setting]) -> String {
    let w = |f: fn(&Setting) -> usize| rows.iter().map(f).max().unwrap_or(0);
    let (nw, vw, cw) = (
        w(|r| r.name.len()),
        w(|r| r.value.len()),
        w(|r| r.command.len()),
    );
    let mut out = String::new();
    for r in rows {
        let _ = writeln!(
            out,
            "{:nw$}  {:vw$}  {:cw$}  {}",
            r.name, r.value, r.command, r.file
        );
    }
    out.truncate(out.trim_end().len());
    out
}

/// The rows of a [`table`].
pub fn parse_table(text: &str) -> Vec<Setting> {
    text.lines()
        .filter_map(|l| {
            let at = l.find("  vros ")?;
            let (head, rest) = (&l[..at], l[at + 2..].trim_end());
            let (command, file) = rest.rsplit_once(' ')?;
            let (name, value) = head.trim_end().rsplit_once("  ")?;
            Some(Setting {
                name: name.trim_end().into(),
                value: value.trim().into(),
                command: command.trim_end().into(),
                file: if file == FILE { FILE } else { "" },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_recorded_and_the_file_reads_back_the_same() {
        let mut s = Settings::default();
        let set = |line: &str| Command::parse(line).unwrap();
        assert!(s.record(&set("vros theme use paper")));
        assert!(!s.record(&set("vros theme use paper")));
        assert!(s.record(&set("vros display 1 scale 1.25")));
        assert!(s.record(&set("vros display 0 scale 2")));
        assert!(s.record(&set("vros display 0 mode 1920x1080@120")));
        assert!(!s.record(&set("vros display 0 mode 1920x1080@120")));
        assert!(s.record(&set("vros display 1 mode 1280x720")));
        assert!(s.record(&set("vros audio volume master 40%")));
        assert!(!s.record(&set("vros audio volume shell/tone 40%")));
        assert!(s.record(&set("vros svc off net")));
        assert!(!s.record(&set("vros svc log net")));
        assert!(!s.record(&set("vros ps")));
        assert!(s.record(&set("vros clock offset +02:00")));
        assert!(s.record(&set("vros lock after 10")));
        assert!(!s.record(&set("vros lock")));
        assert!(!s.to_toml().contains("welcomed"));
        s.welcomed = true;
        let text = s.to_toml();
        assert!(text.contains("lock_after_minutes = 10\nwelcomed = true\n"));
        assert!(
            text.contains(
                "theme = \"paper\"\nvolume = 40\nutc_offset = \"+02:00\"\nlock_after_minutes = 10\n"
            ),
            "{text}"
        );
        assert!(text.contains("[scale]\n0 = 2.0\n1 = 1.25\n"), "{text}");
        assert!(
            text.contains("[mode]\n0 = \"1920x1080@120\"\n1 = \"1280x720\"\n"),
            "{text}"
        );
        assert!(text.contains("[services]\nnet = \"off\"\n"), "{text}");
        assert_eq!(Settings::parse(&text).unwrap(), s);
        let lines: Vec<String> = s.commands().iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "vros svc off net",
                "vros theme use paper",
                "vros display 0 mode 1920x1080@120",
                "vros display 1 mode 1280x720",
                "vros display 0 scale 2",
                "vros display 1 scale 1.25",
                "vros audio volume master 40%",
                "vros clock offset +02:00",
                "vros lock after 10",
            ]
        );
    }

    #[test]
    fn bad_values_name_the_key() {
        for (text, why) in [
            ("volume = 140", "volume = 140: expected 0 to 100"),
            (
                "utc_offset = \"2\"",
                "utc_offset = \"2\": expected -12:00 to +14:00",
            ),
            (
                "lock_after_minutes = 5000",
                "lock_after_minutes = 5000: expected 0 (never) to 1440",
            ),
            (
                "[scale]\n0 = 1.27",
                "scale.0 = 1.27: expected 1 to 3 in steps of 0.05",
            ),
            (
                "[scale]\nleft = 1.5",
                "scale.left: expected an output number",
            ),
            (
                "[mode]\n0 = \"big\"",
                "mode.0 = \"big\": expected a mode such as 1920x1080@60",
            ),
            (
                "[services]\nnet = \"maybe\"",
                "services.net = \"maybe\": expected \"on\" or \"off\"",
            ),
        ] {
            assert_eq!(Settings::parse(text).unwrap_err(), why);
        }
        assert!(Settings::parse("colour = 1").is_err());
        assert_eq!(Settings::parse("").unwrap(), Settings::default());
    }

    #[test]
    fn the_table_reads_back() {
        let rows = [
            Setting::new("theme", "graphite", &Command::ThemeUse("graphite".into())),
            Setting::new(
                "display 1 scale",
                "1.5",
                &Command::DisplayScale {
                    output: 1,
                    scale_milli: 1500,
                },
            ),
            Setting::new(
                "service net",
                "on",
                &Command::Svc(SvcVerb::On, "net".into()),
            ),
        ];
        let text = table(&rows);
        assert!(
            text.starts_with(
                "theme            graphite  vros theme use graphite   /volume/etc/settings.toml\n"
            ),
            "{text}"
        );
        assert_eq!(parse_table(&text), rows);
        assert!(rows[1].matches("display scale"));
        assert!(rows[0].matches("graph"));
        assert!(!rows[0].matches("scale"));
    }
}
