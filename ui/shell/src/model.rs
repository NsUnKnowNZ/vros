//! Tasks and windows (DESIGN.md §5, §6.2; M6 step 6): which windows each
//! task has, where they sit on its 12-column grid, which one has focus,
//! and the most-recently-used order across tasks. Pure state: the shell
//! program turns it into surfaces and placements.

use alloc::string::String;
use alloc::vec::Vec;

/// A window, by the shell's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WinId(pub u32);

/// A window on a task's grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub id: WinId,
    /// The app it shows (as `etc/apps.toml` names it; commands use it).
    pub app: String,
    pub title: String,
    /// First column (0-based) and how many columns it spans.
    pub col: u32,
    pub span: u32,
}

/// A task: its name, its colour (index on the task wheel) and its
/// windows, left to right.
#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub name: String,
    pub hue: usize,
    pub windows: Vec<Window>,
    pub focus: Option<WinId>,
}

/// Where focus or a window goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
}

/// All tasks.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub columns: u32,
    pub tasks: Vec<Task>,
    pub current: usize,
    /// Most recently focused first.
    pub mru: Vec<WinId>,
    next_window: u32,
}

impl Model {
    /// One task, "task 1", on a grid of `columns`.
    pub fn new(columns: u32) -> Self {
        Model {
            columns: columns.max(1),
            tasks: alloc::vec![Task {
                name: "task 1".into(),
                hue: 0,
                windows: Vec::new(),
                focus: None,
            }],
            current: 0,
            mru: Vec::new(),
            next_window: 1,
        }
    }

    pub fn task(&self) -> &Task {
        &self.tasks[self.current]
    }

    /// The task a window is in, and its index there.
    pub fn find(&self, id: WinId) -> Option<(usize, usize)> {
        self.tasks
            .iter()
            .enumerate()
            .find_map(|(t, task)| task.windows.iter().position(|w| w.id == id).map(|i| (t, i)))
    }

    pub fn window(&self, id: WinId) -> Option<&Window> {
        let (t, i) = self.find(id)?;
        Some(&self.tasks[t].windows[i])
    }

    /// The focused window of the current task.
    pub fn focused(&self) -> Option<WinId> {
        self.task().focus
    }

    /// A new task, "task N" with the next colour; it becomes current.
    pub fn new_task(&mut self) -> usize {
        let n = self.tasks.len();
        self.tasks.push(Task {
            name: alloc::format!("task {}", n + 1),
            hue: n,
            windows: Vec::new(),
            focus: None,
        });
        self.current = n;
        n
    }

    /// Removes task `t` (not the last one): its windows leave the
    /// switcher, later tasks move down one, and those still named
    /// "task N" by their place are renamed to their new place.
    pub fn remove_task(&mut self, t: usize) -> bool {
        if t >= self.tasks.len() || self.tasks.len() < 2 {
            return false;
        }
        let gone: Vec<WinId> = self.tasks[t].windows.iter().map(|w| w.id).collect();
        self.mru.retain(|w| !gone.contains(w));
        self.tasks.remove(t);
        for (i, task) in self.tasks.iter_mut().enumerate().skip(t) {
            if task.name == alloc::format!("task {}", i + 2) {
                task.name = alloc::format!("task {}", i + 1);
            }
        }
        if self.current > t || self.current >= self.tasks.len() {
            self.current = self.current.saturating_sub(1);
        }
        true
    }

    /// Makes task `n` current (if it exists).
    pub fn switch(&mut self, n: usize) -> bool {
        if n < self.tasks.len() && n != self.current {
            self.current = n;
            if let Some(f) = self.task().focus {
                self.touch(f);
            }
            true
        } else {
            false
        }
    }

    fn touch(&mut self, id: WinId) {
        self.mru.retain(|&w| w != id);
        self.mru.insert(0, id);
    }

    /// Focuses window `id`, switching to its task.
    pub fn focus(&mut self, id: WinId) {
        if let Some((t, _)) = self.find(id) {
            self.current = t;
            self.tasks[t].focus = Some(id);
            self.touch(id);
        }
    }

    /// A new window for `app` (also its first title) in task `task`,
    /// focused: it takes the free columns, or else half of the focused
    /// window's.
    pub fn open(&mut self, task: usize, app: &str) -> WinId {
        let id = WinId(self.next_window);
        self.next_window += 1;
        self.insert(task, id, app.into(), app.into());
        self.tasks[task].focus = Some(id);
        if task == self.current {
            self.touch(id);
        }
        id
    }

    fn insert(&mut self, task: usize, id: WinId, app: String, title: String) {
        let columns = self.columns;
        let t = &mut self.tasks[task];
        let (col, span) = match free_run(&t.windows, columns) {
            Some(run) => run,
            None => {
                // Halve the focused window (or the widest).
                let at = t
                    .focus
                    .and_then(|f| t.windows.iter().position(|w| w.id == f))
                    .filter(|&i| t.windows[i].span > 1)
                    .or_else(|| {
                        (0..t.windows.len())
                            .filter(|&i| t.windows[i].span > 1)
                            .max_by_key(|&i| t.windows[i].span)
                    });
                match at {
                    Some(i) => {
                        let w = &mut t.windows[i];
                        let keep = w.span.div_ceil(2);
                        let given = w.span - keep;
                        w.span = keep;
                        (w.col + keep, given)
                    }
                    // Every window one column wide: no room; stack on the
                    // last column (rare: 12 windows in one task).
                    None => (columns - 1, 1),
                }
            }
        };
        t.windows.push(Window {
            id,
            app,
            title,
            col,
            span,
        });
        t.windows.sort_by_key(|w| w.col);
    }

    /// Removes a window; focus goes to its neighbour.
    pub fn close(&mut self, id: WinId) -> bool {
        let Some((t, i)) = self.find(id) else {
            return false;
        };
        let task = &mut self.tasks[t];
        task.windows.remove(i);
        if task.focus == Some(id) {
            task.focus = task
                .windows
                .get(i.saturating_sub(1))
                .or(task.windows.first())
                .map(|w| w.id);
        }
        self.mru.retain(|&w| w != id);
        if t == self.current
            && let Some(f) = self.tasks[t].focus
        {
            self.touch(f);
        }
        true
    }

    /// Focus to the neighbour on the left or right.
    pub fn move_focus(&mut self, dir: Dir) -> bool {
        let t = self.current;
        let Some(i) = self.focused_index() else {
            return false;
        };
        let j = match dir {
            Dir::Left => i.checked_sub(1),
            Dir::Right => Some(i + 1).filter(|&j| j < self.tasks[t].windows.len()),
        };
        match j {
            Some(j) => {
                let id = self.tasks[t].windows[j].id;
                self.focus(id);
                true
            }
            None => false,
        }
    }

    fn focused_index(&self) -> Option<usize> {
        let t = self.task();
        let f = t.focus?;
        t.windows.iter().position(|w| w.id == f)
    }

    /// Swaps the focused window with its neighbour; the pair keeps the
    /// columns it covered.
    pub fn move_window(&mut self, dir: Dir) -> bool {
        let Some(i) = self.focused_index() else {
            return false;
        };
        let ws = &mut self.tasks[self.current].windows;
        let j = match dir {
            Dir::Left => i.checked_sub(1),
            Dir::Right => Some(i + 1).filter(|&j| j < ws.len()),
        };
        let Some(j) = j else { return false };
        let (a, b) = (i.min(j), i.max(j));
        let start = ws[a].col;
        let gap = ws[b].col - (ws[a].col + ws[a].span);
        ws.swap(a, b);
        ws[a].col = start;
        ws[b].col = start + ws[a].span + gap;
        true
    }

    /// Widens (`by` 1) or narrows (`by` -1) the focused window by a
    /// column: it grows into free columns on its right, then on its left,
    /// then takes one from its right neighbour; narrowing frees its last
    /// column.
    pub fn resize(&mut self, by: i32) -> bool {
        let Some(i) = self.focused_index() else {
            return false;
        };
        let columns = self.columns;
        let ws = &mut self.tasks[self.current].windows;
        if by < 0 {
            if ws[i].span > 1 {
                ws[i].span -= 1;
                return true;
            }
            return false;
        }
        let end = ws[i].col + ws[i].span;
        let right_edge = ws.get(i + 1).map_or(columns, |w| w.col);
        if end < right_edge {
            ws[i].span += 1;
            return true;
        }
        let left_edge = if i == 0 {
            0
        } else {
            ws[i - 1].col + ws[i - 1].span
        };
        if ws[i].col > left_edge {
            ws[i].col -= 1;
            ws[i].span += 1;
            return true;
        }
        if let Some(n) = ws.get(i + 1)
            && n.span > 1
        {
            ws[i + 1].col += 1;
            ws[i + 1].span -= 1;
            ws[i].span += 1;
            return true;
        }
        false
    }

    /// Moves the focused window to task `n` (it takes room there as a new
    /// window does; that task's focus goes to it).
    pub fn move_to_task(&mut self, n: usize) -> Option<WinId> {
        if n >= self.tasks.len() || n == self.current {
            return None;
        }
        let id = self.focused()?;
        let (t, i) = self.find(id)?;
        let w = self.tasks[t].windows[i].clone();
        self.close(id);
        self.insert(n, id, w.app, w.title);
        self.tasks[n].focus = Some(id);
        Some(id)
    }

    /// The window that command target `task<task>/<app>#<nth>` names
    /// (`task` and `nth` from 1): the `nth` window of that app in that
    /// task, in the order they were opened.
    pub fn resolve(&self, task: u32, app: &str, nth: u32) -> Option<WinId> {
        let t = self.tasks.get((task as usize).checked_sub(1)?)?;
        let mut ids: Vec<WinId> = t
            .windows
            .iter()
            .filter(|w| w.app == app)
            .map(|w| w.id)
            .collect();
        ids.sort_unstable();
        ids.get((nth as usize).checked_sub(1)?).copied()
    }

    /// How a command names window `id`: (task from 1, app, nth from 1).
    pub fn target_of(&self, id: WinId) -> Option<(u32, String, u32)> {
        let (t, i) = self.find(id)?;
        let app = &self.tasks[t].windows[i].app;
        let nth = self.tasks[t]
            .windows
            .iter()
            .filter(|w| &w.app == app && w.id <= id)
            .count();
        Some((t as u32 + 1, app.clone(), nth as u32))
    }

    pub fn set_title(&mut self, id: WinId, title: &str) {
        if let Some((t, i)) = self.find(id) {
            self.tasks[t].windows[i].title = title.into();
        }
    }
}

/// The widest run of free columns (rightmost on ties): (first, span).
fn free_run(windows: &[Window], columns: u32) -> Option<(u32, u32)> {
    let mut best: Option<(u32, u32)> = None;
    let mut at = 0;
    let mut consider = |from: u32, to: u32| {
        if to > from && best.is_none_or(|(_, s)| to - from >= s) {
            best = Some((from, to - from));
        }
    };
    for w in windows {
        consider(at, w.col);
        at = w.col + w.span;
    }
    consider(at, columns);
    best
}
