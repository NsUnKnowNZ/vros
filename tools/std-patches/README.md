# The VROS patch series for std

`cargo xtask sysroot` copies the pinned nightly's `rust-src` library to
`target/vros-std/library` and applies this directory to it
(ARCHITECTURE.md §9.2, Phase B). Every program built with std for
`x86_64-unknown-vros` uses that copy (`-Zbuild-std=std,panic_abort` with
`__CARGO_TESTS_ONLY_SRC_ROOT` pointing at it).

- `files/` holds new files only, at their place under `library/`: the
  `sys/*/vros.rs` platform modules, `sys/pal/vros/`, and `os/vros/`
  (`std::os::vros`). They forward to `vros-rt`, where the real work and
  nearly all the `unsafe` code are; what `unsafe` remains here is what
  std's internal interfaces require (the `_start` entry calling `main`,
  the allocator functions, rebuilding the boxed thread closure).
- `edits.txt` lists insertions into existing upstream files: the
  `target_os = "vros"` arms next to Motor OS's (`target_os = "motor"`),
  whose std port has the same shape, and the `vros-rt` dependency in
  `std/Cargo.toml`. Each insertion is placed before an anchor text that
  must occur exactly once, so a toolchain bump that moves the code makes
  `sysroot` fail instead of patching the wrong place.

Platform modules not listed (fs, net, pipe, process, ...) use std's
"unsupported" fallbacks until the milestone that needs them.
