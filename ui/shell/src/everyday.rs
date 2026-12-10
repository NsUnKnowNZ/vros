//! Everyday basics (docs/plans/M17.md): what the shell does with the
//! clock, notifications and the lock. The state and drawing of each are
//! in [`crate::clock`], [`crate::notes`] and [`crate::lock`]; this is the
//! part of [`Shell`] that owns their surfaces, keys and commands.
//!
//! Nothing here runs while idle: a notification's card sets one deadline
//! for its end, the locked screen one a minute for its clock, and the
//! idle lock one after the last key.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use vros_ui::platform::{Key, Placement, Platform, SurfaceId};
use vros_ui::{Rect, Scale};

use crate::clock::Civil;
use crate::lock::{self, Ask, Lock, Stage, Tries};
use crate::model::WinId;
use crate::notes::{self, Note, Notes};
use crate::{Answer, Command, Fail, Host, Panel, Shell, lens, usage};

/// Stacking: a notification over windows and the Lens, the lock card
/// over everything but the pointer.
const Z_NOTE: i32 = 1800;
const Z_LOCK: i32 = 2500;
/// Unread notifications the Lens lists.
const LENS_NOTES: usize = 5;

/// What the shell keeps for the clock, notifications and the lock.
#[derive(Default)]
pub(crate) struct Everyday {
    /// The wall clock (seconds since 1970, UTC) at a monotonic time.
    wall: Option<(i64, u64)>,
    /// Local time's offset from UTC, minutes east.
    utc_offset: i32,
    notes: Notes,
    /// The notification card while it shows, and when it goes.
    card: Option<(SurfaceId, u64)>,
    /// The unread notifications the open Lens lists.
    pub(crate) lens_notes: Vec<String>,
    /// The lock while the screen is locked, and its card on each output
    /// (where it is in the plane).
    pub(crate) lock: Option<Lock>,
    lock_cards: Vec<(SurfaceId, Rect, f32)>,
    tries: Tries,
    /// A password is set (as the host last said).
    has_password: bool,
    /// Minutes without a key before the screen locks (0: never).
    lock_after: u32,
    /// When the last key or pointer event came.
    last_input: u64,
}

impl Shell<'_> {
    /// The wall clock is `secs` (seconds since 1970, UTC) at monotonic
    /// time `now`; `None` when the machine does not know the time.
    pub fn set_wall(&mut self, secs: Option<i64>, now: u64) {
        self.ev.wall = secs.map(|s| (s, now));
    }

    fn wall_secs(&self, now: u64) -> Option<i64> {
        self.ev
            .wall
            .map(|(s, at)| s + (now.saturating_sub(at) / 1_000_000_000) as i64)
    }

    /// Local time at monotonic `now`.
    pub(crate) fn civil(&self, now: u64) -> Option<Civil> {
        self.wall_secs(now)
            .map(|s| Civil::new(s, self.ev.utc_offset))
    }

    /// A key or the pointer came at `now` (the idle lock counts from it).
    pub(crate) fn input_at(&mut self, now: u64) {
        self.ev.last_input = now;
    }

    // ---- Notifications ----

    /// Shows a notification from `from` (a command, the store); false
    /// when it was dropped (empty, or the source's second within a
    /// second).
    pub fn notify(&mut self, p: &mut dyn Platform, from: &str, text: &str) -> bool {
        let now = p.now_ns();
        let wall = self.wall_secs(now);
        let Some(note) = self.ev.notes.add(from, text, now, wall).cloned() else {
            return false;
        };
        if self.ev.notes.unread() == 1 {
            self.draw_rails(p);
        }
        // A locked screen shows no text of anything; the rail's mark and
        // the Lens have it after.
        if self.ev.lock.is_none() {
            self.show_card(p, &note, now);
        }
        true
    }

    /// Window `win`'s app sent a notification (`appproto::NOTIFY`).
    pub fn notify_from(&mut self, p: &mut dyn Platform, win: WinId, text: &str) -> bool {
        let from = lens::target(&self.model, win).map_or(String::from("app"), |t| format!("{t}"));
        self.notify(p, &from, text)
    }

    /// Unread notifications (the rail's mark shows while there are any).
    pub fn unread(&self) -> usize {
        self.ev.notes.unread()
    }

    pub(crate) fn ev_unread(&self) -> bool {
        self.ev.notes.unread() > 0
    }

    /// The card showing now, if one is.
    pub fn note_shown(&self) -> bool {
        self.ev.card.is_some()
    }

    fn card_rect(&self) -> Rect {
        let o = self.output;
        let s = Scale(o.scale);
        let margin = s.px(self.tokens.space[5]);
        let w = s.px(notes::CARD_W).min(o.width as i32 - 2 * margin).max(1);
        Rect::new(
            self.origin.0 + o.width as i32 - margin - w,
            self.origin.1 + margin,
            w,
            notes::card_height(&self.tokens, o.scale),
        )
    }

    fn show_card(&mut self, p: &mut dyn Platform, note: &Note, now: u64) {
        let r = self.card_rect();
        let id = match self.ev.card {
            Some((id, _)) => id,
            None => match p.create_surface(r.w as u32, r.h as u32, false) {
                Ok(id) => id,
                Err(_) => return,
            },
        };
        let scale = self.output.scale;
        let hue = self.model.task().hue;
        let (t, fonts, raster) = (&self.tokens, &self.fonts, &mut self.raster);
        let _ = p.draw(id, &[Rect::new(0, 0, r.w, r.h)], &mut |c| {
            notes::draw_card(c, t, scale, fonts, raster, hue, note)
        });
        let _ = p.place(
            id,
            Placement {
                x: r.x,
                y: r.y,
                opacity: 255,
                z: Z_NOTE,
            },
        );
        self.ev.card = Some((id, now + notes::SHOW_NS));
        self.unsettled = true;
    }

    pub(crate) fn hide_card(&mut self, p: &mut dyn Platform) {
        if let Some((id, _)) = self.ev.card.take() {
            let _ = p.destroy_surface(id);
            self.unsettled = true;
        }
    }

    fn note_line(&self, n: &Note) -> String {
        match n.at {
            Some(at) => format!(
                "{}  {}  {}",
                Civil::new(at, self.ev.utc_offset).time(),
                n.from,
                n.text
            ),
            None => format!("{}  {}", n.from, n.text),
        }
    }

    /// The Lens opens: it lists the unread notifications, which are read
    /// from then on (the rail's mark goes).
    pub(crate) fn lens_opened(&mut self, p: &mut dyn Platform) {
        let unread = self.ev.notes.unread();
        let lines: Vec<String> = self
            .ev
            .notes
            .kept()
            .take(unread.min(LENS_NOTES))
            .map(|n| self.note_line(n))
            .collect();
        self.ev.lens_notes = lines;
        if unread > 0 {
            self.ev.notes.read();
            self.draw_rails(p);
        }
    }

    // ---- The lock ----

    /// Whether the screen is locked.
    pub fn locked(&self) -> bool {
        self.ev.lock.is_some()
    }

    /// While locked: how many characters are typed and how many wrong
    /// passwords were given in a row.
    pub fn lock_state(&self) -> Option<(usize, u32)> {
        self.ev
            .lock
            .as_ref()
            .map(|l| (l.entry.chars().count(), self.ev.tries.wrong))
    }

    /// While `vros password` asks: what for, and how many characters are
    /// typed.
    pub fn asking(&self) -> Option<(&'static str, usize)> {
        match &self.panel {
            Panel::Password(a) => Some((a.prompt(), a.entry.chars().count())),
            _ => None,
        }
    }

    /// Asks the host whether a password is set and, if one is, locks:
    /// the host calls this at start (and again once the volume holding
    /// the password is there), so a machine with a password shows the
    /// lock before any window.
    pub fn start_locked(&mut self, p: &mut dyn Platform, host: &mut dyn Host) {
        self.ev.has_password = host.has_password();
        if self.ev.has_password && self.ev.lock.is_none() {
            self.lock_now(p, host);
        }
    }

    /// Whether the idle lock is due at `now` (the host then runs `vros
    /// lock`, so the lock is logged like any command).
    pub fn idle_lock_due(&self, now: u64) -> bool {
        self.idle_lock_at().is_some_and(|at| now >= at)
    }

    fn idle_lock_at(&self) -> Option<u64> {
        (self.ev.lock.is_none() && self.ev.has_password && self.ev.lock_after > 0)
            .then(|| self.ev.last_input + u64::from(self.ev.lock_after) * 60_000_000_000)
    }

    fn lock_now(&mut self, p: &mut dyn Platform, host: &mut dyn Host) {
        // Nothing of the session stays on the screen.
        self.query.clear();
        self.answer = None;
        self.set_panel(p, Panel::Closed);
        let _ = self.draw_panel(p);
        self.close_lens(p);
        self.close_drawer(p);
        self.hide_card(p);
        self.kept.clear();
        self.super_down = None;
        self.last_key = None;
        self.ev.lock = Some(Lock::default());
        self.make_lock_cards(p);
        self.arrange(p, host, false);
        self.unsettled = true;
    }

    fn unlock(&mut self, p: &mut dyn Platform, host: &mut dyn Host) {
        self.ev.lock = None;
        self.ev.tries = Tries::default();
        self.ev.last_input = p.now_ns();
        for (id, ..) in core::mem::take(&mut self.ev.lock_cards) {
            let _ = p.destroy_surface(id);
        }
        self.arrange(p, host, false);
        self.unsettled = true;
    }

    /// The lock's card on every output (made again when outputs change).
    pub(crate) fn make_lock_cards(&mut self, p: &mut dyn Platform) {
        for (id, ..) in core::mem::take(&mut self.ev.lock_cards) {
            let _ = p.destroy_surface(id);
        }
        if self.ev.lock.is_none() {
            return;
        }
        for s in &self.screens {
            let o = s.at.output;
            let sc = Scale(o.scale);
            let w = sc.px(lock::CARD_W).min(o.width as i32).max(1);
            let h = lock::card_height(&self.tokens, o.scale).min(o.height as i32);
            let r = Rect::new(
                s.at.x + (o.width as i32 - w) / 2,
                s.at.y + (o.height as i32 - h) / 2,
                w,
                h,
            );
            if let Ok(id) = p.create_surface(w as u32, h as u32, false) {
                self.ev.lock_cards.push((id, r, o.scale));
            }
        }
        self.draw_lock(p);
        for &(id, r, _) in &self.ev.lock_cards {
            let _ = p.place(
                id,
                Placement {
                    x: r.x,
                    y: r.y,
                    opacity: 255,
                    z: Z_LOCK,
                },
            );
        }
    }

    pub(crate) fn draw_lock(&mut self, p: &mut dyn Platform) {
        let now = p.now_ns();
        let civil = self.civil(now);
        let secs = self.wall_secs(now);
        let Some(l) = self.ev.lock.as_mut() else {
            return;
        };
        // The clock on the card changes at the next whole minute.
        l.next_minute = secs.map(|s| now + (60 - s.rem_euclid(60)) as u64 * 1_000_000_000);
        let (time, date) = match civil {
            Some(c) => (c.time(), c.date()),
            None => (String::from("Locked"), String::new()),
        };
        let typed = l.entry.chars().count();
        let said = l.said.clone();
        let hue = self.model.task().hue;
        let (t, fonts, raster) = (&self.tokens, &self.fonts, &mut self.raster);
        for &(id, r, scale) in &self.ev.lock_cards {
            let _ = p.draw(id, &[Rect::new(0, 0, r.w, r.h)], &mut |c| {
                lock::draw(c, t, scale, fonts, raster, hue, &time, &date, typed, &said)
            });
        }
    }

    /// The parts of the lock cards that change by themselves (the clock).
    pub(crate) fn lock_live(&self) -> Vec<Rect> {
        self.ev
            .lock_cards
            .iter()
            .map(|&(_, r, scale)| {
                let c = lock::clock_rect(&self.tokens, scale, r.w);
                Rect::new(r.x + c.x, r.y + c.y, c.w, c.h)
            })
            .collect()
    }

    /// A key while the screen is locked: it goes to the password line and
    /// nowhere else.
    pub(crate) fn lock_key(&mut self, p: &mut dyn Platform, host: &mut dyn Host, k: Key) {
        if !k.pressed {
            return;
        }
        let now = p.now_ns();
        let wait = self.ev.tries.wait(now);
        let Some(l) = self.ev.lock.as_mut() else {
            return;
        };
        match k.usage {
            usage::ENTER if k.repeat || l.entry.is_empty() => return,
            usage::ENTER if wait > 0 => {
                l.said = format!("next try in {wait} s");
            }
            usage::ENTER => {
                let entry = core::mem::take(&mut l.entry);
                if host.check_password(&entry) {
                    self.unlock(p, host);
                    return;
                }
                // The check itself takes a moment: the wait counts from
                // its end.
                let wait = self.ev.tries.wrong(p.now_ns());
                if let Some(l) = self.ev.lock.as_mut() {
                    l.said = lock::wrong_text(wait);
                }
            }
            usage::BACKSPACE => {
                l.entry.pop();
            }
            usage::ESCAPE => l.entry.clear(),
            _ => match k.ch {
                Some(ch) if !ch.is_control() && l.entry.chars().count() < lock::ENTRY_MAX => {
                    l.entry.push(ch);
                }
                _ => return,
            },
        }
        self.draw_lock(p);
        self.unsettled = true;
    }

    /// A key while `vros password` asks in the Command surface.
    pub(crate) fn password_key(&mut self, p: &mut dyn Platform, host: &mut dyn Host, k: Key) {
        let now = p.now_ns();
        let wait = self.ev.tries.wait(now);
        let Panel::Password(a) = &mut self.panel else {
            return;
        };
        match k.usage {
            usage::ESCAPE => {
                self.set_panel(p, Panel::Closed);
                return;
            }
            usage::BACKSPACE => {
                a.entry.pop();
            }
            usage::ENTER if k.repeat || a.entry.is_empty() => return,
            usage::ENTER => {
                let entry = core::mem::take(&mut a.entry);
                let done = match a.stage {
                    Stage::Current if wait > 0 => {
                        a.said = format!("next try in {wait} s");
                        None
                    }
                    Stage::Current => {
                        if host.check_password(&entry) {
                            self.ev.tries = Tries::default();
                            if a.off {
                                Some(match host.set_password(None) {
                                    Ok(()) => {
                                        self.ev.has_password = false;
                                        String::from(
                                            "the password is off: the screen no longer locks",
                                        )
                                    }
                                    Err(why) => format!("the password stays: {why}"),
                                })
                            } else {
                                a.stage = Stage::New;
                                a.said.clear();
                                None
                            }
                        } else {
                            let wait = self.ev.tries.wrong(p.now_ns());
                            a.said = lock::wrong_text(wait);
                            None
                        }
                    }
                    Stage::New if entry.chars().count() < lock::PASSWORD_MIN => {
                        a.said = format!("too short: at least {} characters", lock::PASSWORD_MIN);
                        None
                    }
                    Stage::New => {
                        a.first = entry;
                        a.stage = Stage::Again;
                        a.said.clear();
                        None
                    }
                    Stage::Again if entry != a.first => {
                        a.first.clear();
                        a.stage = Stage::New;
                        a.said = String::from("the two differ: type the new password again");
                        None
                    }
                    Stage::Again => Some(match host.set_password(Some(&entry)) {
                        Ok(()) => {
                            self.ev.has_password = true;
                            String::from("the password is set: Super+Escape locks the screen")
                        }
                        Err(why) => format!("the password was not kept: {why}"),
                    }),
                };
                if let Some(text) = done {
                    // Back to the Command surface, which says how it went.
                    self.panel = Panel::Command;
                    self.query.clear();
                    self.selected = 0;
                    self.answer = Some(alloc::vec![text]);
                }
            }
            _ => match k.ch {
                Some(ch) if !ch.is_control() && a.entry.chars().count() < lock::ENTRY_MAX => {
                    a.entry.push(ch);
                }
                _ => return,
            },
        }
        let _ = self.draw_panel(p);
        self.unsettled = true;
    }

    // ---- Deadlines ----

    /// When the card goes, the locked clock changes or the idle lock is
    /// due, whichever is first.
    pub(crate) fn everyday_deadline(&self) -> Option<u64> {
        let card = self.ev.card.map(|(_, until)| until);
        let minute = self.ev.lock.as_ref().and_then(|l| l.next_minute);
        [card, minute, self.idle_lock_at()]
            .into_iter()
            .flatten()
            .min()
    }

    pub(crate) fn everyday_tick(&mut self, p: &mut dyn Platform, now: u64) {
        if self.ev.card.is_some_and(|(_, until)| now >= until) {
            self.hide_card(p);
        }
        if self
            .ev
            .lock
            .as_ref()
            .and_then(|l| l.next_minute)
            .is_some_and(|at| now >= at)
        {
            self.draw_lock(p);
        }
    }

    /// Outputs changed: the card goes (its place may have), lock cards
    /// are made for the outputs there are now.
    pub(crate) fn everyday_outputs(&mut self, p: &mut dyn Platform) {
        self.hide_card(p);
        if self.ev.lock.is_some() {
            self.make_lock_cards(p);
        }
    }

    // ---- Commands ----

    /// Carries out the commands of M17; `None` for any other.
    pub(crate) fn everyday_command(
        &mut self,
        p: &mut dyn Platform,
        host: &mut dyn Host,
        cmd: &Command,
    ) -> Option<Answer> {
        let offset = |m: i32| vros_command::print_offset(m);
        Some(match cmd {
            Command::Clock => match self.civil(p.now_ns()) {
                Some(c) => Ok(format!(
                    "{}  {} {}  UTC{}",
                    c.time(),
                    c.date(),
                    c.year,
                    offset(self.ev.utc_offset)
                )),
                None => Err((
                    Fail::Failed,
                    String::from("the firmware gave no time: the clock is not known"),
                )),
            },
            Command::ClockOffset(m) => {
                self.ev.utc_offset = *m;
                if self.lens.is_some() {
                    self.draw_lens(p);
                }
                self.draw_lock(p);
                Ok(match self.civil(p.now_ns()) {
                    Some(c) => format!("local time is UTC{}: {}", offset(*m), c.line()),
                    None => format!("local time is UTC{}", offset(*m)),
                })
            }
            Command::Notify(text) => {
                if self.notify(p, "vros notify", text) {
                    Ok(String::new())
                } else {
                    Err((
                        Fail::Failed,
                        String::from("not shown: one notification a second"),
                    ))
                }
            }
            Command::Notifications => {
                let lines: Vec<String> = self.ev.notes.kept().map(|n| self.note_line(n)).collect();
                Ok(if lines.is_empty() {
                    String::from("no notifications")
                } else {
                    lines.join("\n")
                })
            }
            Command::Lock => {
                if self.ev.lock.is_some() {
                    return Some(Ok(String::from("locked")));
                }
                self.ev.has_password = host.has_password();
                if !self.ev.has_password {
                    return Some(Err((
                        Fail::Failed,
                        String::from("no password is set: vros password sets one"),
                    )));
                }
                self.lock_now(p, host);
                Ok(String::from("locked"))
            }
            Command::LockAfter(n) => {
                self.ev.lock_after = *n;
                self.ev.last_input = p.now_ns();
                Ok(match (*n, self.ev.has_password) {
                    (0, _) => String::from("the screen does not lock by itself"),
                    (n, true) => format!("locks after {n} minute(s) without a key"),
                    (n, false) => format!(
                        "locks after {n} minute(s) without a key, once a password is set (vros password)"
                    ),
                })
            }
            Command::Password { off } => {
                if self.ev.lock.is_some() {
                    return Some(Err((Fail::Denied, String::from("the screen is locked"))));
                }
                self.ev.has_password = host.has_password();
                if *off && !self.ev.has_password {
                    return Some(Err((Fail::NotFound, String::from("no password is set"))));
                }
                let ask = Ask::new(*off, self.ev.has_password);
                self.answer = None;
                self.set_panel(p, Panel::Password(ask));
                Ok(String::from("asked in the Command surface"))
            }
            // The store finished a change: say so wherever the user is.
            Command::Approve => {
                self.working(p);
                let answer = host.system(cmd, &self.model);
                if let Ok(text) = &answer {
                    let first = text.lines().next().unwrap_or("");
                    self.notify(p, "store", first);
                }
                answer
            }
            _ => return None,
        })
    }

    /// The settings of M17 with their values now.
    pub(crate) fn everyday_settings(&self) -> Vec<crate::settings::Setting> {
        use crate::settings::Setting;
        alloc::vec![
            Setting::new(
                "clock offset",
                vros_command::print_offset(self.ev.utc_offset),
                &Command::ClockOffset(self.ev.utc_offset),
            ),
            Setting::new(
                "lock after",
                match self.ev.lock_after {
                    0 => String::from("never"),
                    n => format!("{n} min"),
                },
                &Command::LockAfter(self.ev.lock_after),
            ),
        ]
    }
}
