# Plan: friendlier apps and browser

Asked for on 2026-12-10: "improve the current apps, make it easier and more
user friendly to reach them and interact with them and even improve the
browser". The M16 apps were keyboard only, with Vim-style keys nobody was
told about, and were not in the default image. This plan pulls forward the
parts of the roadmap that answer that (from M18: preinstalled apps, every
main action reachable with the mouse; from M25: pictures, forms, cookies)
and leaves the rest where it is. The hold-Super overlay, the welcome card,
Command finding settings and files, and the key-consistency test stay with
M18.

No new service, no kernel change, no new crate in the lock file.

## What changes

### 1. The mouse reaches apps

Until now the shell used the pointer only for its own surfaces: a click
focused a window and nothing went to the app. There was no wheel at all.

- **Wheel events.** `vros_input::Event` and `inputproto::Record` gain a
  `delta` byte and the usage `USAGE_WHEEL` (0x38, page Generic Desktop).
  `input-virtio` turns `EV_REL`/`REL_WHEEL` (and the gear buttons older QEMU
  sends) into it; `input-service` passes it on; `vros-ui` gets
  `Event::Scroll { dy }` (positive: away from the user), on VROS and in the
  host window.
- **`appproto::POINTER = 8`** (shell to app), 16 bytes: kind (`MOVE`,
  `DOWN`, `UP`, `WHEEL`, `LEAVE`), button, modifiers, x, y (pixels in the
  window's content), dy. The shell sends it to the window under the
  pointer; a button held keeps going to the window it went down in; a
  window the pointer leaves is told. Nothing is sent while the screen is
  locked, the Lens or Command is open, or the pointer is over a drawer.
- **`vros-app`** turns it into `Input::Pointer` (with double clicks), joins
  runs of moves and wheel notches, and adds a `Waker` so a thread can wake
  the window's loop.

### 2. The same few controls in every app (`vros-app::widgets`)

`Buttons` (a toolbar, or any clickable spot), `Field` (a line of text with a
caret, Ctrl+V), `help_card` (F1 in every app: its keys and what the mouse
does), `scrollbar`. `vros-app::picture` (feature `pictures`) decodes PNG,
JPEG, QOI and GIF for `view`, `files` and `web`.

### 3. The apps

| App | Before | Now |
|---|---|---|
| `view` | keys only | toolbar (Previous, Next, Zoom, Fit, Full size), wheel zooms, drag moves, double click fits, GIF, F1 |
| `files` | keys only | toolbar (Up, Open, New folder, New file, Rename, Copy, Delete), click selects, double click opens, wheel, small pictures beside picture files, `.html` opens in `web`, F1 |
| `edit` | Vim keys only | stays Vim-style, and gains what people try first: click puts the cursor, wheel scrolls, Ctrl+S saves, Ctrl+Z/Y, Ctrl+F, Ctrl+C/X/V, Ctrl+Q, a toolbar (Save, Open, Find, Undo, Redo), F1 |
| `web` | text and links, keys only | see below |

Every key the M16 and M17 tests use still does what it did.

### 4. The browser

- **Window:** toolbar (Back, Forward, Reload/Stop, Start), an address field
  to click and type in (words without a dot search the web), Bookmark, a
  line at the foot that shows where a link goes, a scroll bar, F1.
- **Start page** (`about:start`): a search box and the bookmarks
  (`web/bookmarks.txt` in the home directory). The search address is
  `https://html.duckduckgo.com/html/?q=%s` unless `web/search.txt` holds
  another.
- **Pages:** tables, pictures (PNG, JPEG, GIF; fetched after the text
  shows), forms (text, password, checkbox, radio, select, submit; GET and
  POST), links within a page (`#name`), `<base>`, `<meta refresh>`,
  `display: none` and `hidden` honoured, Latin-1 pages.
- **Network:** connections kept open and used again, `gzip`, cookies (kept
  for the run, not written to disk), redirects after POST, files `web`
  cannot show saved to `downloads/`.
- **Reading:** find on the page (`/` or Ctrl+F), Tab through links and
  fields, Back shows the page it kept (no second load).
- Loading runs in a thread, so the window answers while a page comes.

Not in this plan: scripts (R3), CSS beyond hiding, cookies on disk, tabs,
file uploads, `<select>` as a drop-down list (it steps through its options).

### 5. Apps there from the first start (R12)

See "Preinstalled apps" below.

## Preinstalled apps

The five packages (`edit`, `files`, `tools`, `view`, `web`) are put on the
**volume**, not in the boot archive: the archive stays in memory for as long
as the system runs, and 12 MB there would raise memory in use by a sixth.

- `cargo xtask run` builds them and writes them with an `index.toml` into
  `system/bundled/` of `build/volume.img` (only when they differ from what
  is there). On real hardware the installer does the same.
- `/volume/system` is the store's: no app can write there. So what is in
  `system/bundled` was put there by whoever made the disk, and the store
  treats it as the system's own, like the boot partition.
- At its start the store reads `system/bundled/index.toml`. A name it has
  not offered before joins the system's configuration (names offered are
  kept in `system/bundled/offered`, so an app the user removed stays
  removed). A bundled package that is installed in an older version, in
  another build of the same version, or unsigned by hand, is moved to
  the system's. The change is one new generation, so `vros rollback` undoes it.
- Test images get no bundle unless the test asks, so generation numbers in
  the M14 to M17 tests are what they were.

**Decision (Andre, 2026-12-10 11:19 UTC): "Ready from the first start".**
Asked whether apps that ship with the image may use their permissions
without the key press every other package needs, he chose that they come
with the image and have their permissions at once, like the system's own
programs; `vros remove` still takes them out. This is a change to the rule
that every package permission is approved with a key press (M14), limited
to what is in `system/bundled`. The other options were "ask once at the
first start" and "keep installing by hand".

## Tests

- Host: `vros-shell` (pointer reaches the app under it, nothing while
  locked), `vros-editor`, `vros-html` (tables, forms, pictures, cookies,
  kept connections).
- QEMU: `cargo xtask test --apps` (new): bundled apps are there at the
  first start without a command; a click follows a link; the wheel scrolls;
  a form is sent and the cookie comes back; a picture and a gzip page load
  over one kept connection. `--m16` and `--m17` as before.

## Status

See docs/PROGRESS.md.
