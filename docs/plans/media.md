# Plan: video and sound, for YouTube in our own browser

Andre, 2026-12-10: asked whether YouTube or any modern site could run,
was offered a small native video player, and answered "No not the small
one but actually getting youtube to work from scratch".

So the goal is YouTube's own page playing in `web`. That needs two
things that do not exist yet: a browser that runs YouTube's player script
(docs/plans/browser.md, stages J1 to J4 and the page interfaces after
them), and everything below the script: reading the streams, decoding
picture and sound, keeping them in step, showing frames. This plan is
the second half. It is built as libraries the browser calls; a small app
(`play`) exists to test them and to play files and plain video addresses
long before the browser can run YouTube's script.

Roadmap decision R5 said "no AAC or video" and listed video playback
under "After 0.3". Andre's message changes that.

## 1. What YouTube sends

Ordinary YouTube videos are not encrypted. The player script asks the
browser which formats it can decode and then fetches picture and sound
as two separate streams in small pieces, which it hands to the browser
(Media Source Extensions):

| Stream | Format | Container |
|---|---|---|
| picture | VP9 (most videos, all sizes), AV1 (popular videos), H.264 (every video, up to 1080p) | WebM for VP9, fragmented MP4 for the others |
| sound | Opus (WebM), AAC (MP4) | |

One picture format and one sound format are enough: a browser that says
it decodes only VP9 and Opus gets those for practically every video.

## 2. Order

1. **VP9 + Opus + WebM first.** Free of patents, the specifications are
   public and complete (VP9 bitstream specification; RFC 6716 for Opus),
   and both define the decoder's output exactly (VP9) or within a stated
   tolerance (Opus), so "done" can be measured.
2. **H.264 + AAC + MP4 second.** What almost every other site with video
   uses, and YouTube's fallback. H.264 still has patents running in some
   countries until about 2027 to 2028; noted here so it is a known
   choice when that stage starts.
3. **AV1 last.** The largest decoder, and never required.

Encrypted (DRM) video stays out: it needs a closed component.

## 3. The crates

| Crate | Holds |
|---|---|
| `vros-vp9` (`shared/vp9`) | the VP9 decoder: 8-bit 4:2:0 (profile 0) first, the frames YouTube sends |
| `vros-opus` (`shared/opus`) | the Opus decoder: CELT, SILK and hybrid frames, mono and stereo |
| `vros-media` (`shared/media`) | WebM (later MP4) reading, from whole files and from pieces as they arrive; the clock, the queues, sound and picture in step; colour conversion and scaling to the window |
| `packages/play` | the window: play, pause, seek, volume; files from home and addresses over HTTP(S) |

All `no_std` + `alloc` where nothing needs more, `forbid(unsafe_code)`,
no outside crate. No kernel change and no new service. Two changes
outside these crates are needed and belong to the milestones thread:
the package permission `audio` (a windowed app gets its own connection
to the `audio` service, as `network` does today), and whatever the
display path needs to show 30 frames a second without tearing.

## 4. Stages

Sizes are lines of Rust I expect to write, from the size of the same
parts elsewhere. They are estimates.

| Stage | What | Size | Done when |
|---|---|---|---|
| **V1** VP9 | WebM reader; the whole VP9 frame decoder: key and inter frames, compound prediction, scaled references, tiles, segmentation, all transform sizes, loop filter, probability adaptation, lossless | 10,000 | every frame of a set of test clips (made with the reference encoder at many settings) equals the reference decoder's output byte for byte |
| **V2** Opus | range decoder, SILK, CELT, hybrid, stereo, the 48 kHz output, loss concealment | 8,000 | the RFC's test vectors pass the RFC's own comparison; test clips match the reference decoder within that tolerance |
| **V3** Playing | the pipeline in `vros-media`; `play`; permission `audio` | 3,000 | QEMU test: a clip plays to the end, sound captured without gaps, picture and sound within 40 ms of each other, frames shown counted |
| **V4** Streams | HTTP(S) with range requests, seeking by the file's index, pieces appended in any order (what the browser's Media Source Extensions do), buffered ranges | 2,500 | a local server serves a clip whole and in pieces; seek lands on the right frame |
| **V5** Speed | measured first; then decoding tiles and frames on several cores, vector arithmetic | 3,000 | numbers per resolution in docs/PROGRESS.md, no change in any decoded frame |
| **V6** H.264 + AAC | fragmented and plain MP4; H.264 as sites send it (progressive, High profile, CABAC and CAVLC); AAC-LC | 15,000 | conformance streams and test clips against the reference decoder |
| **V7** AV1 | | 25,000 | as V1 |

In the browser (the browser thread's stages, after its J3): the `video`
and `audio` elements, the media element's interface for scripts, Media
Source Extensions on top of `vros-media`, and the long list of other
interfaces YouTube's script calls.

## 5. What to expect, plainly

- **YouTube's page plays only when the browser runs YouTube's script.**
  That script is several megabytes of modern JavaScript and is the
  longer road by far. Decoding will be ready well before it. Until then
  `play` shows files and plain video addresses.
- **Speed.** There is no graphics acceleration; every pixel is decoded
  and drawn by the processor. Expected from the size of the work, to be
  replaced by measurements in V5: on the laptop itself, or in QEMU with
  hardware virtualisation (CI's Linux machines), 720p at 30 frames a
  second, 1080p probably after V5. In QEMU on the development PC, which
  runs without hardware virtualisation (WHPX crashes in the firmware
  there) and so 10 to 30 times slower, perhaps 240p, and sound may break
  up. That PC cannot show what the laptop will do.
- **Drawing.** A 1080p frame is 8 MB to convert and copy every 33 ms,
  and the compositor copies it again. This is the part where the missing
  graphics acceleration costs most; V5 measures it.

## 6. Test inputs

The test clips are made on the development machine with FFmpeg's
`libvpx-vp9` and `libopus` encoders from generated pictures and tones
(no one else's material), and the expected frames come from FFmpeg's
decoders. FFmpeg is used the way `openssl s_server` is in the M16 test:
a tool beside the build, to make inputs and to compare against. Nothing
of it is built into VROS, and no line of it is read to write the
decoders. The clips kept in the repository are small (650 kB for
VP9) and listed, with how each was made, in the crate's
`tests/data/README.md`; their expected pictures are written from the
reference decoder's output by `cargo xtask media-check --bless`, and
plain `cargo xtask media-check` compares the two decoders again on any
machine with FFmpeg.

The reference encoder uses only part of a format. For the rest the
decoder is run backwards as a stream writer (`vros-vp9`'s `generate`
feature): it makes up a frame header within the rules, decodes from bits
it makes up as it goes and records them, and the record is encoded into
a valid stream that wanders through every part of the format. The
reference decoder then has to show the same pictures
(`cargo xtask media-check --made FIRST LAST`).

The WebM reader is held to FFmpeg's own reader the same way: for each
kept file (`shared/media/tests/data`, 35 kB) `ffprobe` lists the packets
and FFmpeg decodes the video, and vros-media with vros-vp9 must give the
same packets and the same pictures before `--bless` writes them down.
What FFmpeg never writes is built element by element in the crate's
tests.

The tables a format defines (default probabilities, scan orders, filter
taps, quantiser steps) are part of the format: they are taken from the
specifications' text.

## 7. Status

- 2026-12-10: plan written; V1 started.
- 2026-12-10: **the VP9 decoder is done** (`shared/vp9`, 6,100 lines of
  which 1,560 are the format's tables; `no_std`, no `unsafe`, no outside
  crate). Every picture of 22 kept
  clips and of 800 made-up streams equals libvpx's, sample for sample;
  results and first speeds in docs/PROGRESS.md. Left of V1: the WebM
  reader.
- 2026-12-10: **the WebM reader is done** (`shared/media`,
  `vros_media::webm::Reader`): bytes are pushed in pieces of any size
  and the tracks, packets and places to jump to are pulled out, which
  is what a page's `SourceBuffer` does with what the page appends and
  serves a file read front to back as well. Same packets and pictures
  as FFmpeg on the 4 kept files and 6 larger ones. V1 is complete.
- 2026-12-10, change of direction (Andre): the project turns from the
  operating system to the browser as a program for Windows, Linux and
  macOS. The decoders are wanted there unchanged. What changes here: the
  media code must build and run on a normal computer with nothing from
  VROS (the decoder already does: it needs only `alloc`); the `play` app,
  the `audio` permission and the QEMU playing test of V3 wait; sound and
  picture come out through whatever the browser's window layer on the
  host offers, to be agreed with the browser thread; the speed
  expectations of section 5 that speak of QEMU no longer describe what
  Andre will see, the measured numbers on a real processor do.
- The frame-to-screen step (YUV to 0xFFRRGGBB, scaled, in bands for
  threads) is `vros_ui::video::draw`, written by the graphics thread on
  branch `claude/project-thread-dw8hsh` (commits 6d150b9 and 607c086,
  not on main when this was written). This plan writes no converter.
