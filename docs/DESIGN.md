# VROS Interaction and Visual Design

Status: **proposal, awaiting approval** (2026-12-08).

This document proposes three original interaction concepts, recommends one,
defines the keyboard model and visual identity for it, and specifies the
design-token schema and asset formats every component reads.

Contents:

1. [Goals the design must meet](#1-goals-the-design-must-meet)
2. [Concept A: Tasks](#2-concept-a-tasks)
3. [Concept B: Lens](#3-concept-b-lens)
4. [Concept C: Line](#4-concept-c-line)
5. [Recommendation](#5-recommendation-tasks-with-the-lens)
6. [The recommended design in detail](#6-the-recommended-design-in-detail)
7. [Visual identity](#7-visual-identity)
8. [Motion and frame-time rules](#8-motion-and-frame-time-rules)
9. [Design-token schema](#9-design-token-schema)
10. [Asset formats and sizes](#10-asset-formats-and-sizes)

---

## 1. Goals the design must meet

From the brief, restated as checks the design can be held to:

- **Not resembling** Windows, macOS, GNOME or KDE: no taskbar with a start menu,
  no dock with a top bar, no app grid.
- **Keyboard-first:** everything reachable from the keyboard; common actions in
  one or two steps.
- **One command surface** for apps, settings, processes and files.
- **Transparency without clutter:** more detail than a typical OS (live
  resources, provenance, dependencies, logs one keystroke away), shown when it
  is wanted and anchored to the thing it describes.
- **Calm and modern:** consistent spacing, type and motion; animations never
  cost frame time.
- **One token system** that every component reads, so externally generated
  wallpapers, icons and themes fit without per-component work.

The underlying system gives the UI three things other desktops don't have,
and the concepts below are built to use them: **accounts** (every process
belongs to a resource container with limits), **provenance** (kernel-stamped
"who started this and why"), and **intents** (proof that a real key press
caused something). See ARCHITECTURE.md §7.

---

## 2. Concept A: Tasks

**Idea:** the unit of work is not an app or a window but a **task**: a named
intent the user creates ("kernel-dev", "reading", "music"). A task owns its
windows *and* its processes: each task is backed by its own kernel account, so
it has a CPU and memory total, limits, a log, and a colour. Stopping a task
stops everything it started; limiting a task limits everything inside it.

**Screen:** the current task fills the screen. There is no persistent bar. A
4-pixel **rail** on the left edge shows one segment per task, the current one lit
in its colour. Holding `Super` widens the rail into the **spine**: a text column
listing tasks with live totals, a "system" group for services and drivers, and
the clock and connection state.

**Windows** sit on a 12-column grid inside the task. A new window takes the free
columns; `Super+[` / `Super+]` change how many columns a window spans. There is no
binary split tree to manage, and dialogs float centred over their parent.

Normal state (rail only):

```
▌┌─ term · cargo build ────────── 38% · 412M ┐ ┌─ paging.rs ──── 1% · 96M ┐
▌│ $ cargo build --release                   │ │ pub fn map(              │
▌│    Compiling keel v0.1.0                  │ │     &mut self,           │
▌│    Compiling kernel v0.1.0                │ │     page: Page,          │
▌│                                           │ │     frame: Frame,        │
▌│                                           │ │ ) -> Result<(), MapErr>  │
▌│                                           │ │                          │
▌└───────────────────────────────────────────┘ └──────────────────────────┘
 ^ rail: one segment per task; current task lit in its colour
```

`Super` held (spine open, windows dimmed):

```
┌────────────────────┬─────────────────────────────────────────────────────┐
│ TASKS              │                                                     │
│ ● kernel-dev     1 │                                                     │
│   38% · 1.1G  ▂▅▇▃ │        (current task's windows, dimmed)             │
│ ○ reading        2 │                                                     │
│   0%  · 340M       │                                                     │
│ ○ music          3 │                                                     │
│   2%  · 88M  audio │                                                     │
│ ────────────────── │                                                     │
│ SYSTEM             │                                                     │
│   11 processes     │                                                     │
│   1%  · 74M        │                                                     │
│ ────────────────── │                                                     │
│ 14:02  Tue 8 Dec   │                                                     │
│ net up · vol 60%   │                                                     │
└────────────────────┴─────────────────────────────────────────────────────┘
```

**Strengths:** the user's mental model and the kernel's accounting are the same
thing, so "what is this using and how do I stop it" has a direct answer at the
level people think at. Context switching between pieces of work is one key.

**Weaknesses:** people must name tasks; quick one-off windows need a default
"loose" task. Per-window detail (which process inside a task is busy) needs a
second surface.

---

## 3. Concept B: Lens

**Idea:** no chrome at all until asked; then the system's knowledge is drawn
**on top of the things it describes**. Holding `Super` raises the **Lens**, an
instrument layer over the screen: every window is annotated in place with its
process tree, who started it and how, and live CPU, memory, disk and network.
Processes with no window (services, drivers, background jobs) appear on a
**ground** strip along the bottom edge, each sized by its resource use. Every
item gets a one-letter hint label; pressing the letter selects it, and a verb
key acts on it.

```
┌──────────────────────────────────────────────────────────────────────────┐
│ ┌──────────────────────────────────┐ ┌──────────────────────────────────┐ │
│ │ [a] term  pid 412                │ │ [s] browser  pid 518             │ │
│ │     you · Super+Enter · 14:01    │ │     you · Command · 13:40        │ │
│ │     cpu 38%  mem 412M  disk 2M/s │ │     cpu 4%  mem 610M  net 1.2M/s │ │
│ │     ├ cargo  413  36%            │ │     ├ renderer 519  3%           │ │
│ │     └ rustc  430  31%            │ │     └ net work billed here 2.1%  │ │
│ └──────────────────────────────────┘ └──────────────────────────────────┘ │
├─ GROUND ──────────────────────────────────────────────────────────────────┤
│ [d] display 3%  [f] net 2%  [g] fs 0%  [h] audio 1%  [j] blk-virtio  +6   │
├───────────────────────────────────────────────────────────────────────────┤
│ k stop   p pause   m limit   c pin   ` log   i details   esc close        │
└───────────────────────────────────────────────────────────────────────────┘
```

**Strengths:** transparency is spatial and immediate; it never clutters the
normal view because it only exists while summoned. Acting on anything visible is
two keys (letter, verb).

**Weaknesses:** it explains what is on screen now, but offers no way to organise
work across screens or over time. Alone, it is a feature, not a desktop.

---

## 4. Concept C: Line

**Idea:** modelled on how technical users already work in editors. One
persistent line at the bottom of the screen is both status and command input.
Windows are panes in a frame tree. The UI has a grammar of verbs and nouns
(`stop browser`, `limit cargo cpu 20%`, `pin audio cpu 3`) and every action,
from any surface, is literally a command typed or generated into the Line.

```
┌─────────────────────────────────────┬────────────────────────────────────┐
│ term                                │ paging.rs                          │
│ $ cargo build                       │ pub fn map(&mut self, …)           │
│                                     │                                    │
│                                     │                                    │
├─────────────────────────────────────┴────────────────────────────────────┤
│ 2:kernel-dev │ term[412] 38% 412M │ sys 6% 1.3G │ net up │ 14:02         │
└──────────────────────────────────────────────────────────────────────────┘
  : limit cargo cpu 20%▏                         (after Super+;)
```

**Strengths:** the fastest possible model for experts; fully scriptable, since UI
actions and scripts are the same text; very low visual weight.

**Weaknesses:** poor discoverability; a permanent status line is close to the
status bars of existing tiling setups and terminal multiplexers; visual work
(images, browsing, settings) feels cramped in it. Hard to make it feel "modern
and calm" rather than austere.

---

## 5. Recommendation: Tasks, with the Lens

**Recommended: Concept A (Tasks) as the organising model, with Concept B's Lens
as its transparency layer, and Concept C's rule that every action has a
textual command form.**

Why this combination rather than any one concept alone:

1. **Tasks make attribution the user model, not a feature.** Because a task is
   an account, "who is using my CPU" is answered at the level people think at
   ("kernel-dev is using 38%"), and limits and stop act on everything the task
   started. No other desktop can do this, because none has accounts and
   provenance in the kernel. This is VROS's reason to exist expressed as UI.
2. **The Lens solves "more detail without clutter".** Detail is summoned with a
   key held, anchored to what it describes, and gone on release. Normal work
   shows almost no chrome.
3. **The command grammar from Line keeps it fast and teaches the system.**
   Every action in the Command surface and the Lens shows its command form
   (`vros proc limit 413 --cpu 20%`) and can copy it, and the bundled `vros`
   CLI accepts exactly the same commands. The UI explains itself and doubles
   as documentation for scripting.
4. **It avoids every pattern listed in §1**: no bar, no dock, no menu, no grid of
   icons. The only persistent pixels are a 4 px rail and hairline window frames.

---

## 6. The recommended design in detail

### 6.1 Surfaces

| Surface | Summoned by | What it is |
|---|---|---|
| **Rail** | always | 4 px left-edge strip, one segment per task, current lit |
| **Spine** | hold `Super` (peek) | Task list with live totals, system group, clock, connection state |
| **Keys** | hold `Super` (peek) | Every key the system takes and what it does, bottom right; the same table the shell matches key presses against |
| **Lens** | hold `Super` (peek); `Super+I` latches it for acting | Annotations on windows + ground strip of windowless processes, with hint letters and verbs |
| **Command** | `Super+Space` | The one search/command surface (§6.3) |
| **Switcher** | `Super+Tab` | Most-recently-used windows across all tasks |
| **Log drawer** | `` Super+` `` | Live log of the focused window's process, slides up over the bottom third |
| **Notification card** | an app, the store or `vros notify` | One line of text and who sent it, top right, for 5 s (§6.4) |
| **Lock card** | `Super+Escape`, `vros lock`, the idle lock, start with a password set | The time, the date and the password line, centred on every output; no window shows (§6.7) |

Holding `Super` shows Spine, Lens and the keys together as a read-only peek
(it's a quasimode: releasing returns to work). Latching with `Super+I` keeps it open and
enables hint letters and verbs.

### 6.2 Keyboard model

`Super` belongs to the system; no app receives it.

| Keys | Action |
|---|---|
| `Super+Space` | Command surface |
| `Super` (hold) | Peek: spine + lens + every key |
| `Super+I` | Inspect: latch the lens, focused window selected |
| `` Super+` `` | Log of focused process |
| `Super+1…9` | Switch to task *n* |
| `Super+Shift+1…9` | Move focused window to task *n* |
| `Super+N` | New task (asks for a name; colour assigned) |
| `Super+H/J/K/L` or arrows | Move focus |
| `Super+Shift+H/J/K/L` | Move window |
| `Super+[` / `Super+]` | Narrow / widen window span by one column |
| `Super+F` | Focused window takes the full task area (toggle) |
| `Super+Enter` | Terminal in the current task |
| `Super+W` | Close window (the app is asked; force-quit is in the Lens); as a command `vros close [TARGET]` |
| `Super+Tab` | Switcher; `Tab`/`Shift+Tab` to cycle, typing filters |
| `Super+Escape` | Lock (once `vros password` has set one; until then a notification says so) |

Inside the latched Lens: a hint letter selects an item; then `k` stop, `p`
pause/resume, `m` limit (CPU, memory, network), `c` pin to CPUs, `` ` `` log,
`i` full details in the monitor, `d` dependencies, `Escape` close.

Every binding is in a keymap file the user can edit, and the Command surface
lists all bindings when you type `keys`.

The pointer is never needed and always works. Over the shell's own
surfaces it is the shell's. Over a window's content it goes to that app
(position in the window, buttons, the wheel): a click also focuses the
window, a button held keeps reporting to the window it went down in, and
nothing reaches an app while the screen is locked or the Lens or Command
is open. Apps use it the plain way: click to choose, double click to
open, wheel to scroll, drag a scroll bar.

### 6.3 The Command surface

One input, one list of results, grouped by kind, for apps, settings, processes,
files, tasks and actions. Plain text searches everything. Optional one-character
scopes narrow it:

| Prefix | Scope |
|---|---|
| (none) | everything |
| `@` | processes and services |
| `/` | files |
| `:` | settings |
| `#` | tasks |
| `!` | run a command line in a new terminal |

Plain text lists, in this order: apps, actions (lock, close window, new
task, keys... each with the key that does the same), settings by name,
tasks, and the files of the home folder. Actions, settings and files
appear from the second letter. Enter starts the app, runs the action,
shows the setting with its command, or opens the file in the editor (a
picture in the viewer).

At a volume's first start the surface shows six lines instead of an empty
list: what `Super+Space`, holding `Super`, `Super+Enter`, `Super+W` and
`Super+Escape` do. The next key puts them away for good; `vros welcome`
shows them again.

Verbs work on whatever matches: `stop`, `limit`, `pin`, `open`, `move`,
`log`, `why` (shows provenance: who started it, when, with what cause and
claimed reason).

```
            ┌───────────────────────────────────────────────────────┐
            │ › limit cargo▏                                        │
            ├───────────────────────────────────────────────────────┤
            │ ACTION   Limit cargo (413) CPU…                   ⏎   │
            │ PROCESS  cargo 413 · kernel-dev · 36% · 140M          │
            │ PROCESS  cargo-watch 902 · reading · 0% · 12M         │
            │ SETTING  CPU limits                                   │
            │ FILE     ~/vros/Cargo.toml                            │
            ├───────────────────────────────────────────────────────┤
            │ vros proc limit 413 --cpu …              ctrl+c copy  │
            └───────────────────────────────────────────────────────┘
```

Common actions in one or two steps: open an app (`Super+Space`, type, `Enter`);
stop the busiest thing in a task (`Super+I`, letter, `k`); see a log
(`` Super+` ``).

### 6.4 Notifications

As built in M17 (docs/plans/M17.md §3; the first sentence of this section
used to read "None pop up by default", see the plan's departures): a
notification is one line of text, at most 200 bytes, from an app
(`appproto::NOTIFY`), the store, or `vros notify TEXT`. The shell shows it
on a small card at the top right of the focused output for 5 s, with who
sent it; no sound, no focus change, nothing to dismiss. The rail gets a
mark at its foot until the Lens is next shown, which lists the unread ones
above the spine; `vros notifications` lists the last 50. One source shows
at most one a second (the rest are dropped, counted, and said in its next
one). A locked screen shows no card.

A limit that refuses something is such a line too (M18): the notice says
whose limit it was (`task1/web`, `task 2`, a service), what and how much,
and the command that raises it with a number filled in.

Still planned: other events of the system itself (a service restarted) as
notifications, and `#journal` in Command.

The clock is at the foot of the spine (`14:05  Thu 10 Dec`): the wall
clock plus the setting `vros clock offset +02:00`; `vros clock` prints it.

### 6.5 Bundled tools in this model

- **Terminal:** GPU-free, CPU-rendered, sharing the font and token system; each
  shell session can be a task of its own.
- **Monitor / process controller:** the full-detail view behind the Lens.
  Default grouping is by task, then process tree; every column says whether its
  data is kernel-measured or service-reported.

```
┌ monitor ─────────────────────────────────────────────────────────────────┐
│ group: task ▾   filter: ____        cpu 6%   mem 1.3G / 2.0G   wake 3/s  │
├──────────────────────────────────────────────────────────────────────────┤
│   NAME              PID  CAUSE       CPU    MEM    DISK   NET    WAKE    │
│ ▾ kernel-dev                         38%    1.1G   2M/s   0      40/s    │
│   ▾ term            412  you · key   1%     18M    0      0      2/s     │
│     ▾ cargo         413  term        36%    140M   2M/s   0      30/s    │
│         rustc       430  cargo       31%    600M   1M/s   0      4/s     │
│ ▸ music                              2%     88M    0      40k/s  12/s    │
│ ▾ system                             1%     74M    0      0      3/s     │
│     display         7    manifest    1%     41M    –      –      1/s     │
│     net             9    manifest    0.2%   3M     –      40k/s  0/s     │
├──────────────────────────────────────────────────────────────────────────┤
│ rustc 430 · started by cargo 413 at 14:01:52 · reason "build keel"       │
│ image 7f3a…c2 · account kernel-dev/term · limits none                    │
│ k stop  p pause  m limit  c pin  ` log  d deps                           │
└──────────────────────────────────────────────────────────────────────────┘
```

- **Settings:** a searchable list (also reachable as `:` in Command), each
  setting showing its command form and the file it is stored in.
- **Network, audio, display front-ends:** small panels opened from the spine's
  status lines or Command (`:network`, `:audio`, `:display`). The display panel
  shows each output's mode, refresh rate, scale, and the compositor's measured
  frame-time histogram for that output.
- **Everyday apps (packages, M16; friendlier in
  docs/plans/apps-friendly.md):** `edit` (a Vim-style editor that also
  takes the keys people try first: click to place the cursor, `Ctrl+S`,
  `Ctrl+Z`, `Ctrl+F`, `Ctrl+C/X/V`), `files` (list and preview; a double
  click or Enter opens folders, text in `edit`, pictures in `view`, pages
  in `web`), `tools` (ls, cat, head, tail, wc, grep, find, cp, mv, rm,
  mkdir, touch, du, run from `term` by name), `view` (PNG, JPEG, GIF, QOI;
  the wheel zooms, a drag moves) and `web` (HTTP and HTTPS pages: text,
  tables, pictures, forms and links, no scripts; an address field that
  also searches, a start page with bookmarks; `f` labels the links on
  screen with letters, as the Lens labels windows). Every app has a row of
  buttons for its main actions and shows its keys on `F1`. They come with
  the system (installed by the store at the first start, removable with
  `vros remove`), run only while open and wait on their channel when idle.
- **"What runs on this machine":** the supervisor's manifest, shown as a
  dependency graph with an on/off control per service (the only way to add a
  background service).

### 6.6 Multiple monitors and fractional scaling

Each output shows one task at a time; `Super+1…9` switches the task on the
focused output, and a task can only be on one output at a time (switching to a
task shown elsewhere moves focus there). The rail appears on each output.
Scale is per output in steps of 0.05 from 1.0 to 3.0; all tokens are in logical
pixels (§9.2).

Each output's resolution and refresh rate are one setting, its mode (`display
N mode`, found in Command as "resolution" or "refresh rate" too). It is picked,
not typed: Enter on the setting lists the sizes the output has, Enter on a size
lists its rates, Enter on a rate sets it, and the choice is kept with the other
settings. `vros display N mode 1920x1080@60` is the same thing as a line.

---

## 7. Visual identity

**Character: a precision instrument.** Calm, quiet surfaces; information drawn
with the care of a good measuring tool; numbers that don't jitter; colour used
only to mean something.

- **Surfaces:** warm graphite in the default dark theme, paper in the light
  theme. Flat, opaque, no blur, no shadows. Depth is shown with tone steps and
  1-pixel hairlines, which keeps compositing cheap and contrast predictable over
  any wallpaper.
- **Task colour as the only accent.** Each task gets a hue from a fixed wheel of
  12 hues that share the same OKLCH lightness and chroma, so all task colours
  carry equal visual weight and pass the same contrast checks. The focused
  window shows its task colour as a 2-pixel mark on its **left edge only**,
  echoing the rail. This left-edge mark is VROS's signature element.
- **Window frames:** hairline border, 6 px radius, an 8 px gap between windows,
  and a single compact title strip carrying the window title on the left and the
  process's live CPU and memory on the right, in tabular figures.
- **Typography:** one sans family for UI and one matching mono for code,
  terminal and numbers. Numbers in live readouts always use tabular figures so
  they don't shift as they change. Proposed: IBM Plex Sans and IBM Plex Mono
  (SIL OFL 1.1), chosen for a coherent sans/mono pair with tabular figures;
  final choice is part of approving this document.
- **Icons:** monochrome line glyphs on a 20 px grid, 1.5 px stroke, rounded caps
  and joins, tinted by tokens. Apps supply a glyph, not a finished icon; the
  system draws the tile (§10.2), which is what keeps external icons coherent.
- **Data:** sparklines and meters use one hue family per metric (CPU, memory,
  disk, network) defined in tokens, never red/green alone for meaning.

---

## 8. Motion and frame-time rules

Animations exist to show where something went, never to decorate.

1. **Compositor-only.** Animations transform (translate, scale) or fade surfaces
   that are already rendered. A client is never asked to redraw per animation
   frame.
2. **Never wait on a client.** If a window changes size, the compositor shows the
   old buffer scaled or cropped and swaps to the new one when the client
   delivers it. A slow app cannot stall an animation.
3. **Time-based, not frame-based.** Positions are computed from the clock, so a
   missed frame skips ahead rather than slowing the motion down.
4. **Budgeted and measured.** The compositor's frame-time histogram (p50, p99,
   max per output) is always recorded and visible in the display panel; the
   targets are in ARCHITECTURE.md §12. A design change that breaks them is
   reverted, not tuned later.
5. **Short.** 90–220 ms, ease-out on entry, ease-in on exit (tokens in §9).
6. **Reduced motion** is a single token (`motion.reduce = true`) that sets every
   duration to 0, and every component honours it.

---

## 9. Design-token schema

### 9.1 Principles

- **One file, read by everything.** Compositor, shell, terminal, monitor,
  settings and every bundled tool read the same resolved token set through the
  `vros-tokens` crate. No component defines its own colours, sizes or durations.
- **Roles, not raw values.** Components ask for `surface.raised` or
  `text.secondary`, never a hex value.
- **Perceptual colour.** Colours are written in OKLCH so states and derived
  colours (hover, pressed, task hues) are computed by changing lightness or
  hue predictably, and contrast can be checked mechanically.
- **Themes are partial.** A theme overrides only what it changes; everything
  else inherits from the base theme. An externally generated theme can be as
  small as one accent hue and a wallpaper.
- **Validated.** `vros theme check` rejects a theme that breaks the schema or the
  contrast rules (§9.4), so a bad generated theme fails loudly at install
  instead of looking broken.

### 9.2 Units

- Lengths are **logical pixels**. At render time they are multiplied by the
  output's scale factor and **rounded to whole physical pixels**, so edges stay
  crisp at fractional scales.
- `stroke.hairline` is the exception: always exactly 1 physical pixel.
- Durations are milliseconds. Easing is a cubic Bézier `[x1, y1, x2, y2]`.

### 9.3 Schema (TOML)

File: `theme.toml` at the root of a theme package. Example values are the
proposed default dark theme ("graphite").

```toml
[meta]
name        = "graphite"
version     = "1.0.0"
schema      = 1                 # token schema version this theme targets
inherits    = "base"            # partial themes inherit everything else
appearance  = "dark"            # "dark" | "light"

[color.surface]                 # back to front
sunken      = "oklch(0.17 0.006 70)"
base        = "oklch(0.20 0.006 70)"
raised      = "oklch(0.24 0.006 70)"
overlay     = "oklch(0.27 0.006 70)"
backdrop    = "oklch(0.10 0.004 70 / 0.55)"   # dim behind spine, lens, command

[color.text]
primary     = "oklch(0.95 0.005 80)"
secondary   = "oklch(0.78 0.006 80)"
muted       = "oklch(0.62 0.006 80)"
inverse     = "oklch(0.18 0.006 70)"

[color.line]
hairline    = "oklch(0.32 0.006 70)"
strong      = "oklch(0.45 0.006 70)"

[color.task]                    # the 12-hue accent wheel
lightness   = 0.74
chroma      = 0.11
hues        = [25, 55, 85, 115, 145, 175, 205, 235, 265, 295, 325, 355]

[color.state]
ok          = "oklch(0.76 0.12 150)"
warn        = "oklch(0.80 0.13 85)"
error       = "oklch(0.68 0.17 28)"
info        = "oklch(0.76 0.09 235)"

[color.focus]
ring        = "task"            # "task" = use the current task's hue, or an oklch() value
selection   = "oklch(0.40 0.05 250 / 0.55)"

[color.data]                    # one hue family per metric in charts and meters
cpu         = "oklch(0.76 0.11 235)"
memory      = "oklch(0.76 0.11 295)"
disk        = "oklch(0.78 0.11 85)"
network     = "oklch(0.76 0.11 175)"

[color.derive]                  # how interaction states are computed from a role colour
hover_lightness   = 0.03        # added to L
pressed_lightness = -0.03
disabled_alpha    = 0.45

[type.family]
ui          = ["IBM Plex Sans", "fallback:sans"]
mono        = ["IBM Plex Mono", "fallback:mono"]

[type.scale]                    # name = [size_px, line_height_px, weight]
caption     = [11, 16, 450]
small       = [12, 16, 450]
body        = [13, 20, 400]
strong      = [13, 20, 600]
title       = [16, 24, 600]
heading     = [20, 28, 600]
display     = [28, 36, 500]
mono        = [13, 20, 400]

[type.features]
numbers     = ["tnum"]          # tabular figures wherever numbers update live

[space]                         # spacing scale; components use these names only
"0"  = 0
"1"  = 2
"2"  = 4
"3"  = 8
"4"  = 12
"5"  = 16
"6"  = 24
"7"  = 32
"8"  = 48

[radius]
none        = 0
small       = 4
medium      = 6                 # windows, panels, command surface
large       = 10
full        = 9999

[stroke]
hairline    = "1phys"           # exactly one physical pixel at any scale
focus       = 2                 # left-edge focus mark, focus rings

[layout]
window_gap      = 8
title_strip     = 28
rail_width      = 4
spine_width     = 240
command_width   = 640
log_drawer      = 0.33          # fraction of output height
grid_columns    = 12

[motion]
reduce          = false
quick           = 90            # hover, press
standard        = 140           # open/close surfaces, focus moves
slow            = 220           # task switch
ease_enter      = [0.0, 0.0, 0.2, 1.0]
ease_exit       = [0.4, 0.0, 1.0, 1.0]
ease_move       = [0.2, 0.0, 0.0, 1.0]

[icon]
grid            = 20            # system glyph grid, logical px
stroke          = 1.5
cap             = "round"
join            = "round"
corner          = 2
app_tile        = 64            # tile drawn by the system
app_glyph       = 40            # glyph area inside the tile

[wallpaper]
file            = "wallpapers/graphite.png"
focus           = [0.5, 0.4]    # focal point kept visible when cropping
dim             = 0.0           # optional extra darkening, 0..1

[cursor]
theme           = "cursors"     # folder in the package
size            = 24
```

### 9.4 Validation rules (`vros theme check`)

- Every key used by components must resolve (directly or through `inherits`).
- **Contrast**, using the WCAG 2.x contrast ratio:
  - `text.primary` and `text.secondary` on every `surface.*`: ≥ 4.5:1
  - `text.muted` on `surface.base` and `surface.raised`: ≥ 3:1
  - every task hue and `focus.ring` against `surface.base`: ≥ 3:1
  - `state.*` on `surface.base`: ≥ 3:1
- `type.scale` sizes ≥ 11 px; line heights ≥ size × 1.2.
- `motion` durations between 0 and 400 ms.
- Every referenced asset exists and meets §10.

---

## 10. Asset formats and sizes

All decoders are pure Rust (`png`, `zune-jpeg`, `resvg`/`usvg`, `ttf-parser`).

### 10.1 Wallpapers

| Property | Requirement |
|---|---|
| Format | PNG (8 or 16 bits per channel) or JPEG (baseline or progressive). QOI also accepted. |
| Colour space | sRGB. Images tagged with another ICC profile are converted to sRGB once, at install. |
| Minimum size | 3840 × 2160 |
| Recommended | 5120 × 2880, or matching the largest output's physical resolution |
| Aspect | Any; scaled to cover each output, cropped around `wallpaper.focus` |
| Max file size | 32 MiB |
| Variants | Optional `-light` / `-dark` pair, chosen by `meta.appearance` |

The UI never relies on the wallpaper for legibility: all system surfaces are
opaque, so any image works.

### 10.2 Icons

| Kind | Format | Grid | Rules |
|---|---|---|---|
| System glyphs | SVG, restricted subset | 20 × 20 logical px | Paths, strokes, fills, groups, transforms only. No text, filters, embedded images, scripts or CSS beyond presentation attributes. Single colour via `currentColor`. Stroke 1.5. |
| App glyphs | Same SVG subset | 40 × 40 inside a 64 × 64 tile | The app supplies the glyph only; the system draws the tile (shape from `radius`, colour from the app's task or a neutral surface) so every app icon is coherent with the theme. |
| Full-colour icons | PNG, sRGB, with alpha | Square, at least 256 px (1024 recommended) | Any system or app glyph may be a full-colour image instead of an SVG (Andre's choice for 0.1, see docs/plans/M13.md). The background is cut out (alpha); the system draws no tile behind it. Installed as 256 px RGBA QOI. State (running, stopped, limited) is shown as a small coloured badge drawn over the icon, not by tinting it. |

Icon packages are folders of `name.svg` or `name.png` files; names follow a fixed list
published with the schema (e.g. `process`, `task`, `network`, `audio`,
`display`, `storage`, `stop`, `pause`, `limit`, `pin`, `log`).

### 10.3 Fonts

OpenType (`.otf`) or TrueType (`.ttf`), static or variable. A theme must include
a font for `type.family.ui` and `type.family.mono`, or name fonts already
installed. Fonts must cover at least Latin-1; the system keeps a fallback chain
for other scripts. Font licenses must permit redistribution (e.g. SIL OFL), and
`vros theme check` records the license file found alongside.

### 10.4 Cursors

SVG (same subset as glyphs, two colours allowed) on a 24 × 24 grid, with the
hotspot declared in `cursors/cursors.toml`. Rendered at the output scale; no
pre-rendered sizes needed.

### 10.5 Sounds

None by default. If a theme adds them: WAV, PCM, 48 kHz, 16-bit, ≤ 1 s each,
mapped to named events in `sounds/sounds.toml`, and off unless the user turns
them on.

### 10.6 Theme package layout

```
graphite/
├── theme.toml
├── LICENSE              (licenses for all included assets)
├── wallpapers/
│   ├── graphite.png
│   └── graphite-light.png
├── icons/
│   ├── process.svg
│   └── …
├── fonts/
│   ├── IBMPlexSans-Variable.ttf
│   └── IBMPlexMono-Regular.ttf
└── cursors/
    ├── cursors.toml
    └── default.svg …
```

**For external generators:** a tool that produces a palette, wallpaper or icon
set only needs to emit a partial `theme.toml` (e.g. `[color.task] hues = [...]`
plus `[wallpaper]`), images meeting §10.1, and monochrome SVG glyphs meeting
§10.2. `vros theme check` tells it exactly which rule it broke.
