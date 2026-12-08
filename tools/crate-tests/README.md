# Crate test suites (M3 exit criterion)

`cargo xtask test --m3` builds the unit and integration tests of four
crates.io crates for `x86_64-unknown-vros`, puts them in the boot archive of
`build/vros-m3.img` with `m3exit` (64 threads, `mpsc`, `Instant`, `std::fs`),
and runs them in QEMU on 4 and on 1 vCPU. `runner` starts each test binary
with `-q`; libtest's panic=abort mode (`-Zpanic-abort-tests`) runs every test
in a child process through `std::process::Command`.

| Crate | Version | Source |
|---|---|---|
| regex | 1.13.2 | git tag `1.13.2` (commit `4226f214…`): the crates.io package leaves out `tests/fuzz/mod.rs`, so its integration tests do not build from it |
| serde_json | 1.0.157 | crates.io |
| hashbrown | 0.16.1 | crates.io |
| crossbeam-channel | 0.5.17 | crates.io |

The test code is not changed. What is adjusted, and why:

- **Lockfiles** (`locks/`): the packages' own `Cargo.lock`, plus the entries
  cargo adds for the patched crates below (and, for regex, for the other
  members of its git workspace). Builds use `--locked`. `VROS_RELOCK=1
  cargo xtask build --m3` rewrites them.
- **Ports of test-only dependencies** (`ports/<crate>-<version>/edits.txt`,
  same format as `tools/std-patches/edits.txt`), applied to a copy of the
  crates.io source and used through `[patch.crates-io]`:
  - `getrandom` 0.2.17, 0.3.4, 0.4.3: random bytes from std's `SystemRng`
    (the kernel's `random_get`).
  - `errno` 0.3.14, `signal-hook` 0.3.18, `signal-hook-registry` 1.4.8:
    empty on VROS (no errno, no signals). crossbeam-channel uses signal-hook
    only in an example, which is not built.
  - `atty` 0.2.14: nothing is a terminal on VROS.
  - `psm` 0.1.32: no stack switching on VROS, so no assembly and no C
    toolchain (stacker then just calls the closure).
- **Skipped** (libtest `--skip`, listed in `tools/xtask/src/crates.rs`):
  - serde_json `compiletest`: `ui` runs cargo and rustc through trybuild;
    VROS has no compiler.
  - serde_json `test`: `test_deserialize_from_stream` uses TCP; `std::net`
    comes with the network service.
  - hashbrown (unit tests): the three `test_catch_panic_clone_from*` tests,
    and crossbeam-channel `array`: `panic_on_drop`. They catch panics with
    `catch_unwind`; VROS programs abort on panic (ARCHITECTURE.md: panic =
    abort initially), so a caught panic ends the test process instead.
- **Not run**: doctests (they are compiled by rustdoc at test time).

These ports are test scaffolding; VROS support in these crates belongs
upstream, later.
