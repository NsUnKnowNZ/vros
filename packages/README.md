# Packages

Source trees of VROS packages (docs/plans/M14.md). Each directory is a
std program crate with a `package.toml` template: `[package]` (name,
version, description, license, source) and `[[app]]` entries (name,
description, image `bin/<crate>`, permissions). `cargo xtask package
packages/<name>` builds it for `x86_64-unknown-vros`, fills in `commit`
and `toolchain` and writes `build/packages/<name>-<version>.vpkg`.

- `hello`: prints a greeting and where it runs from; `hello net` tries
  the network, which it was not granted (the M14 exit test's denial).
- `notes`: keeps one-line notes in `notes.txt` in your home directory
  (permission `home`).

These two are the M14 exit test's packages. The everyday apps
(docs/plans/M16.md, docs/plans/apps-friendly.md) come with the system:
`cargo xtask run` puts them on the volume and the store installs them at
its first start. Those asking for `display` open a window (`vros run APP
[-- ARGS]` or Command), have a row of buttons for their main actions, take
the mouse and the wheel, and list their keys on `F1`:

- `edit` (display, home): a text editor. Click to place the cursor, type
  after `i`, `Ctrl+S` save, `Ctrl+Z`/`Ctrl+Y` undo and redo, `Ctrl+F`
  find, `Ctrl+C/X/V` copy, cut, paste a line, `Ctrl+Q` quit. The Vim keys
  stay: `i a o`, `Esc`, `h j k l w b 0 $ gg G`, `x dd yy p u Ctrl+R`, `/`,
  `:w [FILE]`, `:q`, `:wq`, `:e FILE`.
- `files` (display, home, control): the home directory. Click selects,
  double click or `Enter` opens (folders here, text in `edit`, pictures
  in `view`, `.html` in `web`), `Backspace` up, `/` filter, `n` folder,
  `f` file, `r` or `F2` rename, `c` copy, `d` or `Delete` delete (asks).
- `tools` (home): `ls cat head tail wc grep find cp mv rm mkdir touch du date`,
  one program with an `[[app]]` per command; `term` runs them by name.
- `view` (display, home): PNG, JPEG, GIF and QOI, all read by VROS's
  own decoders (`vros-codec`, `vros-qoi`); a photo is shown the way up
  its camera noted. The wheel or `+ -`
  zooms, a drag or `h j k l` moves, a double click or `0` fits, `n p`
  next and previous.
- `web` (display, network, home): a browser for HTTP and HTTPS pages and
  HTML files, laid out by VROS's own engine (`vros-html`, `vros-css`,
  `vros-layout`): pages' style sheets, tables, pictures, forms, links;
  no scripts yet. Click the
  address (or `o`, `Ctrl+L`) and type an address or words to search for;
  click links, or `f` then a link's letters; `Tab` through links and
  fields; Back/Forward buttons or `H`/`L`; `/` or `Ctrl+F` finds on the
  page; `Ctrl+D` bookmarks (shown on the start page). TLS 1.3 with
  `vros-tls` (X25519; ChaCha20-Poly1305, AES-128-GCM or AES-256-GCM, all
  written here); trusts Mozilla's roots in `ui/fetch/roots.bin`, made with `cargo
  xtask roots`, and any certificate in `certs/`. Its files in the home
  directory: `web/bookmarks.txt`, `web/search.txt` (another search
  address, `%s` for the words), `downloads/`.
