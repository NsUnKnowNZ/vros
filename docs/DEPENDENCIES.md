# Dependencies

Third-party crates that end up in VROS itself (not host tools), with their
licenses and whether they contain `unsafe` code (ARCHITECTURE.md §3.2). Exact
versions are pinned in `Cargo.lock`. VROS is licensed MIT OR Apache-2.0; no code
has been copied from other projects.

## In the boot image

| Crate | Used by | License | Contains `unsafe` | Why |
|---|---|---|---|---|
| `uefi` 0.42 (+ `uefi-raw`, `uefi-macros`, `uguid`, `ucs2`, `ptr_meta`, `bitflags`, `bit_field`, `log`) | `vros-boot` | MIT OR Apache-2.0 (`ptr_meta`: MIT) | yes (FFI to firmware) | Safe wrappers for UEFI boot services; only runs before `ExitBootServices`. |
| `noto-sans-mono-bitmap` 0.4 | kernel console | crate MIT; glyph data from Noto Sans Mono, SIL Open Font License 1.1 | no | Pre-rasterized 16 px glyphs for the boot console. |

## Host tools only (`tools/xtask`)

| Crate | License | Why |
|---|---|---|
| `fatfs` 0.3 | MIT | Writes the FAT32 EFI system partition. |
| `png` 0.18 | MIT OR Apache-2.0 | Golden screenshots. |
| `sha2` 0.10 | MIT OR Apache-2.0 | Image hashes for the reproducibility check. |
