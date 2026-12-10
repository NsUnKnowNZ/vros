# Graphics acceleration

Plan for making VROS draw fast, started 2026-12-10 at Andre's request
("work on graphics acceleration from the start"), ahead of the place the
roadmap gave it (ROADMAP.md "After 0.3": GPU rendering acceleration, video
playback). It is a proposal until Andre answers the decisions in §6; §4
stages G1 and G2 need no decision and are being built.

Status of every stage is kept in PROGRESS.md (verified against planned).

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
- **Nvidia.** Left off, as suggested: it needs larger signed firmware and
  has no public register documentation.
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

### G5: GPU composing in QEMU (L) — decision A, not recommended now
**Scope:** `display` drives virtio-gpu in 3D mode: surfaces become
textures, composing, scaling and video conversion run on the host's GPU.
Nothing of the driver carries to the laptop; golden-screen tests keep the
CPU path, so two paths are maintained.

### G6: The laptop's Radeon (several XL) — decision B, after H0 to H4
Nothing here can be tried before VROS boots on the laptop.
1. **Display with a video layer** (this is H5, widened): modes, refresh,
   page flips, and the display chip's own video layer, which scales and
   converts a video frame in hardware with no drawing engine involved.
   This alone gives smooth video output on the laptop.
2. **The drawing engine for composing** (XL): memory management, command
   submission, a handful of fixed shader programs written by hand for the
   compositor. Needs AMD's firmware.
3. **Hardware video decode** (L to XL): VP9, AV1 and H.264 in the chip.
   Needs AMD's firmware.
4. **GPU drawing for apps** (beyond XL, not proposed): needs a shader
   compiler for the chip. Proposed only if 1 to 3 leave a need.

## 5. What does not change

`display` stays the one process that owns the screen device (§8.4); the
CPU path stays, as the reference every other path is compared with and as
what runs where no driver exists. No new service, no new dependency, no
unsafe code in the drawing crates.

## 6. Decisions for Andre

| # | Decision | Recommendation |
|---|---|---|
| A | Build GPU composing inside QEMU (G5) now? | No. Get hardware virtualization working on the PC first (G3); revisit only if that fails |
| B | May the laptop use AMD's closed firmware files for the Radeon (recorded in NON_RUST.md)? | Yes. Without them there is no GPU drawing and no hardware video decode on that machine; there is no open alternative |
| C | Make AVX2 the minimum CPU for VROS (G4)? | Yes, later: asked again with numbers once G1 and G2 are in |

## 7. Sources

- QEMU on Windows with virtio-gpu 3D:
  https://gitlab.com/qemu-project/qemu/-/issues/3954,
  https://gitlab.com/qemu-project/qemu/-/work_items/2490
- WHPX and OVMF's flash: https://gitlab.com/qemu-project/qemu/-/issues/934
- Legion 5 Pro outputs:
  https://forums.developer.nvidia.com/t/trying-to-get-dual-display-on-lenovo-legion-5-pro-6800h-rtx3060/224411
- Radeon 680M without working display firmware:
  https://discuss.cachyos.org/t/regression-linux-firmware-amdgpu-20260910-1-dmcub-fails-to-load-on-amd-radeon-680m-rembrandt-causing-slow-boot-and-visual-glitches/35623
