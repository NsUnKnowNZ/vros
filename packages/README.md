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

These two are the M14 exit test's packages.
