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

These two are the M14 exit test's packages. The M16 everyday apps
(docs/plans/M16.md); those asking for `display` open a window
(`vros run APP [-- ARGS]` or Command):

- `edit` (display, home): a modal text editor. `i a o` insert, `Esc`
  back, `h j k l w b 0 $ gg G` move, `x dd yy p u Ctrl+R`, `/` search,
  `:w [FILE]`, `:q`, `:wq`, `:e FILE`.
- `files` (display, home, control): the home directory. `j k` move,
  `Enter` open (folders here, text in `edit`, pictures in `view`),
  `Backspace` up, `/` filter, `n` folder, `f` file, `r` rename, `c` copy,
  `d` delete.
- `tools` (home): `ls cat head tail wc grep find cp mv rm mkdir touch du date`,
  one program with an `[[app]]` per command; `term` runs them by name.
- `view` (display, home): PNG, JPEG and QOI. `n p` next and previous,
  `+ -` zoom, `0` fit, `h j k l` move.
- `web` (display, network, home): HTTP and HTTPS pages and HTML files
  (TLS 1.3 with `vros-tls`; trusts Mozilla's roots in `roots.bin`, made
  with `cargo xtask roots`, and any certificate in `certs/`). `o`
  or `Ctrl+L` address, `f` then a link's letters, `H` back, `L` forward,
  `r` reload, `j k Space b g G` scroll.
