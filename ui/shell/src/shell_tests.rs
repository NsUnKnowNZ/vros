//! The shell's keys, tasks and windows on a recording platform.

use super::*;
use alloc::vec;

const SANS_TTF: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexSans-Variable.ttf");
const MONO_TTF: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.ttf");

/// Draws into real buffers and records placements.
struct Fake {
    surfaces: Vec<(u32, u32, Vec<u32>)>,
    placed: BTreeMap<u32, Placement>,
    moves: Vec<(u32, i32, i32)>,
    now: u64,
    /// The modes the one output offers, and the one set.
    modes: Vec<Mode>,
    mode: Option<Mode>,
}

impl Platform for Fake {
    fn output(&self) -> Output {
        let m = self.mode.unwrap_or(Mode {
            width: 1280,
            height: 800,
            refresh_mhz: 60_000,
        });
        Output {
            width: m.width,
            height: m.height,
            scale: 1.0,
            refresh_mhz: m.refresh_mhz,
        }
    }
    fn modes(&self, index: u32) -> Vec<Mode> {
        if index == 0 {
            self.modes.clone()
        } else {
            Vec::new()
        }
    }
    fn configure(&mut self, _: u32, mode: Mode, _: u32) -> Result<(), Error> {
        if mode.width != 0 {
            self.mode = Some(mode);
        }
        Ok(())
    }
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn create_surface(&mut self, w: u32, h: u32, _: bool) -> Result<SurfaceId, Error> {
        self.surfaces.push((w, h, vec![0; (w * h) as usize]));
        Ok(SurfaceId(self.surfaces.len() as u32))
    }
    fn draw(
        &mut self,
        s: SurfaceId,
        _: &[Rect],
        draw: &mut dyn FnMut(&mut Canvas<'_>),
    ) -> Result<(), Error> {
        let (w, h, px) = self
            .surfaces
            .get_mut(s.0 as usize - 1)
            .ok_or(Error::Invalid)?;
        let mut c = Canvas::new(px, *w, *h, *w as usize).ok_or(Error::Invalid)?;
        draw(&mut c);
        Ok(())
    }
    fn destroy_surface(&mut self, s: SurfaceId) -> Result<(), Error> {
        self.placed.remove(&s.0);
        Ok(())
    }
    fn place(&mut self, s: SurfaceId, p: Placement) -> Result<(), Error> {
        self.placed.insert(s.0, p);
        Ok(())
    }
    fn move_to(&mut self, s: SurfaceId, x: i32, y: i32, _: u32, _: [f32; 4]) -> Result<(), Error> {
        self.moves.push((s.0, x, y));
        let p = self.placed.get_mut(&s.0).ok_or(Error::Invalid)?;
        p.x = x;
        p.y = y;
        Ok(())
    }
    fn request_frame(&mut self) {}
    fn next_event(&mut self, _: Option<u64>) -> Option<Event> {
        None
    }
}

#[derive(Default)]
struct Apps {
    launched: Vec<(String, usize, WinId)>,
    keys: Vec<(WinId, u16)>,
    pointers: Vec<(WinId, PointerAt)>,
    closed: Vec<WinId>,
    arranged: BTreeMap<WinId, Arrange>,
    ran: Vec<String>,
    /// Commands that reached the host.
    system: Vec<String>,
    /// Settings files kept.
    saved: Vec<String>,
    /// The password kept (M17), and how often one was checked.
    password: Option<String>,
    checked: u32,
    /// Commands may fail (tests of refusals).
    may_fail: bool,
    /// The home folder's entries, and how often it was listed.
    home: Vec<command::Entry>,
    listed: u32,
}

impl Host for Apps {
    fn launch(&mut self, app: &App, task: usize, win: WinId, _: &[String]) -> bool {
        self.launched.push((app.name.clone(), task, win));
        true
    }
    fn key(&mut self, win: WinId, key: &Key) {
        if key.pressed {
            self.keys.push((win, key.usage));
        }
    }
    fn pointer(&mut self, win: WinId, at: &PointerAt) {
        self.pointers.push((win, *at));
    }
    fn close(&mut self, win: WinId) {
        self.closed.push(win);
    }
    fn arrange(&mut self, win: WinId, a: Arrange) {
        self.arranged.insert(win, a);
    }
    fn system(&mut self, cmd: &Command, _: &Model) -> Answer {
        self.system.push(alloc::format!("{cmd}"));
        Ok("done".into())
    }
    fn ran(&mut self, line: &str, failed: Option<&str>) {
        assert!(failed.is_none() || self.may_fail, "{line}: {failed:?}");
        self.ran.push(line.into());
    }
    fn has_password(&mut self) -> bool {
        self.password.is_some()
    }
    fn check_password(&mut self, entry: &str) -> bool {
        self.checked += 1;
        self.password.as_deref() == Some(entry)
    }
    fn set_password(&mut self, new: Option<&str>) -> Result<(), String> {
        self.password = new.map(String::from);
        Ok(())
    }
    fn services(&mut self) -> Vec<Service> {
        let off = self
            .system
            .iter()
            .rev()
            .find(|l| l.starts_with("vros svc o"));
        let state = if off.is_some_and(|l| l.contains(" off ")) {
            "off"
        } else {
            "running"
        };
        vec![Service {
            name: "net".into(),
            state: state.into(),
            detail: String::new(),
        }]
    }
    fn save_settings(&mut self, text: &str) {
        self.saved.push(text.into());
    }
    fn list_dir(&mut self, path: &str) -> Vec<command::Entry> {
        self.listed += 1;
        if path == "/volume/home/" {
            self.home.clone()
        } else {
            Vec::new()
        }
    }
}

fn key(usage: u16, modifiers: u8, ch: Option<char>, pressed: bool) -> Event {
    Event::Key(Key {
        usage,
        pressed,
        repeat: false,
        modifiers,
        ch,
        time_ns: 0,
    })
}

/// Presses and releases a key (with `Super` held around it if asked).
fn tap(s: &mut Shell<'_>, p: &mut Fake, h: &mut Apps, usage: u16, mods: u8, ch: Option<char>) {
    if mods & modifier::SUPER != 0 {
        s.handle(p, h, key(usage::LEFT_SUPER, modifier::SUPER, None, true));
    }
    s.handle(p, h, key(usage, mods, ch, true));
    s.handle(p, h, key(usage, mods, ch, false));
    if mods & modifier::SUPER != 0 {
        s.handle(
            p,
            h,
            key(usage::LEFT_SUPER, mods & !modifier::SUPER, None, false),
        );
    }
}

fn type_text(s: &mut Shell<'_>, p: &mut Fake, h: &mut Apps, text: &str) {
    for c in text.chars() {
        tap(s, p, h, usage::A + (c as u8 - b'a') as u16, 0, Some(c));
    }
}

fn start(p: &mut Fake) -> Shell<'static> {
    let apps = command::parse_apps(
        "[[app]]\nname = \"term\"\ndescription = \"Terminal\"\nimage = \"bin/term\"\n",
    )
    .unwrap();
    let fonts = Fonts {
        sans: Font::new(SANS_TTF).unwrap(),
        mono: Font::new(MONO_TTF).unwrap(),
    };
    Shell::start(p, Tokens::base(), fonts, apps, false).unwrap()
}

fn fake() -> Fake {
    Fake {
        surfaces: Vec::new(),
        placed: BTreeMap::new(),
        moves: Vec::new(),
        now: 0,
        modes: Vec::new(),
        mode: None,
    }
}

#[test]
fn command_starts_an_app_in_the_current_task_then_it_moves_to_task_2() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    assert!(!s.command_open());
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    assert!(s.command_open());
    type_text(&mut s, &mut p, &mut h, "term");
    assert_eq!(s.results(), [Item::App(0)]);
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert!(!s.command_open());
    let win = WinId(1);
    assert_eq!(h.launched, [("term".into(), 0, win)]);
    let a = h.arranged[&win];
    assert!(a.shown);
    assert_eq!(a.hue, 0);
    // The whole work area: rail 4 + gap 8 on the left, gap 8 elsewhere,
    // title strip 28, hairline 1 and the 6 px corner at the bottom.
    assert_eq!(a.content, Rect::new(13, 36, 1258, 784 - 28 - 6));
    // Keys go to the window; Super combinations do not.
    type_text(&mut s, &mut p, &mut h, "ps");
    assert_eq!(h.keys, [(win, 0x13), (win, 0x16)]);
    tap(&mut s, &mut p, &mut h, usage::N, modifier::SUPER, None);
    assert_eq!(s.model().tasks.len(), 2);
    assert_eq!(s.model().current, 1);
    assert!(
        !h.arranged[&win].shown,
        "task 1's window is hidden in task 2"
    );
    // Back to task 1, then move the window to task 2 (Super+Shift+2).
    tap(&mut s, &mut p, &mut h, usage::ONE, modifier::SUPER, None);
    assert!(h.arranged[&win].shown);
    tap(
        &mut s,
        &mut p,
        &mut h,
        usage::ONE + 1,
        modifier::SUPER | modifier::SHIFT,
        None,
    );
    assert_eq!(s.model().find(win), Some((1, 0)));
    assert_eq!(s.model().current, 0, "moving a window does not switch");
    assert!(!h.arranged[&win].shown);
    assert_eq!(h.arranged[&win].hue, 1);
    assert_eq!(h.keys.len(), 2);
}

#[test]
fn swaps_glide_and_the_switcher_goes_back() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    for _ in 0..2 {
        tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
        type_text(&mut s, &mut p, &mut h, "term");
        tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    }
    let (a, b) = (WinId(1), WinId(2));
    assert_eq!(s.model().focused(), Some(b));
    let left = h.arranged[&a].content;
    // Super+Shift+H: b and a change places, by the clock.
    tap(
        &mut s,
        &mut p,
        &mut h,
        usage::H,
        modifier::SUPER | modifier::SHIFT,
        None,
    );
    assert_eq!(p.moves.len(), 2, "both frames glide");
    assert_eq!(h.arranged[&b].content, left);
    assert!(h.arranged[&b].animate.is_some());
    assert!(!s.tick(&mut p, 1), "not settled while moving");
    assert!(s.tick(&mut p, 200_000_000));
    // Super+H then Super+Tab back to b.
    tap(&mut s, &mut p, &mut h, usage::L, modifier::SUPER, None);
    assert_eq!(s.model().focused(), Some(a));
    s.handle(
        &mut p,
        &mut h,
        key(usage::LEFT_SUPER, modifier::SUPER, None, true),
    );
    s.handle(&mut p, &mut h, key(usage::TAB, modifier::SUPER, None, true));
    s.handle(
        &mut p,
        &mut h,
        key(usage::TAB, modifier::SUPER, None, false),
    );
    s.handle(&mut p, &mut h, key(usage::LEFT_SUPER, 0, None, false));
    assert_eq!(s.model().focused(), Some(b));
    // A click focuses the window under the pointer (a's, on the right).
    let right = h.arranged[&a].content;
    s.handle(
        &mut p,
        &mut h,
        Event::Pointer {
            x: right.x + 5,
            y: right.y + 5,
        },
    );
    s.handle(
        &mut p,
        &mut h,
        Event::Button {
            button: 1,
            pressed: true,
        },
    );
    assert_eq!(s.model().focused(), Some(a));
    tap(&mut s, &mut p, &mut h, usage::H, modifier::SUPER, None);
    assert_eq!(s.model().focused(), Some(b));
    // Super+W closes it.
    tap(&mut s, &mut p, &mut h, usage::W, modifier::SUPER, None);
    assert_eq!(h.closed, [b]);
    assert_eq!(s.model().task().windows.len(), 1);
    assert!(h.keys.is_empty());
}

#[test]
fn grid_columns_meet_with_gaps() {
    let t = Tokens::base();
    let out = Output {
        width: 1280,
        height: 800,
        scale: 1.0,
        refresh_mhz: 60_000,
    };
    let g = Grid::new(&t, &out);
    let whole = g.window(0, 12);
    assert_eq!(whole, Rect::new(12, 8, 1260, 784));
    let (l, r) = (g.window(0, 6), g.window(6, 6));
    assert_eq!(l.x, whole.x);
    assert_eq!(r.right(), whole.right());
    assert_eq!(r.x - l.right(), 8);
}

#[test]
fn results_group_apps_then_tasks() {
    let apps = command::parse_apps(
        "[[app]]\nname = \"term\"\ndescription = \"Terminal\"\nimage = \"bin/term\"\n\
         capabilities = [\"display\"]\n",
    )
    .unwrap();
    assert_eq!(apps[0].capabilities, ["display"]);
    assert_eq!(command::results("", &apps, &["task 1"]), []);
    assert_eq!(command::results("TER", &apps, &["task 1"]), [Item::App(0)]);
    assert_eq!(
        command::results("t", &apps, &["task 1", "task 2"]),
        [Item::App(0), Item::Task(0), Item::Task(1)]
    );
    assert_eq!(
        command::results("task 2", &apps, &["task 1", "task 2"]),
        [Item::Task(1)]
    );
    assert!(command::parse_apps("[[app]]\nname = \"x\"\n").is_err());
}

#[test]
fn ui_actions_log_command_lines_that_replay_the_same_state() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    tap(&mut s, &mut p, &mut h, usage::N, modifier::SUPER, None);
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    type_text(&mut s, &mut p, &mut h, "term");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    tap(&mut s, &mut p, &mut h, usage::ONE, modifier::SUPER, None);
    assert_eq!(
        h.ran,
        [
            "vros task new",
            "vros run term --task 2",
            "vros task switch 1"
        ]
    );
    // The same lines on a fresh shell give the same tasks and windows.
    let mut p2 = fake();
    let mut h2 = Apps::default();
    let mut s2 = start(&mut p2);
    for line in &h.ran {
        let cmd = Command::parse(line).unwrap();
        s2.execute(&mut p2, &mut h2, &cmd).unwrap();
    }
    assert_eq!(s2.model(), s.model());
    assert_eq!(h2.ran, h.ran);
    assert_eq!(s2.model().resolve(2, "term", 1), Some(WinId(1)));
    assert_eq!(s2.model().target_of(WinId(1)), Some((2, "term".into(), 1)));
    // Unknown tasks and apps are refused, and the host's commands reach it.
    let bad = s2.execute(&mut p2, &mut NoApps, &Command::TaskSwitch(9));
    assert_eq!(bad.unwrap_err().0, Fail::NotFound);
    let run = Command::Run {
        app: "nope".into(),
        task: None,
        args: Vec::new(),
    };
    assert_eq!(
        s2.execute(&mut p2, &mut NoApps, &run).unwrap_err().0,
        Fail::NotFound
    );
    assert_eq!(
        s2.execute(&mut p2, &mut NoApps, &Command::Ps)
            .unwrap_err()
            .0,
        Fail::Unsupported
    );
}

/// Types text into the latched Lens: letters, digits and `%`-free values.
fn lens_type(s: &mut Shell<'_>, p: &mut Fake, h: &mut Apps, text: &str) {
    for c in text.chars() {
        let u = match c {
            'a'..='z' => usage::A + (c as u8 - b'a') as u16,
            '0' => 0x27,
            '1'..='9' => usage::ONE + (c as u8 - b'1') as u16,
            _ => 0x37,
        };
        tap(s, p, h, u, 0, Some(c));
    }
}

#[test]
fn the_lens_peeks_latches_and_runs_verbs_as_commands() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    type_text(&mut s, &mut p, &mut h, "term");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    // Holding Super alone peeks after 300 ms; releasing hides it.
    p.now = 1_000_000_000;
    s.tick(&mut p, 900_000_000);
    s.tick(&mut p, 900_000_000);
    s.handle(
        &mut p,
        &mut h,
        key(usage::LEFT_SUPER, modifier::SUPER, None, true),
    );
    assert_eq!(s.deadline(p.now), Some(p.now + lens::PEEK_NS));
    let t = p.now + lens::PEEK_NS;
    s.tick(&mut p, t);
    assert!(s.lens().is_some_and(|l| !l.latched));
    assert!(s.take_facts_request());
    s.handle(&mut p, &mut h, key(usage::LEFT_SUPER, 0, None, false));
    assert!(s.lens().is_none());
    // A Super combination does not peek.
    s.handle(
        &mut p,
        &mut h,
        key(usage::LEFT_SUPER, modifier::SUPER, None, true),
    );
    tap(&mut s, &mut p, &mut h, usage::H, modifier::SUPER, None);
    let t = p.now + 2 * lens::PEEK_NS;
    s.tick(&mut p, t);
    assert!(s.lens().is_none());
    // Super+I latches with the focused window selected; m asks for a
    // limit; Enter runs its command line.
    tap(&mut s, &mut p, &mut h, usage::I, modifier::SUPER, None);
    let l = s.lens().unwrap();
    assert!(l.latched);
    assert_eq!(l.selected, Some(lens::Item::Window(WinId(1))));
    lens_type(&mut s, &mut p, &mut h, "m10");
    let l = s.lens().unwrap();
    assert_eq!(l.asking, Some((lens::Ask::Limit, "10".into())));
    assert!(
        lens::bottom_line(l, s.model(), &lens::Facts::default())
            .starts_with("vros proc limit task1/term --cpu 10%")
    );
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(h.system, ["vros proc limit task1/term --cpu 10%"]);
    assert_eq!(
        s.lens().unwrap().said,
        Some(("vros proc limit task1/term --cpu 10%".into(), "done".into()))
    );
    // A size after m is a memory limit.
    lens_type(&mut s, &mut p, &mut h, "m256M");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(h.system[1], "vros proc limit task1/term --memory 256M");
    h.system.remove(1);
    // The task's letter (after the one window), then k: stop the task.
    lens_type(&mut s, &mut p, &mut h, "sk");
    assert_eq!(h.system[1], "vros task stop 1");
    assert_eq!(h.ran[h.ran.len() - 1], "vros task stop 1");
    // Keys in the latched Lens never reach the app; Escape closes it.
    assert!(h.keys.is_empty());
    tap(&mut s, &mut p, &mut h, usage::ESCAPE, 0, None);
    assert!(s.lens().is_none());
    assert!(h.keys.is_empty());
}

#[test]
fn command_runs_vros_lines_why_and_services_and_the_drawer_slides() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    type_text(&mut s, &mut p, &mut h, "term");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    // A vros line typed into Command runs; its answer stays in the panel.
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    for c in "vros ps".chars() {
        let u = if c == ' ' {
            usage::SPACE
        } else {
            usage::A + (c as u8 - b'a') as u16
        };
        tap(&mut s, &mut p, &mut h, u, 0, Some(c));
    }
    assert_eq!(s.results(), [Item::Line]);
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(h.system, ["vros ps"]);
    assert!(s.command_open());
    // why <name>: the matching apps; Enter asks for the provenance.
    for _ in 0..7 {
        tap(&mut s, &mut p, &mut h, usage::BACKSPACE, 0, None);
    }
    for c in "why te".chars() {
        let u = if c == ' ' {
            usage::SPACE
        } else {
            usage::A + (c as u8 - b'a') as u16
        };
        tap(&mut s, &mut p, &mut h, u, 0, Some(c));
    }
    assert_eq!(s.results(), [Item::Why(WinId(1))]);
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(h.system[1], "vros proc why task1/term");
    tap(&mut s, &mut p, &mut h, usage::ESCAPE, 0, None);
    // Super+` slides the drawer up over the bottom third; again closes.
    let moves = p.moves.len();
    tap(&mut s, &mut p, &mut h, usage::GRAVE, modifier::SUPER, None);
    assert_eq!(s.drawer(), Some(&LogOf::Window(WinId(1))));
    assert_eq!(p.moves.len(), moves + 1);
    assert_eq!(p.moves[moves].2, 800 - 800 / 3);
    tap(&mut s, &mut p, &mut h, usage::GRAVE, modifier::SUPER, None);
    assert!(s.drawer().is_none());
    assert_eq!(p.moves[moves + 1].2, 800);
    assert!(h.keys.is_empty());
}

#[test]
fn the_wallpaper_is_made_in_steps_and_placed_behind_everything() {
    let mut p = fake();
    let mut s = start(&mut p);
    // Left half one colour, right half another, at twice the output size.
    let (w, h) = (2560u32, 1600u32);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for _ in 0..h {
        for x in 0..w {
            rgb.extend_from_slice(if x < w / 2 {
                &[200, 40, 40]
            } else {
                &[40, 40, 200]
            });
        }
    }
    let qoi: &'static [u8] = vros_qoi::encode(w, h, 3, &rgb).unwrap().leak();
    s.set_wallpaper(&mut p, Some(qoi));
    let mut steps = 0;
    while s.deadline(p.now) == Some(p.now) {
        let now = p.now;
        assert!(!s.tick(&mut p, now), "not settled while it is made");
        steps += 1;
        assert!(steps < 1000);
    }
    assert_eq!(steps, 800 / WALL_ROWS_PER_STEP as usize + 1);
    assert_eq!(s.take_walls_shown(), [0]);
    let (&id, placed) = p
        .placed
        .iter()
        .find(|(_, pl)| pl.z == Z_WALLPAPER)
        .expect("a wallpaper surface is placed");
    assert_eq!((placed.x, placed.y, placed.opacity), (0, 0, 255));
    let (sw, sh, px) = &p.surfaces[id as usize - 1];
    assert_eq!((*sw, *sh), (1280, 800));
    assert_eq!(px[10 * 1280 + 10], 0xffc8_2828);
    assert_eq!(px[790 * 1280 + 1270], 0xff28_28c8);
    // Settled a frame later, once the display has shown it.
    let now = p.now;
    assert!(!s.tick(&mut p, now));
    p.now += 60_000_000;
    let now = p.now;
    assert!(s.tick(&mut p, now));
    // Taken away: the surface goes.
    s.set_wallpaper(&mut p, None);
    assert!(!p.placed.contains_key(&id));
}

/// Types any text (letters, digits, punctuation by character).
fn type_any(s: &mut Shell<'_>, p: &mut Fake, h: &mut Apps, text: &str) {
    for c in text.chars() {
        let u = match c {
            ' ' => usage::SPACE,
            'a'..='z' => usage::A + (c as u8 - b'a') as u16,
            _ => usage::A,
        };
        tap(s, p, h, u, 0, Some(c));
    }
}

#[test]
fn colon_lists_settings_enter_edits_one_and_the_change_is_kept() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    type_any(&mut s, &mut p, &mut h, ":");
    // The panels, then the theme, the one output's scale, the one
    // service, the clock's offset and the idle lock.
    assert_eq!(
        s.results(),
        [
            Item::Panel(0),
            Item::Panel(1),
            Item::Panel(2),
            Item::Panel(3),
            Item::Setting(0),
            Item::Setting(1),
            Item::Setting(2),
            Item::Setting(3),
            Item::Setting(4),
            Item::Setting(5)
        ]
    );
    let names: Vec<String> = s.rows().into_iter().map(|r| r.name).collect();
    assert_eq!(
        names,
        [
            "network",
            "audio",
            "display",
            "services",
            "theme  base",
            "display 0 mode  1280x800 at 60 Hz",
            "display 0 scale  1",
            "service net  on"
        ]
    );
    // `:net` offers the network panel first; Enter shows it.
    type_any(&mut s, &mut p, &mut h, "net");
    assert_eq!(s.results(), [Item::Panel(0), Item::Setting(3)]);
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(h.system.last().unwrap(), "vros net");
    for _ in 0..3 {
        tap(&mut s, &mut p, &mut h, usage::BACKSPACE, 0, None);
    }
    type_any(&mut s, &mut p, &mut h, "service net");
    assert_eq!(s.results(), [Item::Setting(3)]);
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    // Its command is in the input, to edit.
    assert_eq!(s.results(), [Item::Line]);
    for _ in 0.."on net".len() {
        tap(&mut s, &mut p, &mut h, usage::BACKSPACE, 0, None);
    }
    type_any(&mut s, &mut p, &mut h, "off net");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(h.system.last().unwrap(), "vros svc off net");
    assert_eq!(h.saved.len(), 1);
    assert!(
        h.saved[0].ends_with("[services]\nnet = \"off\"\n"),
        "{}",
        h.saved[0]
    );
    // `vros settings` answers the same list as a table.
    let table = s.execute(&mut p, &mut h, &Command::Settings).unwrap();
    assert!(
        table.contains("service net      off                vros svc off net"),
        "{table}"
    );
    // At start the file's commands run again (the theme in use is skipped);
    // nothing new is kept.
    let ran = s
        .apply_settings(
            &mut p,
            &mut h,
            "theme = \"base\"\n[services]\nnet = \"on\"\n",
        )
        .unwrap();
    assert_eq!(ran.len(), 1);
    assert_eq!(ran[0].0, "vros svc on net");
    assert_eq!(h.system.last().unwrap(), "vros svc on net");
    assert_eq!(h.saved.len(), 1);
    assert!(s.apply_settings(&mut p, &mut h, "volume = 400").is_err());
}

#[test]
fn vros_close_closes_the_focused_window_or_a_named_one() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    let run = |s: &mut Shell<'_>, p: &mut Fake, h: &mut Apps, line: &str| {
        s.execute(p, h, &Command::parse(line).unwrap())
    };
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    let (a, b) = (WinId(1), WinId(2));
    assert_eq!(s.model().focused(), Some(b));
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros close task1/term").unwrap(),
        "closed task1/term"
    );
    assert_eq!(h.closed, [a]);
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros close").unwrap(),
        "closed task1/term"
    );
    assert_eq!(h.closed, [a, b]);
    assert!(s.model().task().windows.is_empty());
}

#[test]
fn removing_a_task_renumbers_the_later_ones() {
    let mut m = crate::model::Model::new(2);
    m.new_task();
    m.new_task();
    assert_eq!(m.tasks.len(), 3);
    m.tasks[2].name = "music".into();
    assert!(m.remove_task(1));
    let names: Vec<&str> = m.tasks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["task 1", "music"]);
    assert_eq!(m.current, 1);
    assert!(m.remove_task(1));
    assert!(!m.remove_task(0), "the last task stays");
}

#[test]
fn a_stopped_task_leaves_the_rail_and_later_tasks_move_down() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    let run = |s: &mut Shell<'_>, p: &mut Fake, h: &mut Apps, line: &str| {
        s.execute(p, h, &Command::parse(line).unwrap())
    };
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    tap(&mut s, &mut p, &mut h, usage::N, modifier::SUPER, None);
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    tap(&mut s, &mut p, &mut h, usage::N, modifier::SUPER, None);
    assert_eq!(s.model().tasks.len(), 3);
    assert_eq!(s.model().current, 2);
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros task stop 2").unwrap(),
        "done; task removed"
    );
    assert_eq!(h.system.last().unwrap(), "vros task stop 2");
    let names: Vec<&str> = s.model().tasks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["task 1", "task 2"]);
    assert_eq!(s.model().current, 1, "the task shown stays current");
    assert_eq!(s.screens()[0].1, 1);
    assert!(s.model().find(WinId(2)).is_none(), "its window went too");
    // The current task can go; the one before it is shown.
    run(&mut s, &mut p, &mut h, "vros task stop 2").unwrap();
    assert_eq!(s.model().tasks.len(), 1);
    assert_eq!(s.model().current, 0);
    // The last task stays (empty).
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros task stop 1").unwrap(),
        "done"
    );
    assert_eq!(s.model().tasks.len(), 1);
    assert!(s.model().task().windows.is_empty());
}

#[test]
fn the_clipboard_is_given_only_to_the_window_a_key_just_went_to() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    let run = |s: &mut Shell<'_>, p: &mut Fake, h: &mut Apps, line: &str| {
        s.execute(p, h, &Command::parse(line).unwrap())
    };
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    let (a, b) = (WinId(1), WinId(2));
    assert!(s.copy("first line\nsecond".into()));
    assert!(!s.copy("x".repeat(CLIPBOARD_MAX + 1)), "too large");
    assert_eq!(s.clipboard(), "first line\nsecond");
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros clip").unwrap(),
        "17 byte(s), 2 line(s): first line…"
    );
    // No key yet: nobody gets it.
    assert!(s.paste(b, 0).is_err());
    // A key to the focused window (b): it may paste for a second.
    p.now = 5_000_000_000;
    type_text(&mut s, &mut p, &mut h, "p");
    assert_eq!(s.paste(b, p.now + 10), Ok("first line\nsecond"));
    assert!(s.paste(a, p.now + 10).is_err(), "another window");
    assert!(s.paste(b, p.now + PASTE_WINDOW_NS + 1).is_err(), "too late");
    // With Command open the window does not have the keyboard; Ctrl+V
    // there puts the first line in the input.
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    assert!(s.paste(b, p.now + 10).is_err());
    tap(&mut s, &mut p, &mut h, usage::V, modifier::CTRL, None);
    assert_eq!(s.query(), "first line");
    tap(&mut s, &mut p, &mut h, usage::ESCAPE, 0, None);
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros clip clear").unwrap(),
        "the clipboard is empty"
    );
    assert_eq!(s.clipboard(), "");
}

/// Lets fades end and the shell come to rest at the platform's time.
fn rest(s: &mut Shell<'_>, p: &mut Fake) {
    p.now += 1_000_000_000;
    let now = p.now;
    while s.tick(p, now) {}
    s.tick(p, now);
}

fn run(s: &mut Shell<'_>, p: &mut Fake, h: &mut Apps, line: &str) -> Answer {
    s.execute(p, h, &Command::parse(line).unwrap())
}

#[test]
fn the_clock_is_the_wall_clock_plus_the_offset_setting() {
    let mut p = fake();
    let mut h = Apps {
        may_fail: true,
        ..Apps::default()
    };
    let mut s = start(&mut p);
    assert!(
        run(&mut s, &mut p, &mut h, "vros clock").is_err(),
        "no time"
    );
    // 2026-12-10 12:05:30 UTC, read when the monotonic clock said 2 s.
    s.set_wall(Some(1_796_904_330), 2_000_000_000);
    p.now = 2_000_000_000;
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros clock").unwrap(),
        "12:05  Thu 10 Dec 2026  UTC+00:00"
    );
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros clock offset +02:00").unwrap(),
        "local time is UTC+02:00: 14:05  Thu 10 Dec"
    );
    assert!(h.saved.last().unwrap().contains("utc_offset = \"+02:00\""));
    // Ten hours on, it is the next day.
    p.now += 10 * 3600 * 1_000_000_000;
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros clock").unwrap(),
        "00:05  Fri 11 Dec 2026  UTC+02:00"
    );
    let rows = settings::table(&s.setting_list(&mut h));
    assert!(rows.contains("vros clock offset +02:00"), "{rows}");
    assert!(rows.contains("vros lock after 0"), "{rows}");
}

#[test]
fn a_notification_shows_for_five_seconds_marks_the_rail_and_is_kept() {
    let mut p = fake();
    let mut h = Apps {
        may_fail: true,
        ..Apps::default()
    };
    let mut s = start(&mut p);
    s.set_wall(Some(1_796_904_330), 0);
    rest(&mut s, &mut p);
    assert_eq!(s.deadline(p.now), None, "idle: nothing to wait for");
    run(&mut s, &mut p, &mut h, "vros notify the page is there").unwrap();
    let until = p.now + notes::SHOW_NS;
    assert!(s.note_shown());
    assert_eq!(s.unread(), 1);
    // The card: top right of the output, over the windows.
    let card = p.placed.values().find(|pl| pl.z == 1800).copied().unwrap();
    assert_eq!((card.x, card.y), (1280 - 16 - 360, 16));
    // A second one within the second is refused and counted.
    assert!(run(&mut s, &mut p, &mut h, "vros notify too soon").is_err());
    // One deadline for its end; then it is gone and nothing is waited for.
    rest(&mut s, &mut p);
    assert_eq!(s.deadline(p.now), Some(until));
    p.now = until;
    rest(&mut s, &mut p);
    assert!(!s.note_shown());
    assert!(!p.placed.values().any(|pl| pl.z == 1800));
    assert_eq!(s.deadline(p.now), None);
    // An app's notification names its window.
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    assert!(s.notify_from(&mut p, WinId(1), "done\nsecond line"));
    let kept = run(&mut s, &mut p, &mut h, "vros notifications").unwrap();
    assert_eq!(
        kept,
        "12:05  task1/term  done\n12:05  vros notify  the page is there"
    );
    // The Lens lists the unread ones; they are read from then on.
    assert_eq!(s.unread(), 2);
    tap(&mut s, &mut p, &mut h, usage::I, modifier::SUPER, None);
    assert_eq!(s.unread(), 0);
    assert_eq!(s.ev.lens_notes.len(), 2);
    tap(&mut s, &mut p, &mut h, usage::ESCAPE, 0, None);
    tap(&mut s, &mut p, &mut h, usage::I, modifier::SUPER, None);
    assert!(s.ev.lens_notes.is_empty());
}

#[test]
fn a_password_is_asked_twice_and_nothing_typed_is_shown() {
    let mut p = fake();
    let mut h = Apps {
        may_fail: true,
        ..Apps::default()
    };
    let mut s = start(&mut p);
    // No password: the screen does not lock, and says why.
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros lock").unwrap_err().1,
        "no password is set: vros password sets one"
    );
    tap(&mut s, &mut p, &mut h, usage::ESCAPE, modifier::SUPER, None);
    assert!(!s.locked());
    assert!(s.note_shown(), "Super+Escape says why it did not lock");
    assert!(run(&mut s, &mut p, &mut h, "vros password --off").is_err());
    run(&mut s, &mut p, &mut h, "vros password").unwrap();
    assert_eq!(s.asking(), Some(("New password", 0)));
    type_text(&mut s, &mut p, &mut h, "abc");
    assert_eq!(s.asking(), Some(("New password", 3)));
    assert_eq!(s.query(), "", "what is typed is not the query");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.rows()[0].name, "too short: at least 4 characters");
    type_text(&mut s, &mut p, &mut h, "hunter");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.asking(), Some(("New password again", 0)));
    type_text(&mut s, &mut p, &mut h, "hunted");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.asking(), Some(("New password", 0)));
    assert_eq!(h.password, None);
    for _ in 0..2 {
        type_text(&mut s, &mut p, &mut h, "hunter");
        tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    }
    assert_eq!(h.password.as_deref(), Some("hunter"));
    assert_eq!(s.asking(), None);
    assert!(s.command_open());
    assert_eq!(
        s.rows()[0].name,
        "the password is set: Super+Escape locks the screen"
    );
    assert!(h.keys.is_empty(), "no key of it went to an app");
    // Changing it asks for the current one first; a wrong one waits.
    run(&mut s, &mut p, &mut h, "vros password --off").unwrap();
    assert_eq!(s.asking(), Some(("Current password", 0)));
    type_text(&mut s, &mut p, &mut h, "wrong");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.rows()[0].name, "wrong password; next try in 1 s");
    type_text(&mut s, &mut p, &mut h, "hunter");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.rows()[0].name, "next try in 1 s");
    assert_eq!(h.checked, 1, "not even checked while waiting");
    p.now += lock::WAIT_NS;
    type_text(&mut s, &mut p, &mut h, "hunter");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(h.password, None);
    assert_eq!(
        s.rows()[0].name,
        "the password is off: the screen no longer locks"
    );
}

#[test]
fn a_locked_screen_shows_no_window_and_passes_no_key_until_the_password() {
    let mut p = fake();
    let mut h = Apps {
        password: Some("hunter".into()),
        ..Apps::default()
    };
    let mut s = start(&mut p);
    s.set_wall(Some(1_796_904_330), 0);
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    let win = WinId(1);
    assert!(s.copy("secret".into()));
    type_text(&mut s, &mut p, &mut h, "a");
    assert_eq!(h.keys.len(), 1);
    tap(&mut s, &mut p, &mut h, usage::ESCAPE, modifier::SUPER, None);
    assert!(s.locked());
    assert_eq!(h.ran.last().unwrap(), "vros lock");
    assert!(!h.arranged[&win].shown, "the window is hidden");
    // The card: centred, over everything but the pointer.
    let card = p.placed.values().find(|pl| pl.z == 2500).copied().unwrap();
    assert_eq!(card.x, (1280 - 360) / 2);
    assert_eq!(s.live_regions().len(), 1, "its clock changes by itself");
    // The clock on it changes at the next whole minute (12:05:30 now).
    rest(&mut s, &mut p);
    assert_eq!(s.deadline(p.now), Some(30_000_000_000));
    // Keys go to the password line only; Super combinations do nothing.
    type_text(&mut s, &mut p, &mut h, "wrong");
    assert_eq!(s.lock_state(), Some((5, 0)));
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    assert!(!s.command_open());
    tap(&mut s, &mut p, &mut h, usage::I, modifier::SUPER, None);
    assert!(!s.lens_open());
    assert_eq!(h.keys.len(), 1, "no key reached the app");
    assert!(s.paste(win, p.now).is_err(), "nor the clipboard");
    // Nor the pointer: a move, a click and a wheel step over where the
    // window was.
    let hidden = h.arranged[&win].content;
    let before = h.pointers.len();
    for e in [
        Event::Pointer {
            x: hidden.x + 9,
            y: hidden.y + 9,
        },
        Event::Button {
            button: 1,
            pressed: true,
        },
        Event::Button {
            button: 1,
            pressed: false,
        },
        Event::Scroll { dy: 1 },
    ] {
        s.handle(&mut p, &mut h, e);
    }
    assert_eq!(h.pointers.len(), before, "no pointer event reached the app");
    // Space and i were typed into the line too (7 characters).
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.lock_state(), Some((0, 1)));
    assert!(s.locked());
    // The right password during the wait is not taken.
    type_text(&mut s, &mut p, &mut h, "hunter");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert!(s.locked());
    assert_eq!(h.checked, 1);
    // A notification while locked shows no card.
    assert!(s.notify(&mut p, "store", "installed edit"));
    assert!(!s.note_shown());
    assert_eq!(s.unread(), 1);
    // After the wait it unlocks, and the window is back.
    p.now += lock::WAIT_NS;
    tap(&mut s, &mut p, &mut h, usage::ESCAPE, 0, None);
    type_text(&mut s, &mut p, &mut h, "hunter");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert!(!s.locked());
    assert!(h.arranged[&win].shown);
    assert!(!p.placed.values().any(|pl| pl.z == 2500));
    type_text(&mut s, &mut p, &mut h, "b");
    assert_eq!(h.keys.len(), 2);
    // Without a key for the set time, the idle lock is due.
    run(&mut s, &mut p, &mut h, "vros lock after 2").unwrap();
    assert!(h.saved.last().unwrap().contains("lock_after_minutes = 2"));
    let set = p.now;
    rest(&mut s, &mut p);
    assert_eq!(s.deadline(p.now), Some(set + 120_000_000_000));
    assert!(!s.idle_lock_due(set + 119_000_000_000));
    p.now += 60_000_000_000;
    type_text(&mut s, &mut p, &mut h, "c");
    assert!(
        !s.idle_lock_due(p.now + 119_000_000_000),
        "a key re-arms it"
    );
    p.now += 120_000_000_000;
    assert!(s.idle_lock_due(p.now));
    run(&mut s, &mut p, &mut h, "vros lock").unwrap();
    assert!(s.locked());
    assert!(!s.idle_lock_due(p.now + 1_000_000_000_000));
    // A machine with a password starts locked.
    let mut p2 = fake();
    let mut s2 = start(&mut p2);
    s2.start_locked(&mut p2, &mut h);
    assert!(s2.locked());
}

/// M18: `Super+Enter` opens a terminal in the current task, through the
/// same table holding `Super` shows.
#[test]
fn super_enter_opens_a_terminal_and_every_listed_key_is_taken() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    tap(&mut s, &mut p, &mut h, usage::ENTER, modifier::SUPER, None);
    assert_eq!(h.launched, [("term".into(), 0, WinId(1))]);
    tap(&mut s, &mut p, &mut h, usage::ENTER, modifier::SUPER, None);
    assert_eq!(h.launched.len(), 2);
    // No app sees a key the table lists (Super belongs to the system).
    assert!(h.keys.is_empty(), "{:?}", h.keys);
    // The table has the keys DESIGN.md §6.2 gives the user.
    let shown: Vec<&str> = keys::lines().map(|l| l.1).collect();
    for k in [
        "Super+Space",
        "Super+Enter",
        "Super+Tab",
        "Super+W",
        "Super+I",
        "Super+Escape",
    ] {
        assert!(shown.contains(&k), "{k} is not shown");
    }
}

/// M18: plain text in Command finds actions (with their keys), settings
/// by name and the home folder's files, and asks no service while typing.
#[test]
fn command_finds_actions_settings_and_home_files_by_name() {
    // Every action's line is a command (or one of the two words the
    // shell answers itself), and a key named for it is in the key table.
    for a in command::ACTIONS {
        assert!(
            matches!(a.line, ":" | "keys") || Command::parse(a.line).is_ok(),
            "{}",
            a.line
        );
        assert!(
            a.key.is_none_or(|k| keys::keys_for(k).is_some()),
            "{}",
            a.name
        );
    }
    assert!(command::starts_word("Lock the screen", "lo sc"));
    assert!(!command::starts_word("lock after", "ter"));

    let mut p = fake();
    let mut h = Apps {
        home: vec![
            command::Entry {
                name: "letters".into(),
                dir: true,
                size: 0,
            },
            command::Entry {
                name: "locks.txt".into(),
                dir: false,
                size: 12,
            },
            command::Entry {
                name: "photo.PNG".into(),
                dir: false,
                size: 900,
            },
        ],
        may_fail: true,
        ..Apps::default()
    };
    let mut s = start(&mut p);
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    // One character: apps and tasks only, and nothing is listed.
    type_text(&mut s, &mut p, &mut h, "l");
    assert_eq!(s.results(), [Item::App(0)]);
    assert_eq!(h.listed, 0);
    type_text(&mut s, &mut p, &mut h, "o");
    let names: Vec<String> = s.rows().into_iter().map(|r| r.name).collect();
    // (`password` is found by what it does: it "locks the screen".)
    assert_eq!(names, ["lock", "password", "lock after", "locks.txt"]);
    assert_eq!(s.rows()[0].detail, "Lock the screen  Super+Escape");
    assert_eq!(s.rows()[3].detail, "in home  Enter opens it in edit");
    type_text(&mut s, &mut p, &mut h, "ck");
    // The home folder was listed once for the whole search, and no
    // command went to a service.
    assert_eq!(h.listed, 1);
    assert_eq!(h.system, Vec::<String>::new());
    // Enter on the action runs it: no password is set, so it says why.
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert!(s.command_open());
    assert!(
        s.rows()[0].name.contains("vros password"),
        "{:?}",
        s.rows()[0].name
    );
    // The setting by name: Enter shows it in the settings scope.
    for _ in 0..4 {
        tap(&mut s, &mut p, &mut h, usage::BACKSPACE, 0, None);
    }
    type_text(&mut s, &mut p, &mut h, "lock");
    tap(&mut s, &mut p, &mut h, usage::DOWN, 0, None);
    tap(&mut s, &mut p, &mut h, usage::DOWN, 0, None);
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.query(), ":lock after");
    assert_eq!(s.setting_results(), ["lock after  never"]);
    // "keys" lists the key table.
    for _ in 0..11 {
        tap(&mut s, &mut p, &mut h, usage::BACKSPACE, 0, None);
    }
    type_text(&mut s, &mut p, &mut h, "keys");
    assert_eq!(s.results(), [Item::Action(3)]);
    // Enter shows the peek (spine, Lens, every key), which the next key
    // puts away.
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert!(!s.command_open());
    assert!(s.lens().is_some_and(|l| !l.latched));
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    assert!(s.lens().is_none() && s.command_open());
    // A picture of the home folder opens in view; without view installed
    // the answer says so, with it the app starts with the file's path.
    type_text(&mut s, &mut p, &mut h, "photo");
    assert_eq!(s.results(), [Item::Home(2)]);
    assert_eq!(s.rows()[0].detail, "in home  Enter opens it in view");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert!(s.command_open() && h.launched.is_empty());
    assert_eq!(
        s.rows()[0].name,
        "photo.PNG opens in view, which is not installed: vros install view"
    );
    s.set_store_apps(command::parse_apps("[[app]]\nname = \"view\"\nimage = \"\"\n").unwrap());
    tap(&mut s, &mut p, &mut h, usage::BACKSPACE, 0, None);
    type_text(&mut s, &mut p, &mut h, "o");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert!(!s.command_open());
    assert_eq!(h.launched, [("view".into(), 0, WinId(1))]);
    // A folder opens in the files scope.
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    type_text(&mut s, &mut p, &mut h, "lett");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.query(), "/volume/home/letters/");
}

/// A volume's first start shows the welcome lines in Command; the next key
/// records it in the settings, and `vros welcome` shows them again.
#[test]
fn the_first_start_shows_the_welcome_lines_once() {
    let fonts = || Fonts {
        sans: Font::new(SANS_TTF).unwrap(),
        mono: Font::new(MONO_TTF).unwrap(),
    };
    let apps = || command::parse_apps("[[app]]\nname = \"term\"\nimage = \"bin/term\"\n").unwrap();
    let mut p = fake();
    let mut h = Apps::default();
    // Command closed at start (a test image): nothing is shown or kept.
    let mut closed = start(&mut p);
    assert!(!closed.first_start(&mut p) && !closed.welcoming());
    // The desktop as it boots: Command open, no settings yet.
    let mut p = fake();
    let mut s = Shell::start(&mut p, Tokens::base(), fonts(), apps(), true).unwrap();
    assert!(s.apply_settings(&mut p, &mut h, "").unwrap().is_empty());
    assert!(s.first_start(&mut p) && s.welcoming());
    let rows: Vec<String> = s.rows().into_iter().map(|r| r.name).collect();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0], "Welcome to VROS. Five things to know:");
    assert_eq!(
        rows[1],
        "Super+Space  opens this: type a name to start or find anything"
    );
    assert_eq!(
        rows[5],
        "Super+Escape  locks the screen, once `vros password` has set one"
    );
    // Holding Super is not "a key": the peek can be tried from here.
    s.handle(
        &mut p,
        &mut h,
        key(usage::LEFT_SUPER, modifier::SUPER, None, true),
    );
    let t = p.now + lens::PEEK_NS;
    s.tick(&mut p, t);
    assert!(s.lens().is_some_and(|l| !l.latched) && s.command_open());
    s.handle(&mut p, &mut h, key(usage::LEFT_SUPER, 0, None, false));
    assert!(s.lens().is_none() && s.command_open());
    assert!(s.welcoming() && h.saved.is_empty());
    // Enter puts the lines away and starts nothing; it is recorded.
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert!(!s.welcoming() && s.command_open() && h.launched.is_empty());
    assert!(s.rows().is_empty());
    assert_eq!(h.saved.len(), 1);
    assert!(h.saved[0].contains("welcomed = true\n"));
    // The next start reads that and shows nothing; the command still does.
    let mut p = fake();
    let mut s = Shell::start(&mut p, Tokens::base(), fonts(), apps(), true).unwrap();
    let kept = h.saved[0].clone();
    s.apply_settings(&mut p, &mut h, &kept).unwrap();
    assert!(!s.first_start(&mut p));
    let said = run(&mut s, &mut p, &mut h, "vros welcome").unwrap();
    assert_eq!(said.lines().count(), 6);
    // A letter typed over the lines starts a search, and is recorded too.
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = Shell::start(&mut p, Tokens::base(), fonts(), apps(), true).unwrap();
    assert!(s.first_start(&mut p));
    type_text(&mut s, &mut p, &mut h, "t");
    assert_eq!(s.query(), "t");
    assert_eq!(s.rows()[0].name, "term");
    assert_eq!(h.saved.len(), 1);
}

/// `vros exec` of an app that has a window opens the window (a terminal
/// runs a bare name that way); a name that is no app goes to the host.
#[test]
fn exec_of_an_app_with_a_window_opens_it() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    assert_eq!(
        run(&mut s, &mut p, &mut h, "vros exec term"),
        Ok("task1/term".into())
    );
    assert_eq!(h.launched.len(), 1);
    assert_eq!(h.launched[0].0, "term");
    assert!(h.system.is_empty());
    run(&mut s, &mut p, &mut h, "vros exec hello").unwrap();
    assert_eq!(h.launched.len(), 1);
    assert_eq!(h.system.last().unwrap(), "vros exec hello");
}

/// Andre, 2026-12-10: "When i open term for example with the middle
/// command popup visible it does not go away it stays in the middle". A
/// terminal opened with Super+Enter while Command shows (as it does at
/// every start) puts Command away: the keys are the window's from then
/// on. A typed `vros` line still shows its answer.
#[test]
fn command_goes_when_super_enter_opens_a_terminal() {
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    assert!(s.command_open());
    tap(&mut s, &mut p, &mut h, usage::ENTER, modifier::SUPER, None);
    assert_eq!(h.launched.len(), 1);
    assert!(!s.command_open(), "Command stayed after Super+Enter");
    // The next key goes to the new window, not to Command.
    tap(&mut s, &mut p, &mut h, usage::A, 0, Some('a'));
    assert!(h.keys.iter().any(|(w, u)| *w == WinId(1) && *u == usage::A));

    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    type_any(&mut s, &mut p, &mut h, "vros run term");
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(h.launched.len(), 2);
    assert!(s.command_open());
    assert_eq!(s.rows()[0].name, "task1/term#2");
}

/// A display's resolution and refresh rate are found by those words,
/// picked from its modes (sizes, then one size's rates), and kept.
#[test]
fn a_display_mode_is_found_by_name_picked_from_a_list_and_kept() {
    assert_eq!(
        command::mode_line("vros display 1 mode 19"),
        Some((1, "19"))
    );
    assert_eq!(command::mode_line("vros display 0 mode"), Some((0, "")));
    assert_eq!(command::mode_line("vros display 0 scale 2"), None);
    assert_eq!(command::mode_line("vros display 0 mode 1x1 more"), None);
    let mut p = fake();
    for (width, height) in [(1280, 800), (1280, 720)] {
        for refresh_mhz in [144_000, 120_000, 60_000, 30_000] {
            p.modes.push(Mode {
                width,
                height,
                refresh_mhz,
            });
        }
    }
    let mut h = Apps {
        may_fail: true,
        ..Apps::default()
    };
    let mut s = start(&mut p);
    let names = |s: &Shell<'_>| -> Vec<String> { s.rows().into_iter().map(|r| r.name).collect() };
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    // "resolution" and "refresh rate" both lead to the mode's row.
    type_text(&mut s, &mut p, &mut h, "refr");
    assert_eq!(names(&s), ["refresh rate"]);
    for _ in 0..4 {
        tap(&mut s, &mut p, &mut h, usage::BACKSPACE, 0, None);
    }
    type_text(&mut s, &mut p, &mut h, "reso");
    assert_eq!(names(&s), ["resolution"]);
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.query, ":display mode");
    assert_eq!(s.setting_results(), ["display 0 mode  1280x800 at 60 Hz"]);
    // Enter on the row lists the sizes, the one in use marked.
    let row = s
        .results()
        .iter()
        .position(|i| matches!(i, Item::Setting(_)))
        .unwrap();
    for _ in 0..row {
        tap(&mut s, &mut p, &mut h, usage::DOWN, 0, None);
    }
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.query, "vros display 0 mode ");
    assert_eq!(names(&s), ["1280x800", "1280x720"]);
    assert_eq!(s.rows()[0].detail, "in use  Enter lists its refresh rates");
    // A size, then its rates; Enter on one sets it.
    tap(&mut s, &mut p, &mut h, usage::DOWN, 0, None);
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(s.query, "vros display 0 mode 1280x720@");
    assert_eq!(
        names(&s),
        [
            "1280x720 at 144 Hz",
            "1280x720 at 120 Hz",
            "1280x720 at 60 Hz",
            "1280x720 at 30 Hz"
        ]
    );
    tap(&mut s, &mut p, &mut h, usage::DOWN, 0, None);
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    let set = |width, height, refresh_mhz| {
        Some(Mode {
            width,
            height,
            refresh_mhz,
        })
    };
    assert_eq!(p.mode, set(1280, 720, 120_000));
    assert_eq!(h.ran.last().unwrap(), "vros display 0 mode 1280x720@120");
    assert!(
        h.saved
            .last()
            .unwrap()
            .contains("[mode]\n0 = \"1280x720@120\"\n"),
        "{}",
        h.saved.last().unwrap()
    );
    // Typed: what is typed narrows the list, and a line that runs is first.
    for _ in 0.."1280x720@".len() {
        tap(&mut s, &mut p, &mut h, usage::BACKSPACE, 0, None);
    }
    type_any(&mut s, &mut p, &mut h, "1280x8");
    assert_eq!(names(&s), ["1280x800"]);
    type_any(&mut s, &mut p, &mut h, "00");
    assert_eq!(s.results(), [Item::Line, Item::DisplayMode(0)]);
    // A size with no rate keeps the rate in use.
    tap(&mut s, &mut p, &mut h, usage::ENTER, 0, None);
    assert_eq!(p.mode, set(1280, 800, 120_000));
    // What the output does not have is refused with where to look.
    let refused = run(&mut s, &mut p, &mut h, "vros display 0 mode 1280x720@75");
    assert_eq!(
        refused.unwrap_err().1,
        "output 0 has no mode 1280x720 at 75 Hz: vros display lists its modes"
    );
    assert_eq!(p.mode, set(1280, 800, 120_000));
    // At start the kept mode is set again.
    let ran = s
        .apply_settings(&mut p, &mut h, "[mode]\n0 = \"1280x720@30\"\n")
        .unwrap();
    assert_eq!(ran[0].1, Ok("output 0: 1280x720 at 30 Hz".into()));
    assert_eq!(p.mode, set(1280, 720, 30_000));
}

/// The Lens lists each count beside its limit, and a refusal's notice
/// names the limit and the command that raises it.
#[test]
fn limits_are_shown_beside_their_use_and_refusals_say_how_to_raise_them() {
    use lens::{Limits, Raise, refusal_text};
    use vros_abi::refused;
    let l = Limits {
        memory: (12 << 20, 64 << 20),
        handles: (41, 0),
        threads: (3, 0),
        processes: (1, 8),
    };
    assert_eq!(
        l.line(),
        "memory 12.0 MiB of 64.0 MiB · handles 41 · threads 3 · processes 1 of 8"
    );
    // Memory: twice the limit, or what was asked if that is more.
    assert_eq!(
        refusal_text(
            refused::MEMORY,
            64 << 20,
            65 << 20,
            1,
            Raise::Line("vros proc limit task1/web")
        ),
        "refused: its limit of memory is 64.0 MiB. More: vros proc limit task1/web --memory 128M"
    );
    assert!(
        refusal_text(
            refused::MEMORY,
            1 << 20,
            (5 << 20) + 1,
            1,
            Raise::Line("vros task limit 2")
        )
        .ends_with("vros task limit 2 --memory 6M")
    );
    assert_eq!(
        refusal_text(refused::PROCESSES, 32, 33, 4, Raise::Manifest),
        "refused (4 times): its limit of processes is 32, set in system/manifest.toml"
    );
    assert_eq!(
        refusal_text(refused::HANDLES, 256, 257, 1, Raise::Unknown),
        "refused: its limit of handles is 256"
    );
    // What the notice proposes is a command.
    let said = refusal_text(
        refused::THREADS,
        8,
        9,
        1,
        Raise::Line("vros proc limit task1/web"),
    );
    let line = said.split_once("More: ").unwrap().1;
    assert_eq!(
        alloc::format!("{}", Command::parse(line).unwrap()),
        "vros proc limit task1/web --threads 16"
    );
}

#[test]
fn the_pointer_reaches_the_app_under_it() {
    use vros_abi::appproto::pointer;
    let mut p = fake();
    let mut h = Apps::default();
    let mut s = start(&mut p);
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    run(&mut s, &mut p, &mut h, "vros run term").unwrap();
    let (a, b) = (WinId(1), WinId(2));
    let (ca, cb) = (h.arranged[&a].content, h.arranged[&b].content);
    fn send(s: &mut Shell<'static>, p: &mut Fake, h: &mut Apps, e: Event) {
        s.handle(p, h, e);
    }
    let at = |x: i32, y: i32| Event::Pointer { x, y };
    let button = |pressed: bool| Event::Button { button: 1, pressed };
    // A move over a's content: a hears where, from its own corner.
    send(&mut s, &mut p, &mut h, at(ca.x + 7, ca.y + 11));
    let last = |h: &Apps| *h.pointers.last().unwrap();
    assert_eq!(h.pointers.len(), 1);
    assert_eq!(last(&h).0, a);
    assert_eq!(
        (last(&h).1.kind, last(&h).1.x, last(&h).1.y),
        (pointer::MOVE, 7, 11)
    );
    // A press there focuses a and reaches it; the wheel too.
    send(&mut s, &mut p, &mut h, button(true));
    assert_eq!(s.model().focused(), Some(a));
    assert_eq!(
        (last(&h).0, last(&h).1.kind, last(&h).1.button),
        (a, pointer::DOWN, 1)
    );
    // While the button is held, moves go to a even over b.
    send(&mut s, &mut p, &mut h, at(cb.x + 3, cb.y + 5));
    assert_eq!((last(&h).0, last(&h).1.kind), (a, pointer::MOVE));
    assert_eq!(last(&h).1.x, cb.x + 3 - ca.x);
    // The release goes to a; then a hears the pointer left, b that it came.
    send(&mut s, &mut p, &mut h, button(false));
    let n = h.pointers.len();
    assert_eq!(
        (h.pointers[n - 3].0, h.pointers[n - 3].1.kind),
        (a, pointer::UP)
    );
    assert_eq!(
        (h.pointers[n - 2].0, h.pointers[n - 2].1.kind),
        (a, pointer::LEAVE)
    );
    assert_eq!(
        (h.pointers[n - 1].0, h.pointers[n - 1].1.kind),
        (b, pointer::MOVE)
    );
    send(&mut s, &mut p, &mut h, Event::Scroll { dy: -2 });
    assert_eq!(
        (last(&h).0, last(&h).1.kind, last(&h).1.dy),
        (b, pointer::WHEEL, -2)
    );
    // Over the title strip (not the content) nobody hears a wheel step.
    let before = h.pointers.len();
    send(&mut s, &mut p, &mut h, at(cb.x + 3, cb.y - 2));
    assert_eq!((last(&h).0, last(&h).1.kind), (b, pointer::LEAVE));
    send(&mut s, &mut p, &mut h, Event::Scroll { dy: 1 });
    assert_eq!(h.pointers.len(), before + 1);
    // With Command open the pointer reaches no app.
    send(&mut s, &mut p, &mut h, at(cb.x + 3, cb.y + 5));
    tap(&mut s, &mut p, &mut h, usage::SPACE, modifier::SUPER, None);
    assert!(s.command_open());
    let before = h.pointers.len();
    send(&mut s, &mut p, &mut h, Event::Scroll { dy: 1 });
    send(&mut s, &mut p, &mut h, button(true));
    send(&mut s, &mut p, &mut h, button(false));
    assert_eq!(
        h.pointers[before..]
            .iter()
            .filter(|(_, e)| e.kind != pointer::LEAVE)
            .count(),
        0
    );
}
