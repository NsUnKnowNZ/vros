# Graphics acceleration

Plan for making VROS draw fast, started 2026-12-10 at Andre's request
("work on graphics acceleration from the start"), ahead of the place the
roadmap gave it (ROADMAP.md "After 0.3": GPU rendering acceleration, video
playback). Decision B was answered on 2026-12-10 (own drivers for both the
AMD and the Nvidia chip, their makers' firmware allowed), and so was A
(no GPU path inside QEMU for now); C is open (§6). Stages G1 and G2 need no decision and are being built.

**Parked on 2026-12-10, 15:41 UTC.** Andre moved the project's direction
from the OS towards the browser as the main product; this plan stops at
the state in §8 and nothing in it is being worked on. The work is on the
branch `claude/project-thread-dw8hsh`; none of it is on main.

## 1. Where drawing stands today

- Every pixel is drawn by the CPU. Apps and the shell draw into shared
  buffers with `vros-ui`'s `Canvas`; the `display` service composes the
  damaged rectangles of those surfaces into the frame and hands the frame
  to the display device (`user/display`, ARCHITECTURE.md §8.4).
- The only display device VROS drives is QEMU's virtio-gpu in its 2D mode:
  a frame buffer the host copies to its window. No GPU is involved.
- User programs are built for the oldest 64-bit x86 level (SSE2 only), and
  the kernel saves only that much vector state per thread (`fxsave`), so no
  program may use AVX.

## 2. What was measured (2026-12-10)

Blending one 1920x1080 layer over another, per pixel, in the container
(Xeon 2.1 GHz; the same binary on the real CPU and under QEMU's software
emulation, TCG, which is what runs VROS on Andre's PC today):

| Code | Real CPU | Under TCG |
|---|---|---|
| Opaque copy | 0.33 ns | 1.2 ns |
| Blend with per-pixel alpha, today's code | 1.1 to 1.6 ns | 10.7 ns |
| Same, four pixels at a time (SSE2, G1) | 0.7 ns | 6.5 ns |
| Same, today's code built for AVX2 CPUs | 0.46 ns | 8.2 ns |
| Blend at an opacity, today's code | 1.8 to 2.2 ns | 15 ns |
| Same, four pixels at a time (SSE2, G1) | 1.2 ns | 8.3 ns |

The numbers move by a quarter from run to run (shared machine); the ratios
are what matter:

1. **The emulator is the bottleneck on Andre's PC.** Blending is about ten
   times slower under TCG than on the CPU itself; a full-screen blend is
   22 ms there, more than a whole frame at 60 Hz. No drawing code can win
   that back. Running VROS with hardware virtualization can (§4, G3).
2. **Vector code helps everywhere**, by about 1.5 times with SSE2 and about
   3 times with AVX2 on a real CPU.
3. In VROS under TCG the M5 animation (a small surface moving, 27,000
   pixels a frame) takes 2.1 ms a frame at the median, 5.8 ms at the 99th
   percentile: at that size the cost is fixed work per frame, not pixels.

## 3. Facts checked, and corrections to what was said in project chat

- **GPU drawing inside QEMU on Windows** (virtio-gpu 3D, "virgl"): it
  exists but is fragile. A 2026 report on QEMU 11 has it crash with the GTK
  window `xtask run` uses and work with the SDL window; older reports have
  it broken by the host library's version. It also needs a guest driver
  that speaks the host library's own command format, which only that
  library's source documents. "Of little value" was fair; it is not
  impossible (decision A).
- **The laptop's screen wiring** (Legion 5 Pro, Ryzen 6000): the built-in
  panel and the left USB-C DisplayPort are driven by the AMD Radeon; HDMI
  and the rear USB-C are wired to the Nvidia chip. With an AMD-only
  driver, HDMI stays dark. (From owners' reports; to be confirmed on the
  machine at H0.)
- **AMD firmware.** The Radeon's drawing engine and its video decoder do
  not run without AMD's closed firmware files (the engine's microcode is
  loaded at start, it is not in the chip). Linux refuses to start the
  driver without them. So: no firmware, no GPU drawing and no hardware
  video decode on the laptop, ever. The display part alone (modes, refresh
  rates, the H5 milestone) may get by on the firmware the laptop's own
  UEFI has already started; that is unverified and can only be tried on
  the machine.
- **Nvidia** (RTX 3070 Ti, the "Ampere" family). Its drawing engine runs
  only with Nvidia's signed firmware, which does most of the work behind an
  interface that changes with every firmware release; Nvidia's published
  kernel code (MIT licence) is the documentation. Its display outputs
  alone are a different matter: Linux's open driver lit the 30 series'
  outputs in 2021, before any firmware for it was published, so HDMI and
  the rear USB-C can probably be driven with no firmware. Its video
  decoder is documented by no open driver, so hardware video decode is
  planned on the AMD chip only. For scale: Nvidia's own Rust driver for
  Linux ("Nova") starts the firmware on these chips as of October 2026 and
  does not yet show a picture or draw.
- **WHPX on Andre's PC.** The crash recorded in DEV_SETUP.md ("Failed to
  emulate MMIO access" inside OVMF) matches a known QEMU limitation: WHPX
  cannot emulate the flash chip the firmware is loaded as. Loading the
  firmware as plain ROM instead was not among the things tried. Worth one
  more attempt (G3).
- `xtask run` starts QEMU with one CPU. With four, work spread over
  threads runs in parallel even under TCG.

## 4. Stages

Sizes as in ROADMAP.md (S, M, L, XL).

### G1: Faster drawing on the CPU (M) — no decision needed, in progress
**Scope:** `Canvas` blends, fills and copies several pixels at a time
(Rust's portable vector types, no unsafe code, no new dependency), with
exactly the same pixels as today so every golden screen stays valid; a
drawing benchmark that prints the table in §2.
**Exit criterion:** every golden-screen test passes unchanged; the
benchmark shows blending at least 1.4 times faster on a real CPU and under
TCG.
**Useful on:** QEMU today, and the laptop for as long as it draws on the
CPU (all of release 0.2).

### G2: Video frames straight to the screen (M) — no decision needed
**Scope:** a surface may hold a video frame as the decoder produces it
(luma and chroma planes) with the rectangle it should fill; the display
service converts and scales it in one pass as it composes, instead of the
app converting to BGRA, scaling, and the compositor copying again. The
conversion and scaling loops are vector code and split over the CPUs.
This is the interface a GPU or the display chip's own video layer takes
over later without apps changing. Agreed with the video and browser
threads before the display protocol changes.
**Exit criterion:** a 1920x1080 test clip's frames shown full screen at
its frame rate with 0 missed frames with KVM; time per frame reported
under TCG.

### G3: VROS at hardware speed on the development PC (S) — needs Andre's PC
**Scope:** WHPX with the firmware loaded as ROM; if it holds, `xtask run`
uses it by default on Windows; `xtask run` with four CPUs.
**Exit criterion:** the desktop starts on Andre's PC with WHPX and the
benchmark inside VROS is within 2 times the real-CPU column of §2.
If WHPX cannot be made to work, the fallbacks are a newer QEMU, or
decision A's GPU path.

### G4: AVX2 for all of user space (M) — decision C, kernel change
**Scope:** the kernel saves the wider vector state (`xsave`); user
programs are built for AVX2 CPUs (Intel since 2013, AMD since 2015).
About 3 times on blending with no source change, and it helps the video
decoders and the crypto as much. It sets a minimum CPU for VROS, hence a
decision; the kernel work belongs to the milestones thread.

### G5: GPU composing in QEMU (L) — not built (decision A)
**Scope:** `display` drives virtio-gpu in 3D mode: surfaces become
textures, composing, scaling and video conversion run on the host's GPU.
Nothing of the driver carries to the laptop; golden-screen tests keep the
CPU path, so two paths are maintained.

### G6: The laptop's two graphics chips (several XL) — after H0 to H4
Our own Rust drivers for both, AMD first (Andre, 2026-12-10). Nothing here
can be tried before VROS boots on the laptop, and every try is a restart
of that machine. In this order:
1. **AMD display with a video layer** (this is H5, widened): modes,
   refresh, page flips, and the display chip's own video layer, which
   scales and converts a video frame in hardware with no drawing engine
   involved. This alone gives smooth video output on the built-in screen.
2. **Nvidia display outputs** (L to XL): HDMI and the rear USB-C show the
   frame VROS composed. Expected to need no firmware (§3); if it does,
   the files are listed first.
3. **AMD drawing engine for composing** (XL): memory management, command
   submission, a handful of fixed shader programs written by hand for the
   compositor. Needs AMD's firmware.
4. **AMD hardware video decode** (L to XL): VP9, AV1 and H.264 in the
   chip. Needs AMD's firmware.
5. **Nvidia drawing engine** (several XL): start the firmware, speak its
   interface (pinned to one firmware release), command submission, the
   same fixed shader programs. Needs Nvidia's firmware. Last, because the
   AMD chip already composes for the built-in screen and step 2 already
   lights the other outputs; what it adds is speed on those outputs.
6. **GPU drawing for apps** (beyond XL, not proposed): needs a shader
   compiler for each chip. Proposed only if 1 to 5 leave a need.

Every firmware file is entered in NON_RUST.md (name, source, licence,
which chip runs it) in the change that first uses it. None is added
before the laptop stage.

## 5. What does not change

`display` stays the one process that owns the screen device (§8.4); the
CPU path stays, as the reference every other path is compared with and as
what runs where no driver exists. No new service, no new dependency, no
unsafe code in the drawing crates.

## 6. Decisions for Andre

| # | Decision | Recommendation |
|---|---|---|
| A | Build GPU composing inside QEMU (G5) now? | **Decided 2026-12-10: no**, speed up the PC first (G3); revisited only if that fails |
| B | May the laptop use the makers' closed firmware files for its graphics chips (recorded in NON_RUST.md)? | **Decided 2026-12-10: yes, for AMD and Nvidia**, with our own drivers for both, AMD first ("Lets do that for both then", project chat) |
| C | Make AVX2 the minimum CPU for VROS (G4)? | Yes, later: asked again with numbers once G1 and G2 are in |

## 7. Sources

- QEMU on Windows with virtio-gpu 3D:
  https://gitlab.com/qemu-project/qemu/-/issues/3954,
  https://gitlab.com/qemu-project/qemu/-/work_items/2490
- WHPX and OVMF's flash: https://gitlab.com/qemu-project/qemu/-/issues/934
- Legion 5 Pro outputs:
  https://forums.developer.nvidia.com/t/trying-to-get-dual-display-on-lenovo-legion-5-pro-6800h-rtx3060/224411
- Nvidia 30 series in Linux's open driver, outputs before firmware:
  https://phoronix.com/forums/node/1232423
- Nvidia's Rust driver for Linux, state in October 2026:
  https://www.phoronix.com/news/Nova-Driver-LPC-2026
- Radeon 680M without working display firmware:
  https://discuss.cachyos.org/t/regression-linux-firmware-amdgpu-20260910-1-dmcub-fails-to-load-on-amd-radeon-680m-rembrandt-causing-slow-boot-and-visual-glitches/35623

## 8. State when parked (2026-12-10)

Verified means run and seen; everything else is said to be untested.

**G1, done on the branch, not on main** (commit "G1: Canvas blends, fades
and tints eight pixels at a time"). `vros-ui` gains `rows` (portable
vector types, no unsafe code); `Canvas::fill` and `Canvas::blit` use it.
- Verified: the row loops give exactly the pixels of the one-at-a-time
  code on 2,000 random rows including faulty pixels (unit test);
  `cargo xtask lint` passes; in QEMU, `cargo xtask test --m5` (the shell's
  two golden screens and the pixel-by-pixel composition check), `--m13`
  (terminal, settings and monitor in both themes) and `--browser` (the
  eleven golden pages) pass with every screen an exact match.
- Not run: `--m17`, `--m6`, `--m7` (stopped when the work was parked).
- Measured, one layer of 1920x1080 (`cargo test --release -p vros-ui --
  --ignored --nocapture drawing_speed`): alpha blend 1.15 to 0.72 ns a
  pixel on the real CPU and 14.2 to 5.8 ns under TCG; blend at an opacity
  1.8 to 1.15 ns and 16.0 to 9.3 ns; one colour 0.60 to 0.54 ns.
- Text was tried and left alone: a glyph's rows are about six pixels
  wide, the vector step gained nothing on a real CPU and was twice as
  slow under TCG. Where text time goes instead: shaping a line costs
  about 610 ns a glyph, drawing it about 260 ns a glyph (of which the
  mask cache lookup, a `BTreeMap`, about 80 ns). Programs that shape the
  same line every frame should keep the shaped line.

**G2, the library part done on the branch, not on main** (commit "G2:
vros_ui::video"). `vros_ui::video::draw` takes three 8-bit planes
(4:2:0) with strides, the visible size, the matrix (BT.601, BT.709,
BT.2020) and range, and draws rows `band` of the frame scaled to a box
into a `&mut [u32]` with a stride. Agreed with the video thread, which
calls it and writes no converter of its own.
- Verified (unit tests): colours within one step of the exact arithmetic
  for every matrix and range; at its own size each pixel is its sample
  converted; one colour stays that colour at any size; any split into
  bands gives the pixels of the whole; short planes are not read past.
- Not tuned and not yet called by anything. One thread, on a machine that
  was busy with another test: a 1080p frame takes 10.7 ms at its own
  size, 23 ms into 2560x1440, 9.7 ms into 1280x720, 11 ms into 640x360.
  The resampling across a row is one sample at a time; that is where the
  time is.
- No display protocol change was made or is needed for it.

**G3, found out, nothing changed in the repository.** On Andre's PC
(Ryzen 7 8700G, Windows build 26300, QEMU 10.1.0 from MSYS2) VROS starts
under WHPX with every device of a normal `cargo xtask run`, all services
and all eight drivers up, no restart, when three things differ from what
`xtask` passes today:
1. the firmware as ROM: `-bios` with one 4 MiB file made of
   `edk2-i386-vars.fd` followed by `edk2-x86_64-code.fd` (the code file
   alone is refused), instead of the two `pflash` drives. UEFI variables
   are then not kept from one start to the next, so the boot-tries count
   of M15 does not work in such a run;
2. `-cpu qemu64` instead of `-cpu max` (`max` and `host` fail in the
   firmware, which writes a register Hyper-V refuses; `max` without
   VMX/SGX and `EPYC` reach the kernel and then fault). Richer models
   that still start were not searched for;
3. `-machine q35` without `kernel-irqchip=split` (WHPX refuses it), with
   `-accel whpx,kernel-irqchip=off`. The IOMMU with interrupt remapping
   still works.
Measured there, WHPX against TCG: kernel start 48 to 60 ms against 255 to
388 ms; the shell ready at 0.20 s against 0.64 to 0.73 s on the kernel's
clock; wallpaper shown 0.16 s against 0.69 s after the shell started.
Four CPUs under TCG were no faster to the desktop than one. Not done:
the `xtask` option itself, a run in a window, a long run. The
experiment's logs and command lines are in `D:\VROS\build\whpx-try\`.

**G4, G6:** not started. **G5:** decided against.
