# Development setup

VROS builds and runs on **Windows** (the main development machine) and on
Linux (CI). There is no Nix and no shell scripting: everything goes through
`cargo xtask`, a Rust program in `tools/xtask`.

## Windows

1. **Rust:** install [rustup](https://rustup.rs). The first `cargo` command in
   the repository installs the pinned nightly from `rust-toolchain.toml`
   (with `rust-src`, `clippy`, `rustfmt`, `llvm-tools` and the UEFI and
   bare-metal targets).
2. **QEMU:** the version CI uses is QEMU from MSYS2. Install MSYS2
   (<https://www.msys2.org/>), then run `pacman -S mingw-w64-ucrt-x86_64-qemu`
   in the UCRT64 shell. `xtask` finds QEMU in `C:\msys64\ucrt64\bin`
   (also `clang64`, `mingw64`, `C:\Program Files\qemu`, then `PATH`; set
   `VROS_QEMU` to override) and the OVMF firmware (`ucrt64\share\qemu\edk2-x86_64-code.fd` and
   `edk2-i386-vars.fd`) next to it. The QEMU for Windows installer
   (<https://qemu.weilnetz.de/w64/>, also packaged by Chocolatey and winget)
   is still found automatically at `C:\Program Files\qemu`, but its
   2026-12-05 build (Chocolatey `qemu` 2026.12.5) hung at start-up on the CI
   runner, even for `--version`; if `cargo xtask test` waits forever for the
   serial port, switch to the MSYS2 build.
3. **Acceleration (optional, currently off by default):** on Windows `xtask`
   uses software emulation (TCG), which runs the M1 test in about 4 s. WHPX
   is opt-in with `VROS_ACCEL=whpx` after enabling the Windows feature
   "Windows Hypervisor Platform". On the reference dev PC (Ryzen 7 8700G,
   Windows build 26300, QEMU 10.1.0 from MSYS2) WHPX crashes inside the
   OVMF firmware ("WHPX: Failed to emulate MMIO access"), with `-cpu max` or
   `qemu64` and with `kernel-irqchip=off` alike, before VROS starts.
4. **git**, to clone the repository.

## Linux

Install rustup, `qemu-system-x86` and `ovmf` (Debian/Ubuntu package names).
KVM is used automatically when `/dev/kvm` is accessible.

## The browser as a normal program

`web` is one program with two windows to draw in: the shell's inside
VROS, and (since 2026-12-10) a normal window on Windows, Linux and macOS,
which is where the browser is developed and tried first.

```
cargo run --release -p web                       # the start page
cargo run --release -p web -- https://example.com
cargo run --release -p web -- D:\pages\a.html     # a file
```

The first build takes a few minutes (it also builds `winit`); after that
`target\release\web.exe` starts by itself. Keys are the same as inside
VROS (`F1` lists them; `Ctrl+L` or a click for the address, `Ctrl+Q` to
close).

| What | Where, outside VROS |
|---|---|
| Bookmarks, the search setting | `web\bookmarks.txt` and `web\search.txt` in the browser's folder: `%APPDATA%\vros-browser` on Windows, `~/Library/Application Support/vros-browser` on macOS, `$XDG_DATA_HOME/vros-browser` or `~/.local/share/vros-browser` on Linux. `VROS_BROWSER_HOME` names another folder. |
| Extra trusted certificates | `certs/` in that folder (DER or PEM), beside the built-in Mozilla roots. |
| Downloads | The user's `Downloads` folder. |
| Proxy | `HTTPS_PROXY` (an HTTP proxy that does `CONNECT`; `user:password@` in it is sent as Basic) and `NO_PROXY`. Plain `http://` pages go directly. |
| Clipboard | Through the desktop's own programs: `clip` and PowerShell's `Get-Clipboard` on Windows, `pbcopy`/`pbpaste` on macOS, `wl-copy`/`wl-paste`, `xclip` or `xsel` on Linux. Without one, copy and paste work inside the browser only. |
| Random numbers for TLS | See `ui/fetch/src/place.rs`: `/dev/urandom` where there is one, and the keys std draws from the system's generator for each thread's `RandomState`, through SHA-512. No dependency and no `unsafe`; a direct call of the system's generator would need one of the two (an ask-first item). |

On Linux under X11 it needs `libxkbcommon-x11`, as `shell-host` does.
The log lines `web` prints (`web: loaded ...`) appear in the terminal.

## Commands

| Command | What it does |
|---|---|
| `cargo xtask build` | Builds `build/vros.img` (64 MiB GPT disk with a FAT32 EFI system partition) and prints its SHA-256. |
| `cargo xtask run` | Builds and boots VROS in a QEMU window. Serial output appears in the terminal. The window grabs the keyboard while the pointer is over it (QEMU GTK `grab-on-hover`), so `Super` combinations such as `Super+W` (close) and `Super+Space` (Command) reach VROS instead of the host; move the pointer out, or press `Ctrl+Alt+G`, to give the keyboard back. `VROS_DISPLAY` replaces the `-display` value. `--size 2560x1440` starts the window (the display VROS sees) at that size instead of 1920x1080; inside VROS the size and the refresh rate are the setting `display 0 mode` (type "resolution" in Command). The everyday apps (`edit`, `files`, `tools`, `view`, `web`) come with it: `run` builds them and puts them in `system/bundled` of `build/volume.img` when they changed, and the store installs them as VROS starts (a few seconds at that one start; `--no-apps` skips this). Open them from Command by name. |
| `cargo xtask run --apps` | As `cargo xtask run`, and also attaches a USB stick holding the same apps as a package repository (`build/apps-stick.img`, mounted as `/media/stick`), for trying `vros install NAME --from /media/stick/repo --unsigned` and `vros approve` by hand. Not needed to get the apps. |
| `cargo xtask test` | Builds the test images and runs the exit tests of M1 and M2 headless: the boot test, the kernel and user suites on 1 and 4 vCPUs, and two 60 s idle measurements, and (M3) the std program `stdcheck` on 1 and 4 vCPUs (about 4 minutes in all). Writes `build/test-report.txt`, `build/suite-smp*-report.txt`, `build/idle-smp*-report.txt`, `build/std-smp*-report.txt`, `build/footprint.md` and `build/screen.png`. |
| `cargo xtask test --std` | Only the std check (`build/vros-std.img`). |
| `cargo xtask test --m3` | The M3 exit criterion: builds the regex, serde_json, hashbrown and crossbeam-channel test suites and `m3exit` into `build/vros-m3.img` and runs them on 4 and 1 vCPUs (needs network and `git` the first time; see `tools/crate-tests/README.md`). Writes `build/m3-smp*-report.txt`. About 7 minutes under TCG after the first build. |
| `cargo xtask test --m4` | The M4 checks (supervisor, devmgr, drivers) on `build/vros-m4.img`, 4 and 1 vCPUs. |
| `cargo xtask test --m5` | The M5 checks: the shell's golden screenshots at scale 1.0 and 1.5 (`tests/golden/shell-*.png`; add `--bless` to replace them), then `build/vros-m5.img`: composition checked pixel by pixel and a 60 s animation with the compositor's frame times. Writes `build/m5-*-report.txt`. |
| `cargo xtask test --m6` … `--m12` | Each milestone's exit test (input and Command, transparency tools, storage, networking, audio, USB, displays); `--bless` replaces the golden screens of M5–M7, M11, M12 and M13. |
| `cargo xtask test --m13` | The M13 checks: themes from a USB stick (`vros theme check/install/list/use`), settings kept over a restart, and term and settings in graphite and paper against `tests/golden/m13-*-tools.png`. |
| `cargo xtask test --m14` | The M14 checks (docs/plans/M14.md): packages from a USB repository installed, approved, run, upgraded and rolled back over six boots; bad signature and tampered package refused; fall-back after two starts that never became good; 30 boots killed during a change (`VROS_M14_KILLS=N` for fewer; `VROS_M14_ONLY=1` for boot 1 alone). |
| `cargo xtask test --m16` | The M16 checks (docs/plans/M16.md): `edit`, `files`, `tools`, `view` and `web` installed from a USB repository and driven with keys in one boot; `web` reads pages from a small HTTP server the test runs on the host, and over HTTPS from `openssl s_server` when the host has `openssl` (skipped otherwise); `VROS_M16_INTERNET=1` also loads `https://example.com`. Screens in `build/m16-*.png`. |
| `cargo xtask test --m17` | The M17 checks (docs/plans/M17.md) in two boots: the clipboard between `edit`, Command, `web` and `term`; `vros clock` against the host's time; a notification card that shows and goes, and `web`'s note after a slow page; a password set with `vros password`, `Super+Escape`, a wrong and the right password (golden `m17-lock`), the idle lock; the second boot starts locked. Screens in `build/m17-*.png`. `VROS_M17_ONLY=install` only times the five-app install from the stick. |
| `cargo xtask test --m18` | The M18 checks (docs/plans/M18.md) in two boots on a fresh volume: the welcome lines at the first start; holding `Super` shows every key (golden `m18-keys`: the keys card, everything else on the screen is live and blanked) and leaves the welcome up; a letter puts it away and finds actions and settings by name; `vros welcome`; the action "keys"; task 2 limited to one process refuses a second `term`, and the notice names the limit and the command that raises it; `vros proc limit --memory` answers the counts; `vros display 0 mode 1280x720@30` sets the mode and `vros display` lists every size with its rates; the second boot shows no welcome and sets the kept mode again; a third boot on a new volume with the everyday apps starts every app by its name and closes each with its key (`Ctrl+Q`, or `Super+W` for the tools). Screen in `build/m18-welcome.png`. |
| `cargo xtask test --random [--seed S] [--minutes N]` | The desktop used at random (docs/plans/M18.md §8): one boot with the everyday apps; apps opened, text typed, `Super` keys, clicks and harmless `vros` lines from a seed, for N minutes (4 by default) in two halves, plus about five minutes of start-up and measuring. Checks: no hang (the shell reaches a known state every eight bursts), no fault, panic or restart, every service still there, every refusal with its reason, memory after the second half within 2 MiB of after the first (everything closed both times), no key lost. It prints the seed and the line that replays the run; the bursts are in `build/random-bursts.txt`, the report in `build/random-report.txt`. |
| `cargo xtask fuzz [TARGET...] [--seconds N] [--seed S]` | Broken input for the readers that take bytes from outside (docs/plans/M18.md §3): `html` (the tree builder, then CSS and layout of what it built), `codec` (PNG and JPEG pictures, gzip, zlib and deflate data, from the files in `shared/codec/tests/data`), `vp9` (video frames, from the clips in `shared/vp9/tests/data`), `webm` (WebM files pushed to the reader in pieces, from the files in `shared/media/tests/data`), `tls`, `fat`, `vrfs`, `pkg` (`--list` describes them), 20 s each by default, from a seed it prints. A reader may refuse its input; a panic, a crash, a case over 5 s or a runaway allocation is a failure, with the input kept in `build/fuzz/`. `cargo xtask fuzz --replay FILE` runs one kept input again. |
| `cargo xtask test --apps` | The friendlier-apps checks (docs/plans/apps-friendly.md) in two boots, with no stick and no install command: the store installs the bundled apps at its first start; in `web` a click follows a link, the wheel scrolls (virtio tablet, then USB tablet), a form is filled and sent, a cookie comes back, a picture arrives over the page's connection, a `gzip` answer is read; `vros remove view` stays removed at the next start. Screens in `build/apps-*.png`. |
| `cargo xtask test --browser [--bless]` | The browser's own engine (docs/plans/browser.md, stages B1 and B2) in one boot: a server on the host hands out the eleven pages in `tests/pages/` (the last shows the JPEG and PNG pictures of `shared/codec/tests/data`), `web` opens each, and the screen is held to `tests/golden/b1-*.png` (the toolbar and the status row are live and blanked); also that linked style sheets and `@import`s are fetched. `--bless` writes the golden screens: look at each before committing them. Screens in `build/b1-*.ppm`. |
| `cargo xtask roots <cacert.pem>` | Writes `ui/fetch/roots.bin` (the roots `web` trusts, through `vros-fetch`) from a PEM bundle of Mozilla's root list (`certifi`'s or curl's `cacert.pem`). |
| `cargo xtask test --m15` | The M15 checks (docs/plans/M15.md): `vros-base` from a USB repository started from the store, upgraded and rolled back across restarts; fall-back after two failed starts (init cannot start; shell never good); the boot menu (Space held) starting generation 0; a changed byte in the stored base refused; 30 boots killed during base changes (`VROS_M15_KILLS=N` for fewer; `VROS_M15_ONLY=kills` for the kills alone, on the last volume). |
| `cargo xtask package <dir>...` | Builds a package (`packages/<name>`: a std program crate and its `package.toml` template) into `build/packages/<name>-<version>.vpkg`. |
| `cargo xtask sign-index <dir> [--key F]` | Writes `index.toml` and `index.sig` (Ed25519) for the `*.vpkg` files in `<dir>`; the default key is the public test key `tools/m14/test-repo.key`. |
| `cargo xtask package-base` | Builds the base system package (`system/base.toml`; kernel, init and boot archive of the default image) into `build/packages/vros-base-<version>.vpkg`. |
| `cargo xtask media-check [--bless] [--made FIRST LAST] [--frames N] [--keep SEED...]` | The video decoder against the reference decoder (docs/plans/media.md): every clip in `shared/vp9/tests/data` is decoded by `vros-vp9` and by libvpx through the `ffmpeg` on this machine (`VROS_FFMPEG` names another; it is a tool beside the build, like QEMU), and every sample of every picture must be the same. `--bless` writes `expected.txt` there from libvpx's pictures, which the crate's own tests (`cargo test -p vros-vp9`, part of `cargo xtask lint`) hold to without FFmpeg. `--made 1 200` compares the two decoders on 200 streams made up by the crate's stream writer, which reach the parts of the format the reference encoder never uses; `--keep SEED` adds such a stream to the test data. The WebM reader is checked in the same run: every file in `shared/media/tests/data` must give the same packets from `vros-media` as from `ffprobe` (`VROS_FFPROBE` names another), and its video, read by `vros-media` and decoded by `vros-vp9`, the pictures FFmpeg shows; `--bless` writes that folder's `expected.txt`. `cargo xtask media-check FILE.webm...` checks the named files that way and nothing else. |
| `cargo xtask serve <dir> [--port N]` | Serves a repository folder over plain HTTP for `vros install NAME --from http://<host>:<port>/`. |
| `cargo xtask test --metrics` | Every ARCHITECTURE.md §12 footprint metric on the default desktop image (`build/metrics-report.txt`); targets enforced only with KVM. |
| `cargo xtask test --all` | Every exit test (M1–M13) and the metrics run, one after another, with one report (`build/acceptance.txt`). About 90 minutes with KVM. |
| `cargo xtask soak [--hours H \| --minutes M]` | The soak: the desktop with two outputs, a volume and sound runs a scripted session over and over (default 3 hours); checks no restarts, the same services at the end, RAM growth under 1% after the first third (`build/soak-report.txt`). |
| `cargo xtask shell-host [--scale 1.5] [--size 1920x1080]` | The shell in a window on this machine (`platform-host`: winit and softbuffer, never in an image). Its frame is the same as in VROS: a test compares it with the golden screenshots. On Linux under X11 it needs `libxkbcommon-x11`. |
| `cargo xtask theme-check [DIR]` | Checks a theme (`DIR/theme.toml`, default `system/themes/graphite`) against DESIGN.md §9.4. |
| `cargo xtask sysroot` | Prepares the patched std sources in `target/vros-std/library` (also done on demand by the commands above). The first std build downloads std's own dependencies from crates.io. |
| `cargo xtask test --bless` | Same, but replaces the golden screenshot in `tests/golden/` (look at it before committing). |
| `cargo xtask repro` | Builds the test image twice from empty target directories and checks the two are identical. |
| `cargo xtask lint` | The unsafe-code gate (`unsafe-allowlist.toml`), the dependency-tree check (no host-only crate in an image crate's tree, nor in a package app's tree when it is built for VROS), clippy with warnings as errors on every target, the apps' keys (each everyday app's `F1` table has `F1` and `Ctrl+Q`, and a chord means the same in every app that lists it), and the host unit tests. |

Environment overrides: `VROS_QEMU`, `VROS_OVMF_CODE`, `VROS_OVMF_VARS`,
`VROS_ACCEL`, `VROS_QEMU_CPU`, `VROS_DISPLAY`, `VROS_TEST_TIMEOUT` (seconds, default 30),
`VROS_M4_TIMEOUT`, `VROS_M5_TIMEOUT` (extra seconds for those runs).

## Host tools that are not Rust

These run only on the development machine or in CI, never in VROS:
QEMU (C), git, and the LLVM inside the Rust toolchain. The firmware QEMU runs
inside the virtual machine is tracked in `NON_RUST.md`.
