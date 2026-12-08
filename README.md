# VROS

A new x86_64 operating system written entirely in Rust, from the UEFI
bootloader up. Nothing runs unless you chose it, every process is visible and
controllable, and the system explains itself.

Status: Milestone 1 (first boot and first process). See
[docs/PROGRESS.md](docs/PROGRESS.md) for what is verified, and
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/DESIGN.md](docs/DESIGN.md)
and [docs/ROADMAP.md](docs/ROADMAP.md) for the plan.

## Try it

See [docs/DEV_SETUP.md](docs/DEV_SETUP.md). With rustup and QEMU installed:

```text
cargo xtask run     # boot VROS in a QEMU window
cargo xtask test    # run the current milestone's exit test
```

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
