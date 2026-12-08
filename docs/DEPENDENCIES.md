# Dependencies

Third-party crates that end up in VROS itself (not host tools), with their
licenses and whether they contain `unsafe` code (ARCHITECTURE.md §3.2). Exact
versions are pinned in `Cargo.lock`. VROS is licensed MIT OR Apache-2.0; no code
has been copied from other projects.

## In the boot image

| Crate | Used by | License | Contains `unsafe` | Why |
|---|---|---|---|---|
| `uefi` 0.42 (+ `uefi-raw`, `uefi-macros`, `uguid`, `ucs2`, `ptr_meta`, `bitflags`, `bit_field`, `log`) | `vros-boot` | MIT OR Apache-2.0 (`ptr_meta`: MIT) | yes (FFI to firmware) | Safe wrappers for UEFI boot services; only runs before `ExitBootServices`. |
| `dlmalloc` 0.2.14 (+ `cfg-if`) | `vros-rt` (the user heap) | MIT OR Apache-2.0 | yes (an allocator) | Rust port of Doug Lea's malloc; the same crate and version std uses for wasm, so std's sysroot builds it from its own lockfile. VROS supplies the page source (memory objects mapped with `vm_map`). |
| `toml` 1.2 (+ `toml_parser`, `toml_datetime`, `serde_spanned`, `winnow`), `serde` 1.0 (+ `serde_core`, `serde_derive`) | `vros-manifest` (in `supervisor`, later `devmgr`) | MIT OR Apache-2.0 (`winnow`: MIT) | yes (`toml_parser` and `winnow`: unchecked UTF-8 slicing in the parser; `serde`: a few `str::from_utf8_unchecked`) | Parses the manifest (ARCHITECTURE.md §10.2): TOML with `deny_unknown_fields`, so a typo is an error. Built `no_std` + `alloc` with default features off (`toml`: `parse`, `serde`). The proc-macro crates (`serde_derive`, `syn`, `quote`, `proc-macro2`, `unicode-ident`) run only at build time. |
| `libm` 0.2 | `vros-tokens` (later the UI crates) | MIT | yes (unchecked indexing in some routines; inline assembly only on targets VROS does not use) | Pure-Rust port of musl's maths functions (`powf`, `sincosf`, `roundf`, `cbrtf`), which `no_std` code has no other source for. |
| `noto-sans-mono-bitmap` 0.4 | kernel console | crate MIT; glyph data from Noto Sans Mono, SIL Open Font License 1.1 | no | Pre-rasterized 16 px glyphs for the boot console. |

## Host tools only (`tools/xtask`)

| Crate | License | Why |
|---|---|---|
| `fatfs` 0.3 | MIT | Writes the FAT32 EFI system partition. |
| `png` 0.18 | MIT OR Apache-2.0 | Golden screenshots. |
| `sha2` 0.10 | MIT OR Apache-2.0 | Image hashes for the reproducibility check. |

## Test inputs only (M3 exit criterion)

The test suites of regex 1.13.2, serde_json 1.0.157, hashbrown 0.16.1 and
crossbeam-channel 0.5.17 (with their dev-dependencies, pinned in
`tools/crate-tests/locks/`) are built into `build/vros-m3.img` only, to
test the std port. Nothing in VROS depends on them. Six of their test-only
dependencies get small VROS ports (`tools/crate-tests/ports/`); see
`tools/crate-tests/README.md`.
