//! Settings (DESIGN.md §6.5; M13 step 4). A setting is a value some
//! `vros` command sets: the theme (`vros theme use`), each output's scale
//! (`vros display N scale`), the master volume (`vros audio volume
//! master`), whether each service runs (`vros svc on|off`) and the
//! keyboard layout (`vros keymap use`, `vros keymap cycle`; M17). The shell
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
    /// Master volume, percent.
    pub volume: Option<u32>,
    /// Services turned on (true) or off (false) by name.
    pub services: BTreeMap<String, bool>,
    /// The keyboard layout in use (M17).
    pub keymap: Option<String>,
    /// The layouts `Super+Shift+Space` goes through.
    pub keymaps: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileForm {
    theme: Option<String>,
    volume: Option<u32>,
    keymap: Option<String>,
    keymaps: Option<Vec<String>>,
    #[serde(default)]
    scale: BTreeMap<String, f64>,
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
            ..Settings::default()
        };
        // Through the command's parser, so a bad name fails here.
        if let Some(k) = f.keymap {
            match Command::parse(&alloc::format!("vros keymap use {k}")) {
                Ok(_) => s.keymap = Some(k),
                Err(_) => return Err(alloc::format!("keymap = \"{k}\": expected a keymap name")),
            }
        }
        if let Some(list) = f.keymaps {
            match Command::parse(&alloc::format!("vros keymap cycle {}", list.join(" "))) {
                Ok(Command::KeymapCycle(names)) if names.len() == list.len() => {
                    s.keymaps = Some(names)
                }
                _ => return Err(String::from("keymaps: expected a list of keymap names")),
            }
        }
        if let Some(v) = s.volume
            && v > 100
        {
            return Err(alloc::format!("volume = {v}: expected 0 to 100"));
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
        if let Some(k) = &self.keymap {
            let _ = writeln!(out, "keymap = \"{k}\"");
        }
        if let Some(list) = &self.keymaps {
            let names: Vec<String> = list.iter().map(|n| alloc::format!("\"{n}\"")).collect();
            let _ = writeln!(out, "keymaps = [{}]", names.join(", "));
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
            Command::AudioVolume { target, percent } if target == "master" => {
                self.volume.replace(*percent) != Some(*percent)
            }
            Command::KeymapUse(name) => {
                let new = Some(name.clone());
                core::mem::replace(&mut self.keymap, new.clone()) != new
            }
            Command::KeymapCycle(names) => {
                let new = Some(names.clone());
                core::mem::replace(&mut self.keymaps, new.clone()) != new
            }
            Command::Svc(verb @ (SvcVerb::On | SvcVerb::Off), name) => {
                let on = *verb == SvcVerb::On;
                self.services.insert(name.clone(), on) != Some(on)
            }
            _ => false,
        }
    }

    /// The commands that set these values, in the order they run at
    /// start (services first, then the theme, scales and volume).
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
        out.extend(self.keymaps.iter().map(|l| Command::KeymapCycle(l.clone())));
        out.extend(self.keymap.iter().map(|k| Command::KeymapUse(k.clone())));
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
        assert!(s.record(&set("vros audio volume master 40%")));
        assert!(!s.record(&set("vros audio volume shell/tone 40%")));
        assert!(s.record(&set("vros svc off net")));
        assert!(!s.record(&set("vros svc log net")));
        assert!(!s.record(&set("vros ps")));
        assert!(s.record(&set("vros keymap cycle us ru")));
        assert!(s.record(&set("vros keymap use ru")));
        assert!(!s.record(&set("vros keymap")));
        let text = s.to_toml();
        assert!(
            text.contains(
                "theme = \"paper\"\nvolume = 40\nkeymap = \"ru\"\nkeymaps = [\"us\", \"ru\"]\n"
            ),
            "{text}"
        );
        assert!(text.contains("[scale]\n0 = 2.0\n1 = 1.25\n"), "{text}");
        assert!(text.contains("[services]\nnet = \"off\"\n"), "{text}");
        assert_eq!(Settings::parse(&text).unwrap(), s);
        let lines: Vec<String> = s.commands().iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "vros svc off net",
                "vros theme use paper",
                "vros display 0 scale 2",
                "vros display 1 scale 1.25",
                "vros audio volume master 40%",
                "vros keymap cycle us ru",
                "vros keymap use ru",
            ]
        );
    }

    #[test]
    fn bad_values_name_the_key() {
        for (text, why) in [
            ("volume = 140", "volume = 140: expected 0 to 100"),
            (
                "[scale]\n0 = 1.27",
                "scale.0 = 1.27: expected 1 to 3 in steps of 0.05",
            ),
            (
                "[scale]\nleft = 1.5",
                "scale.left: expected an output number",
            ),
            (
                "[services]\nnet = \"maybe\"",
                "services.net = \"maybe\": expected \"on\" or \"off\"",
            ),
        ] {
            assert_eq!(Settings::parse(text).unwrap_err(), why);
        }
        assert!(Settings::parse("colour = 1").is_err());
        assert!(Settings::parse("keymap = \"RU\"").is_err());
        assert!(Settings::parse("keymaps = []").is_err());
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
