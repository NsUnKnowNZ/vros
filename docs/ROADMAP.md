# VROS Roadmap

Status: M0 to M16 approved 2026-12-08. The daily driver plan (release 0.2:
M17 to M25, H0 to H4, S1) and the developer plan (release 0.3: M26 to M28,
S2, S3, H5, H6) approved 2026-12-10 with decisions R1 to R19 as recommended
(listed at the end). Order set by Andre 2026-12-10: every software
milestone (M17 to M28, S1 to S3) first, then the 3 hour soak run, then the
laptop (H0 to H6). Version 2 renumbered M18 to M21 of the first version:
Trust and speed is M19, Software supply M22, Documents and media M24,
Better web M25.

Milestones run from first boot to a complete desktop in QEMU, then on real
hardware. Each has a scope, an **exit criterion that is a test**, and the targets
from ARCHITECTURE.md §12 it starts enforcing. A milestone is done only when its
exit test has been run and the actual result, including failures, is recorded in
`docs/PROGRESS.md`.

Rules that apply to every milestone (from Andre's working rules):

- Build only what the milestone needs. Later sections of ARCHITECTURE.md and
  DESIGN.md describe the destination, not a license to build ahead.
- `unsafe` only in the allow-listed crates, each block with a `// SAFETY:`
  comment. Unsafe counts are recorded per milestone.
- Any non-Rust component (including firmware run inside the VM) is recorded in
  `docs/NON_RUST.md`; any *new* one needs Andre's approval first.
- No background service is added without Andre's approval.
- Any departure from the approved architecture is raised before it's made.

Size labels (S/M/L/XL) are relative effort, not dates.

---

## Test infrastructure (built in M1, extended as needed)

- **`cargo xtask`**, a Rust host tool in the workspace, run the same way on the
  Windows dev machine and in CI (`cargo xtask build`, `cargo xtask test`), which:
  - builds the disk image (ESP with `BOOTX64.EFI`, kernel, boot image);
  - launches QEMU (`q35`, OVMF, serial on a local TCP socket, `isa-debug-exit` device,
    QMP socket) with a fixed, versioned command line kept in the repo, using
    WHPX acceleration on Windows and KVM on Linux CI;
  - asserts on serial output (ordered boot markers, structured test results);
  - takes screenshots through QMP `screendump` and compares regions against
    golden images (from M1);
  - injects keyboard and mouse input through QMP `input-send-event` (from M6);
  - enforces timeouts and reads the exit code from `isa-debug-exit`.
- **CI** (GitHub Actions) runs `cargo xtask test` on every push, on a Windows
  runner and on a Linux runner with KVM. Timing targets are enforced only on
  the KVM runner; elsewhere they are reported, not enforced.
- **Footprint report:** from M2 on, the harness records RAM, wake-ups, boot
  time and `keel` size on every run and writes them to the CI summary.

---

## Phase 1: QEMU

### M0: Foundation documents (S)
**Scope:** ARCHITECTURE.md, DESIGN.md, ROADMAP.md.
**Exit criterion:** Andre approves the three documents (with any changes he
asks for applied).

### M1: First boot and first process (M)
**Scope (as specified by Andre):**
- Cargo workspace: `boot/` (UEFI bootloader, `x86_64-unknown-uefi`),
  `kernel/keel` (unsafe core) and `kernel/kernel` (safe), `user/rt`, `user/init`,
  `tools/vros-test`. Custom user target spec `x86_64-unknown-vros.json`.
- Bootloader loads the kernel and boot image from the ESP, sets a GOP mode,
  passes `BootInfo`, exits boot services.
- Kernel: GDT/TSS/IDT, exception handlers, paging (own page tables, higher-half
  kernel, NX/SMEP/SMAP), frame allocator, kernel heap, LAPIC timer (periodic in
  M1; tickless comes in M2), framebuffer text console and serial log.
- One native user process, `init` (`no_std` + `vros-rt`), in its own address
  space at ring 3, using a minimal syscall set (`log_write`, `clock_get`, a
  temporary `process_list`), which prints the process table to the screen.
- Reproducible build without Nix: pinned nightly in `rust-toolchain.toml`,
  `Cargo.lock` with `--locked`, and `cargo xtask build` writing the GPT/FAT32
  image itself with fixed timestamps. `docs/DEV_SETUP.md` lists the Windows
  setup (rustup, QEMU for Windows, WHPX enabled). `docs/PROGRESS.md` and `docs/NON_RUST.md` created; NON_RUST.md's
  first entry is OVMF (UEFI firmware running inside the VM). QEMU's network
  option ROMs are disabled so no other firmware is loaded.
- CI workflow running `cargo xtask test` on Windows and Linux runners.

**Exit criterion:** `cargo xtask test` (on the Windows dev machine and in CI) boots the image in
QEMU and passes when, within 30 s:
1. Serial shows the boot markers in order: `boot: loaded`, `kernel: paging on`,
   `kernel: idt on`, `kernel: timer on`, `kernel: init spawned`.
2. `init` reports running at CPL 3 and prints a process table on serial whose
   rows include `1  init  running`.
3. Kernel time runs at the right rate: `init` waits until the kernel clock has
   advanced 1 s, and the host measures 0.8–1.6 s between `init`'s two serial
   lines around that wait; the kernel's timer-interrupt count matches 100 Hz
   within 25% (enforced with hardware acceleration; under TCG the count is
   reported only, per ARCHITECTURE.md §12, since QEMU drops ticks when the
   host falls behind). (Sharpened during M1: the original wording, "two reads 100 ms
   apart differ by 90–150 ms", only compared the clock with itself.) Since M2
   made the timer tickless there is no tick count; instead the test image
   sleeps 10 ms on the one-shot timer at boot, and the sleep must take
   10–13 ms (1 ms timer slack plus 2 ms margin; under TCG only 10–100 ms is
   required, for the same reason).
4. A QMP screenshot of the framebuffer region holding the process table header
   matches its golden image exactly.
5. `init` exits through `isa-debug-exit` with the success code.

Two clean builds of the same commit, one on the Windows CI runner and one on
the Linux CI runner, produce a bit-identical disk image.

### M2: Kernel core (L)
**Scope:** objects, handles and rights; processes and threads; SMP bring-up;
per-CPU scheduler (Fair class) and tickless timers with slack; memory objects,
`vm_map`, commit accounting; channels with `channel_call` and donation; events,
wait sets, futex; accounts with limits (CPU quota, weight, affinity, memory
commit); provenance records; `object_inspect`; recent-denials ring.
**Exit criterion:** in-QEMU kernel and user test suites pass on 1 and on
4 vCPUs, including:
- a capability test: a process cannot use a handle it was not given, or a right
  it was not granted (each denied call shows up in the denials ring);
- a quota test: a spinner in an account limited to 20% CPU measures 19–21%
  over 10 s;
- a commit test: an account with a 64 MiB limit gets `OutOfMemory` at the
  allocation that crosses it, and nothing else is affected;
- the IPC round-trip benchmark is recorded (target ≤ 2 µs on KVM);
- with only `init` idle, whole-system wake-ups ≤ 5/s over 60 s (KVM).

### M3: Rust std on VROS (M)
**Scope:** `vros-rt` completed; patched std for `x86_64-unknown-vros` built
from the pinned nightly's `rust-src` via `cargo xtask sysroot`; `std::os::vros`; boot-image
read-only filesystem served by a minimal `fs` so `std::fs` works on it.
**Exit criterion:** the unmodified test suites of `regex`, `serde_json`,
`hashbrown` and `crossbeam-channel` build for `x86_64-unknown-vros` and pass in
QEMU. A std program using 64 threads, `mpsc`, `Instant` and `std::fs` reads
passes on 4 vCPUs.

### M4: Supervisor, device manager, first drivers (L)
**Scope:** `supervisor` with the manifest (start, dependency order, restart
policy, per-service log rings); `devmgr` with PCIe/ECAM enumeration, MSI-X,
IOMMU domains (QEMU `intel-iommu` on from here); drivers `blk-virtio`,
`input-virtio`, `input-ps2`; restart on crash.
**Exit criterion:**
- a block test reads 256 MiB through `blk-virtio` and the checksum matches the
  image prepared by the harness;
- killing `blk-virtio` in the middle of that read: `devmgr` restarts it within
  500 ms, the client reconnects, and the checksum still matches;
- a deliberately misbehaving test driver that programs DMA outside its domain
  is blocked by the IOMMU, the fault is logged with the driver's pid, and the
  system keeps running;
- the process table at boot contains exactly the manifest's entries and the
  drivers for present devices, nothing else.

### M5: Display and compositor v0 (L)
**Scope:** `display` service with the virtio-gpu 2D driver in-process;
the Reserved scheduling class (EDF reservations, granted to `display`);
single output; CPU compositor with damage tracking; frame-time and present
instrumentation; `vros-tokens` with the default theme; text rendering
(`rustybuzz` + rasterizer) and the font pipeline; a minimal `shell` drawing the
rail and an empty Command surface; `platform-host` backend so `shell` also runs
in a window on Andre's machine.
**Exit criterion:**
- golden-image screenshots of the shell match at scale 1.0 and 1.5;
- a 60 s animation test at 1920×1080@60 records p99 compositor frame time
  ≤ 4 ms and 0 missed presents (KVM);
- the dependency-tree check passes: no host-only crate in any image crate.

### M6: Input and interaction model (L)
**Scope:** `input` service (keymaps, repeat, pointer), `Intent` minting; tasks
with the 12-column grid, focus and moves; Command surface with search over
apps and tasks; switcher; terminal (`term`) with a basic command shell.
**Exit criterion:** a QMP-scripted scenario passes: `Super+Space`, type `term`,
`Enter` → a terminal appears in the current task; type `ps`, `Enter` → output
lists `term`; the terminal's provenance shows `Cause::UserIntent`; `Super+N`
creates a task and `Super+Shift+2` moves the window there; golden screenshots
match at each step. Key-to-glyph latency ≤ 1 frame + 2 ms (KVM).

### M7: Transparency tools (L)
**Scope:** `monitor`, Lens (peek and latched), the Background scheduling class, log drawer, stop/pause/limit/pin
from the UI, `why` in Command, charge tokens and billing in services, manifest
view with on/off per service, the `vros` CLI sharing the command grammar.
**Exit criterion:** scripted scenario: start a CPU hog in a task; via the Lens
(`Super+I`, hint letter, `m`) limit it to 10% → measured 9–11% over 10 s; the
log drawer shows its output with one keystroke; stopping the task ends every
process it started; each UI action logged its command form, and running those
commands through the `vros` CLI on a fresh boot reproduces the same state.

### M8: Persistent storage (L)
**Scope:** native root filesystem on `blk-virtio` (its on-disk design is written
up and approved at the start of this milestone, since it's a new design);
FAT32 read/write for removable media; writable home directory.
**Exit criterion:** a filesystem stress test (parallel create/write/rename/
delete, 1 GiB total) passes; a crash test kills QEMU at 50 random points during
writes, and after each reboot the filesystem mounts clean and every file that
was synced before the kill is intact.

### M9: Networking (M)
**Scope:** `net-virtio` driver; `net` service with `smoltcp`, DHCP and DNS;
`std::net`; network capability for apps; per-client billing; network panel.
**Exit criterion:** in QEMU user networking: DHCP lease obtained; DNS resolves
a name served by the harness; HTTP GET of a 64 MiB file from a host-side server
matches its checksum at ≥ 200 Mbit/s (KVM); bytes billed to the client process
match the bytes transferred within 1%; an app without the network capability
gets a denial that appears in its denials ring.

### M10: Audio (M)
**Scope:** `audio-hda` driver (QEMU `intel-hda` + `hda-duplex`); `audio`
service with a Reserved scheduling reservation, mixer and per-stream volume;
audio panel.
**Exit criterion:** a 1 kHz tone played for 10 minutes to QEMU's `wav`
audiodev: host-side analysis finds 1 kHz ± 1 Hz with no gaps, 0 under-runs are
counted with a 10 ms period, and a scripted volume change appears in the
captured amplitude.

### M11: USB (L)
**Scope:** `usb-xhci` driver, hub support, HID keyboard and mouse/tablet, mass
storage (bulk-only), hot-plug.
**Exit criterion:** with `qemu-xhci`, `usb-kbd` and `usb-tablet`, the M6
scenario passes using USB input only; a FAT32 `usb-storage` image hot-plugged
with QMP `device_add` appears in Command under `/`, a file copied from it
matches its checksum, and `device_del` during idle is handled without errors.

### M12: Displays complete (M)
**Scope:** multiple outputs (virtio-gpu `max_outputs=2`), mode and refresh
selection, per-output fractional scaling, output hot-plug, display panel with
per-output frame-time histogram.
**Exit criterion:** with two outputs (1920×1080@60 at scale 1.0 and
2560×1440@60 at scale 1.5): golden screenshots match per output; the 60 s
animation test meets the frame targets on both outputs at once; changing the
second output's scale to 1.25 through the display panel, using scripted input,
re-lays out within one frame and matches its golden image.

### M13: Complete desktop in QEMU, release 0.1 (L)
**Scope:** settings, theming (`vros theme check`, installing an external theme),
all bundled tools polished to the DESIGN.md spec, footprint work.
**Exit criterion:**
- the full acceptance suite (every earlier scenario) passes in one run;
- every ARCHITECTURE.md §12 metric meets its **target** (not just its ceiling)
  on KVM;
- a theme generated outside VROS (palette + wallpaper + glyphs) installs, passes
  `vros theme check`, and every bundled tool renders with it (golden images);
- an 8-hour scripted soak run: no process crashes, RAM growth < 1% after the
  first hour.

### M14: Installing software (L)
**Scope:** packages and the `store` service on the NixOS model
(docs/plans/M14.md): content-addressed store, `system.toml` and
`system.lock`, generations switched in one commit, signed repositories
(folder, USB, plain HTTP), permissions approved with a key press, the
`exec_grant` capability so installed programs can run.
**Exit criterion** (`cargo xtask test --m14`): install two packages from a
USB repository and run both from the store (`why` names package, version,
generation); upgrade one and roll back, surviving reboots; 30 kills at
random points during `vros apply`-type changes each leave the old or the new
generation, complete; a package with one changed byte and an index with a
bad signature are refused; an app using a permission it was not given gets a
recorded denial; an upgrade asking for a new permission waits for a key
press, and a program's line cannot approve it; a generation that never
starts well falls back on the next boot; packages from Windows and Linux CI
are byte-identical.

### M15: Whole-system generations (M)
**Scope:** the kernel, init and boot archive as one package, `vros-base`, in
the store (docs/plans/M15.md): the bootloader reads the store and starts the
current generation's base, counts failed starts in a firmware variable and
falls back to the last good generation, shows a boot menu while Space is
held, and keeps the boot partition's system as generation 0.
**Exit criterion** (`cargo xtask test --m15`): `vros-base` installed from a
USB repository starts after a restart; upgrade and `vros rollback` take
effect at the next start and hold; a base whose init cannot start, and one
whose shell never starts well, each fall back after two starts; the menu
starts generation 0 for one boot; a changed byte in the stored base starts
the boot partition's system with the reason shown; 30 kills during base
changes each leave the old or new generation, and the next boot starts it;
boot to the first frame within 1 s on KVM; base packages byte-identical from
Windows and Linux CI.

### M16: Everyday apps (M)
**Scope:** basic daily use without changing the OS (docs/plans/M16.md):
package apps may open windows; an editor, a file manager, command-line
tools, a picture viewer and a web browser, each a package from the store,
written here with few dependencies.
**Exit criterion** (`cargo xtask test --m16`): all five install from a
signed USB repository; `edit` writes a file and quits; the tools list,
print, search, copy and count files in a terminal by name; `files` makes
a folder and opens a file in `edit`; `view` shows a picture; `web` loads a
page over HTTP, follows a link by its letters through a redirect to a
chunked page, goes back, and refuses HTTPS with the reason; the default
image's metrics stay within their targets.

### M17: Everyday basics (M)
**Scope:** copy and paste between apps (one clipboard owned by the shell,
read only on a key press); clock and notifications in the rail; login and
screen lock with a password; the English (US) keyboard layout only (R4).
**Exit criterion:** copy in `edit` and paste into `web`'s address line; lock
and unlock with the password, and a wrong password does not unlock; golden
screenshots match.

### M18: Friendly and tested (M)
**Scope:** random-use testing: the harness presses random keys and clicks
across every app from a seed (QMP input, as since M6) and checks for no
crash, no hang, no unexplained refusal and RAM back to baseline; a failure
prints the seed so it replays. A small fuzzer in `xtask` feeds broken input
to the HTML, TLS, filesystem and package parsers (R11: own fuzzer, not
cargo-fuzz). Every limit visible and adjustable: account limits and the
limits inside services (display memory per client, process and handle
counts) shown and changeable in the Lens; a refusal becomes a plain-word
notice naming who refused what and how to raise it. Apps you can find:
`edit`, `files`, `view`, `web` and the tools preinstalled as store packages
(R12); holding Super shows every shortcut; Command finds apps, settings,
actions and files by name, with their keys; a welcome card on first start.
One set of keys in every app (Escape, Ctrl+C/V, Ctrl+S, Super+W), checked by
a test, and every main action reachable with the mouse.
**Exit criterion:** 30 minutes of random use on KVM with no crash, hang or
unexplained refusal (CI: 10 minutes per run plus a 2 hour weekly run); a
fresh image reaches every app by name in Command; the shortcut overlay
matches its golden image; the key-consistency test passes.

### M19: Trust and speed (L)
**Scope:** the IPC speed-up first (PCID and a direct call path; first pass
parked on branch `ipc-fast`); encrypted home folder with a key from the login
password, using the CPU's AES instructions (R9; the system store stays
signed and unencrypted); crash-proof services: display, network, audio and
filesystem keep their state in a memory object the supervisor holds, so a
restarted service resumes and apps reconnect without noticing (R16, an
addition to ARCHITECTURE.md §8 and §10). The soak run moves to the end,
after all software.
**Exit criterion:** IPC round trip at most 2 µs on KVM; killing each of those
four services during use leaves every app running with its windows and
connections; the M8 crash test passes on the encrypted home; a wrong
password reads nothing.

### M20: Undo for everything (L)
**Scope:** copy-on-write snapshots of home every 10 minutes, kept for a day,
hourly for a week, capped at 10% of the disk (R13); a timeline in `files` to
restore any file or folder; the filesystem service records which files each
program run changed, so "undo what this run changed" restores exactly those
(Lens and `vros undo`), for 24 hours.
**Exit criterion:** a program that edits, renames and deletes 1,000 files is
undone in one step, byte for byte, while changes by other programs stay;
snapshots use under 1% CPU and stay within their disk cap.

### M21: Permissions that follow the data (L)
**Scope:** a file picker owned by the shell: an app asks to open, the user
chooses, the app gets a handle to that one file; new packages see only
picked files, the `home` permission stays explicit for `files`, `term` and
developer tools (R14), and `edit`, `view` and `web` move to the picker. The
Lens shows where data went, from provenance and the network's per-client
accounting ("web read notes.txt, then sent 4 KB to example.com").
**Exit criterion:** an app without `home` opens the picked file and is
refused every other path, each refusal recorded; the Lens shows a scripted
read-then-send as one data flow.

### M22: Software supply (L)
**Scope:** an online package repository over HTTPS with the M14 signed index,
hosted on GitHub Releases (R7); `vros update` moves to a new generation;
a software window that lists, installs, updates and removes packages with
the mouse; the WebAssembly runtime, wasmi with WASI preview 1 (R6), for
other-language and third-party programs under the same permissions (R15;
core apps and drivers stay native Rust). One file for the whole machine:
`system.toml` grows from packages to settings, keyboard layouts, theme,
services and accounts; `vros apply` rebuilds the machine from it and
`vros export` writes the current machine to it.
**Exit criterion:** update from the online repository and roll back across
reboots; a tampered package is refused; a Wasm program reads only its
granted folder; two fresh installs given the same `system.toml` end in
byte-identical generations.

### M23: Terminal and shell (M)
**Scope:** `term` with tabs, splits, scrollback search, mouse selection and
24-bit colour; the shell with history, completion, pipes, redirects,
wildcards, environment variables, background jobs, and a small scripting
language on the `vros` command grammar (R17: our own, no new crates); fast
search over a folder tree that skips what `.gitignore` lists.
**Exit criterion:** a scripted session with pipes, a background job and a
200-line script gives the expected output; searching a 100,000-file tree
meets a time set from the first measurement; golden screenshots of tabs
and splits.

### M24: Documents and media (M)
**Scope:** a PDF viewer (text and images), a music player, more picture
formats in `view`; own decoders for WAV, FLAC, MP3, PNG, baseline JPEG and
a PDF subset (R5). No AAC or video.
**Exit criterion:** a fixed set of PDFs renders to golden images; a music
file plays to QEMU's audio capture with no gaps; each picture format matches
its golden image.

### M25: Better web (L)
**Scope:** a CSS subset (colours, fonts, spacing, block and inline layout,
simple flex), images, forms (GET and POST), cookies, downloads, compressed
responses, AES-GCM in TLS. Makes offline Rust documentation readable.
Since 2026-12-10 this is part of the larger plan in
docs/plans/browser.md (our own CSS, layout, decoders and JavaScript
engine, built in stages B1 to B5 and J1 to J4; R3 changed); images,
forms, cookies and compressed responses are done
(docs/plans/apps-friendly.md).
**Exit criterion:** saved copies of a fixed list of reading sites render to
golden images; a login form on a local test server sets and sends its
cookie; a download lands in home and matches its checksum.

---

## Phase 2: Self-hosting (before the laptop)

All-Rust path (R8): no LLVM or other C/C++ on VROS. Release images keep
coming from CI; builds made on VROS are for development and are not
byte-identical to CI's LLVM builds.

S2 and S3 are built and proven in CI on KVM before the laptop. On the
development desktop QEMU runs under software emulation, so compiling there
works but is slow; everyday use of it starts on the laptop.

### S1: Develop on VROS (S)
**Scope:** a `git` package built on gitoxide (`gix`), with an own push over
HTTPS until gitoxide has one; CI publishes each green build of main as
signed packages in the M22 repository.
**Exit criterion:** on VROS, edit a file in the VROS repository, commit,
push, and boot the CI build of that commit with `vros update`.

### S2: rustc runs on VROS (L)
**Scope:** first, confirm rustc builds with LLVM left out and list every gap.
Then: an unwinder in Rust (std is panic=abort today), a loader in `vros-rt`
for proc-macro shared libraries, std additions (stack growth, file locks,
memory-mapped files), the Wild linker ported, and a small ELF-to-PE tool for
the bootloader. rustc is cross-built on the host with LLVM and uses the
Cranelift backend for its output.
**Exit criterion:** on VROS, build and run `packages/hello` and
`packages/edit` (which needs a proc macro).

### S3: VROS builds VROS (L)
**Scope:** cargo with vendored crates and its network parts patched out
(kept like `tools/std-patches`), `cargo xtask build` on VROS.
**Exit criterion:** VROS builds its own image from a clean checkout,
installs it as a generation, reboots into it, and the M13 acceptance suite
passes there.

### S4: rustc builds rustc (XL), optional, not planned
A full compiler bootstrap on VROS. Not planned unless Andre asks.

---

## Phase 3: Developer track (before the laptop)

### M26: Code editor (L)
**Scope:** `edit` gets syntax highlighting from our own lexers (Rust, TOML,
Markdown, JSON, shell, HTML), several files and splits, project-wide search
and replace, a git change gutter with diff, log and blame views, and a
language server client.
**Exit criterion:** golden screenshots of highlighted files; a scripted
rename across 50 files; the client completes and jumps to a definition
against a test server.

### M27: Remote work and project environments (M)
**Scope:** an SSH client with keys, an agent and port forwarding, on the
crypto VROS already has (R18); `vros dev`, a shell with one project's tools
from the store, like `nix develop`; an archive tool (tar, zip, gzip) and an
HTTP command-line tool.
**Exit criterion:** log in to a test server with a key, run a command,
forward a port; `vros dev` in two projects gives each its own tool versions.

### M28: Debug and profile (L)
**Scope:** a debugger (attach, breakpoints, single step, stack traces with
source lines, variables) using a new kernel right to inspect processes in
accounts the user manages, every attach shown in the Lens (R19, an addition
to ARCHITECTURE.md §6); a sampling profiler with a flame view in the Lens;
rust-analyzer as a package, using S2's proc-macro loader.
**Exit criterion:** stop a test program at a breakpoint, step and read a
variable; the profiler finds a planted hot function; rust-analyzer answers
go-to-definition in the VROS repository.

S2 and S3 come between M27 and M28, since rust-analyzer needs S2. Other
languages run through the WebAssembly runtime or over SSH; native C and C++
toolchains stay out.

### Soak run (S)
**Scope:** once every software milestone above is merged, the soak run
postponed from M13: 3 hours of scripted use on KVM in CI.
**Exit criterion:** no process crashes; RAM growth under 1% after the first
hour. It runs again on the laptop in the 0.2 release test.

---

## Phase 4: Real hardware (after all software and the soak run)

These depend on the **reference machine** (open decision in ARCHITECTURE.md
§15). Each milestone reuses the QEMU tests where possible; the harness gets a
hardware runner that boots over USB or network and collects logs over serial
or the network.

### H0: Machine and test rig (S)
**Scope:** the reference machine is Andre's Lenovo Legion 5 Pro 16ARH7H
laptop (R1): AMD Ryzen 6000 H-series with Radeon 660M/680M integrated
graphics, Nvidia RTX 3070 Ti, 16 inch 2560x1600 panel, two M.2 NVMe slots,
Realtek ALC3287 audio codec, gigabit Ethernet, 80 Wh battery (Lenovo PSREF).
Lenovo does not name the Ethernet, Wi-Fi or touchpad chips, so H0 first
reads the exact devices from Windows on the laptop. VROS boots from a USB
stick or a spare SSD so Windows is never touched; logs leave the laptop
over an Ethernet cable to the development desktop (Ryzen 7 8700G), so a try
costs one reboot. No firmware blobs before H5 (R2); the Radeon integrated
GPU is the H5 target and probably needs display firmware, decided then.
**Exit criterion:** the M1 image boots on the machine from USB and its log
arrives on the Windows PC.

### H1: Boots on the reference machine (M)
**Scope:** real UEFI quirks, ACPI tables, APIC routing, TSC calibration, IOMMU
(VT-d or AMD-Vi), logging path off the machine.
**Exit criterion:** 10 of 10 cold boots reach the M1 process table, with the
serial/network log captured by the harness.

### H2: Storage and input on hardware (L)
**Scope:** NVMe (or AHCI), the machine's xHCI with real USB keyboard and mouse,
USB storage; the laptop's built-in keyboard and its touchpad (I2C and
HID over I2C).
**Exit criterion:** the M4 block, M8 crash and M11 USB tests pass on hardware.

### H3: Network and audio on hardware (L)
**Scope:** the reference machine's NIC and HDA codec.
**Exit criterion:** the M9 and M10 tests pass on hardware (audio captured with a
loopback cable or a USB capture device read by the harness).

### H4: Desktop on the firmware framebuffer (M)
**Scope:** full desktop on the UEFI GOP framebuffer (one fixed mode).
**Exit criterion:** the M13 acceptance suite passes on hardware, except tests
that need mode, refresh or multi-output changes; boot and footprint targets
measured and recorded.

### H5: Native display driver (XL)
**Scope:** modesetting for one GPU family (chosen with the reference machine):
modes, refresh rates, multiple monitors, vblank-synchronized page flips.
Any firmware it needs (e.g. display microcontroller firmware) is proposed to
Andre and recorded in NON_RUST.md before use.
**Exit criterion:** the M12 tests pass on hardware with real monitors; flip
timestamps from the display engine show 0 flips outside vertical blank over a
10-minute animation (tear-free), and present intervals have p99 jitter < 1 ms.

### H6: Power and platform (M)
**Scope:** user-space AML interpreter service, power button, clean shutdown and
reboot; battery level, charging and lid on the reference laptop (until H6,
VROS runs plugged in). Suspend is a separate, later decision.
**Exit criterion:** 10 of 10 clean shutdowns via the power button, with
filesystems marked clean on next boot.

---

## Releases

All software for both releases is finished before the laptop (Andre,
2026-12-10), so each release is gated by hardware only.

**0.2, daily driver:** ships when H0 to H4 pass on the reference laptop.
The release test runs the full acceptance suite, 2 hours of random use and
the 3 hour soak on the laptop, then Andre uses it for one normal day.

**0.3, developer's daily driver:** ships when H5 and H6 pass and Andre has
done a day of VROS development on VROS.

What cannot be finished before the laptop: H0 to H6 themselves; the two
release tests; everyday use of compiling on VROS (proven in CI, slow under
software emulation on the desktop); and the final proof of timing,
crash-proof services and random-use testing on real hardware (H4).

---

## Decisions R1 to R19 (2026-12-10, all as recommended)

| # | Decision |
|---|---|
| R1 | Reference machine: Andre's Legion 5 Pro 16ARH7H laptop, VROS on USB or a spare SSD; wired Ethernet and the firmware screen for 0.2; H5 targets the AMD integrated GPU, since Nvidia display needs firmware |
| R2 | No firmware blobs for 0.2; each later blob decided when needed, in NON_RUST.md |
| R3 | Changed by Andre, 2026-12-10: the browser is built fully from our own code, with a complete JavaScript engine of our own (no Boa), in stages (docs/plans/browser.md). Was: no JavaScript in 0.2, Boa later |
| R4 | English (US) keyboard layout only (Andre, 2026-12-10) |
| R5 | Own decoders for WAV, FLAC, MP3, PNG, baseline JPEG, a PDF subset; no AAC or video |
| R6 | WebAssembly runtime: wasmi with WASI preview 1 |
| R7 | Online repository on GitHub Releases |
| R8 | Self-hosting: S1, then S2 and S3 on the all-Rust path; no LLVM on VROS |
| R9 | Encrypt the home folder only, key from the login password |
| R10 | Two releases: 0.2 daily driver, 0.3 developer's daily driver |
| R11 | Random-use testing: 10 minutes per CI run plus 2 hours weekly; own fuzzer in `xtask` (no cargo-fuzz, which brings C++ libFuzzer) |
| R12 | Everyday apps preinstalled as removable store packages |
| R13 | Undo: snapshots every 10 minutes for a day, hourly for a week, at most 10% of disk; per-run undo for 24 hours |
| R14 | New packages see only files picked by the user; `home` stays an explicit permission |
| R15 | WebAssembly for other-language and third-party programs; core apps and drivers stay native Rust |
| R16 | Crash-proof services keep state in a supervisor-held memory object (architecture addition) |
| R17 | Shell scripting: our own small language on the `vros` command grammar |
| R18 | SSH: our own client on the existing crypto |
| R19 | Debugger: new kernel right to inspect processes in accounts the user manages, shown in the Lens (architecture addition) |

Full reasoning: the approved roadmap document
(https://claude.ai/artifact/9mqNWW77vp4zooHxyhtp8Z).

---

## After 0.3

Candidates for later, each needing its own proposal: suspend/resume, Wi-Fi
(requires vendor firmware, a NON_RUST.md decision), video playback,
JavaScript in the browser, GPU rendering acceleration, input methods for
non-Latin scripts beyond R4, multi-user.
