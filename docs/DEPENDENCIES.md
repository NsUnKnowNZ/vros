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
| `rustybuzz` 0.20 (+ `ttf-parser` 0.25, `unicode-script`, `unicode-ccc`, `unicode-bidi-mirroring`, `unicode-properties`, `smallvec`, `bytemuck`, `bitflags`, `core_maths`, `log`) | `vros-text` (UI text shaping) | MIT (`ttf-parser`, `smallvec`, `bitflags`, `unicode-*`: MIT OR Apache-2.0; `bytemuck`: Zlib OR Apache-2.0 OR MIT; `unicode-properties` data: Unicode-3.0) | yes (`rustybuzz`: unchecked indexing and byte casts in the shaper; `bytemuck`: casts; `smallvec`: its storage) | Pure-Rust port of HarfBuzz (ARCHITECTURE.md §14): OpenType shaping, kerning, ligatures and features such as `tnum`. Built `no_std`. |
| `swash` 0.2 (+ `skrifa` 0.44, `read-fonts`, `font-types`, `zeno`, `yazi`, `once_cell`) | `vros-text` (glyph rasterising) | Apache-2.0 OR MIT (`skrifa`, `read-fonts`, `font-types`: MIT OR Apache-2.0) | yes (`swash`: a cache and byte reads; `font-types`, `zeno`: a few casts) | Scales glyph outlines (including variable-font axes) and rasterises them to coverage masks. Chosen over `fontdue`, which has no variable-font support (IBM Plex Sans ships as one variable font). Built `no_std` with `libm`; hinting off. |
| `ed25519-dalek` 3.0 (+ `curve25519-dalek` 5.1, `ed25519`, `signature`, `sha2` 0.11, `digest`, `block-buffer`, `crypto-common`, `hybrid-array`, `typenum`, `subtle`, `cpufeatures`, `cfg-if`) | `vros-pkg` (the `store` service, M14) | BSD-3-Clause (`ed25519-dalek`, `curve25519-dalek`, `subtle`); the rest MIT OR Apache-2.0 | yes (`curve25519-dalek`: SIMD field arithmetic behind runtime CPU detection; `sha2`: SIMD compression; `cpufeatures`: `cpuid`; `hybrid-array`, `block-buffer`: array casts) | Verifies the Ed25519 signature on a repository index (`index.sig`, M14 decision D3) with `verify_strict` (rejects small-order keys and non-canonical signatures). Built `no_std` with default features off; checked against RFC 8032 test 1. The proc-macro `curve25519-dalek-derive` runs only at build time. Signing (`sign_index`) runs only in `cargo xtask sign-index` on the development machine. |
| `argon2` 0.6 (+ `blake2` 0.11, `base64ct`, `ctutils`, `cmov`; shares `digest`, `block-buffer`, `crypto-common`, `hybrid-array`, `typenum`, `cpufeatures` with the row above) | `vros-password` (the shell, M17) | MIT OR Apache-2.0 | yes (`argon2`: block casts and AVX2 behind runtime CPU detection; `blake2`: SIMD compression; `cmov`: inline assembly for constant-time moves; `base64ct`: one unchecked UTF-8 conversion) | Argon2id for the lock password (M17 decision L1, Andre's choice over a PBKDF2 written here). Built `no_std` with default features off and `alloc` only, so `password-hash`, `getrandom` and `rayon` are not built (`password-hash` still appears in `Cargo.lock`); the record on the volume is VROS's own text file. Checked against the reference implementation's Argon2id vector. |
| `noto-sans-mono-bitmap` 0.4 | kernel console | crate MIT; glyph data from Noto Sans Mono, SIL Open Font License 1.1 | no | Pre-rasterized 16 px glyphs for the boot console. |

## In the app packages (on the volume, not in the boot image)

The apps in `packages/` are std programs built by `cargo xtask package`.
Beside the crates above (text shaping, TOML) they build nothing from
outside the repository. Until stage B2 of docs/plans/browser.md the ones
that show pictures built `png` and `zune-jpeg`, and `web` built
`miniz_oxide` for gzip; since then:

- PNG and JPEG pictures, and inflate with its gzip and zlib wrappers,
  are VROS's own (`vros-codec`, `shared/codec`). QOI and GIF were
  already (`vros-qoi`, `vros-app`'s `picture.rs`).
- HTML, CSS, page layout, HTTP, cookies, forms and TLS are VROS's own
  (`vros-html`, `vros-css`, `vros-layout`, `vros-tls`; the connections
  themselves are in `vros-fetch`, which `web` shares with the video
  player to come). `vros-tls` has
  its own SHA-2, X25519 and AES-GCM and builds no outside crate (`sha2`
  and `curve25519-dalek` stay in the system for `ed25519-dalek`, the
  store's signature check).

`cargo tree -p web` names no decoder and no crypto crate. One deflate
reader from outside is still in every program that draws text: `yazi`,
which `swash` uses to open packed fonts; it belongs to text shaping, not
to the browser's path.

The three crates the apps gave up are still built in two places:

| Crate | Still used by | License | Contains `unsafe` | Why |
|---|---|---|---|---|
| `png` 0.18 (+ `fdeflate`, `flate2`, `miniz_oxide` 0.8 and 0.9, `adler2`, `simd-adler32`, `crc32fast`, `bitflags`) | `vros-theme` (the `theme` program: `vros theme install` turns a theme's PNG wallpapers and icons into QOI); `vros-codec`'s tests | MIT OR Apache-2.0 (`miniz_oxide`: MIT OR Zlib OR Apache-2.0; `adler2`: 0BSD OR MIT OR Apache-2.0; `simd-adler32`: MIT) | `png`, `fdeflate`, `miniz_oxide`, `adler2`: none (`forbid(unsafe_code)`); `simd-adler32`, `crc32fast`, `flate2`: yes (SIMD checksums, buffer handling) | In `vros-theme`: PNG pictures of a theme. In `vros-codec`: a dev-dependency only, the partner every test picture is compared with; no program is built with it. `vros-theme` can move to `vros-codec` too; that is not done yet. |
| `zune-jpeg` 0.5 (+ `zune-core`) | `vros-theme` (JPEG wallpapers); `vros-codec`'s tests | MIT OR Apache-2.0 OR Zlib | yes (SIMD colour conversion and IDCT behind CPU detection) | As above. |

## Fonts (data, not code)

| Font | Files | License | Source | Why |
|---|---|---|---|---|
| IBM Plex Sans (variable, roman) 1.0.0 | `assets/fonts/IBMPlexSans-Variable.ttf` (553 KB) | SIL Open Font License 1.1 (`assets/fonts/OFL.txt`) | npm `@ibm/plex-sans-variable` 1.0.0 | UI typeface (DESIGN.md §7, §10.3); one file covers weights 100-700, so the type scale's 400, 450, 500 and 600 need no extra files. |
| IBM Plex Mono Regular 2.005 | `assets/fonts/IBMPlexMono-Regular.ttf` (173 KB) | SIL Open Font License 1.1 | github.com/IBM/plex `packages/plex-mono/fonts/complete/ttf` | Monospace face for code, terminal and numbers. |

## Host tools only (`tools/xtask`, `ui/platform-host`, `tools/shell-host`), and the desktop build of the apps

`cargo xtask lint` checks that no crate built into an image has any of
`platform-host`, `shell-host`, `winit`, `softbuffer` or `xtask` in its
dependency tree (any target).

Since 2026-12-10 `vros-app` (the package apps' window) has a second back
end for a normal desktop, so the browser runs as a Windows, Linux or
macOS program (docs/DEV_SETUP.md, "The browser as a normal program"). It
uses the same `winit` and `softbuffer` as `platform-host`, as
dependencies for `cfg(not(target_os = "vros"))` only; lint checks that a
package app built for VROS has neither in its tree. Nothing else was
added for the desktop build: random numbers, the clipboard and the proxy
are done with std alone.

| Crate | License | Why |
|---|---|---|
| `fatfs` 0.3 | MIT | Writes the FAT32 EFI system partition. |
| `png` 0.18 | MIT OR Apache-2.0 | Golden screenshots (xtask), `shell-host --headless`. |
| `winit` 0.30 (+ its platform crates: `x11rb`/`x11-dl`, `wayland-*`, `windows-sys`, `objc2-*`, ...) | Apache-2.0 (most dependencies MIT OR Apache-2.0) | `platform-host`: a window and keyboard events on Windows, Linux (X11, Wayland) and macOS (M5 step 9). X11 and Wayland libraries are loaded at run time, so building needs no system packages; running under X11 needs `libxkbcommon-x11`. |
| `softbuffer` 0.4 | MIT OR Apache-2.0 | `platform-host`: shows the composed frame in the window from the CPU, no GPU API. |
| `sha2` 0.10 | MIT OR Apache-2.0 | Image hashes for the reproducibility check. |

## Test inputs only (M3 exit criterion)

The test suites of regex 1.13.2, serde_json 1.0.157, hashbrown 0.16.1 and
crossbeam-channel 0.5.17 (with their dev-dependencies, pinned in
`tools/crate-tests/locks/`) are built into `build/vros-m3.img` only, to
test the std port. Nothing in VROS depends on them. Six of their test-only
dependencies get small VROS ports (`tools/crate-tests/ports/`); see
`tools/crate-tests/README.md`.
