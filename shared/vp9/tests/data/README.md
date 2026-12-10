# Test data for vros-vp9

VP9 streams as IVF files, with the pictures the reference decoder
(libvpx) shows for them recorded in `expected.txt`: for each clip the
number of pictures and a checksum of all their samples. `src/tests.rs`
decodes every clip and holds to that file; `cargo xtask fuzz vp9` starts
from the clips.

`expected.txt` is not written by hand and not from this decoder's own
output. `cargo xtask media-check --bless` decodes every clip here with
libvpx (through the `ffmpeg` on the machine, a tool beside the build like
QEMU) and with vros-vp9, stops if any sample differs, and writes the file
from libvpx's pictures.

## Clips from the reference encoder

Made with ffmpeg 6.1.1 (libvpx 1.14) from its built-in test pattern
(`testsrc2`: colour bars, a moving gradient and a running clock), plain
or with noise (`noise=alls=24:allf=t+u`). Nothing here is anyone's film.
All are 4:2:0, 8 bits.

| File | Size | Encoder settings | Why |
|---|---|---|---|
| `plain.ivf` | 176x144, 30 frames | `-b:v 150k` | the everyday path |
| `odd.ivf` | 177x99, noise | `-b:v 200k` | odd sizes: blocks that hang over the edges |
| `tiny.ivf` | 10x6 | `-b:v 50k` | smaller than one block |
| `lossless.ivf` | 96x64, noise | `-lossless 1` | the Walsh-Hadamard transform |
| `arf.ivf` | 176x144, noise, 2 passes | `-b:v 150k -auto-alt-ref 1 -lag-in-frames 16` | hidden frames, superframes, prediction from two frames |
| `layers.ivf` | 176x144, noise, 2 passes | `-b:v 150k -auto-alt-ref 6 -lag-in-frames 25 -enable-tpl 1 -cpu-used 2` | layered hidden frames shown later ("show existing frame") |
| `tiles.ivf` | 512x96 | `-b:v 300k -tile-columns 1 -frame-parallel 0` | two columns of tiles |
| `resilient.ivf` | 176x144 | `-b:v 150k -error-resilient default` | error-resilient frames (no learning between frames) |
| `aq.ivf` | 176x144, noise | `-b:v 200k -aq-mode 3 -deadline realtime -cpu-used 5` | segments that are predicted from the frame before |
| `aq1.ivf` | 176x144, noise, 2 passes | `-b:v 150k -aq-mode 1 -auto-alt-ref 1` | segments with their own quantisers |
| `sharp.ivf` | 176x144 | `-b:v 60k -sharpness 7` | the loop filter's sharpness limits |
| `fast.ivf` | 176x144, noise | `-b:v 200k -deadline realtime -cpu-used 8` | the encoder's fastest choices |
| `high.ivf` | 96x96, noise | `-crf 4 -b:v 0` | large coefficients |
| `low.ivf` | 176x144 | `-crf 63 -b:v 0` | the coarsest quantiser, strongest filtering |
| `keys.ivf` | 176x144 | `-b:v 150k -g 5` | a key frame every five frames |
| `hd.ivf` | 1280x720, 3 frames | `-crf 50 -b:v 0 -tile-columns 2 -cpu-used 4` | a real size: four tile columns, 64x64 blocks |

Each was made like this (two passes: the same line once with `-pass 1`
and once with `-pass 2`):

```text
ffmpeg -f lavfi -i testsrc2=size=176x144:rate=30:duration=1,format=yuv420p \
       -c:v libvpx-vp9 -b:v 150k -f ivf plain.ivf
```

## Made-up streams

The reference encoder never uses some parts of the format: rows of
tiles, frames predicted from a picture of another size, intra-only
frames, most per-segment settings, the bilinear filter. `made-*.ivf`
reach them. They come from this crate's own stream writer (the `generate`
feature, `src/generate.rs`): it makes up a frame's header within the
format's rules and then runs the decoder on bits made up as it asks for
them, recording each, so the result is a valid stream of noise that
wanders through the whole format. The number in the name is the seed;
each has 60 frames.

A made-up stream proves something only because another decoder reads it:
`cargo xtask media-check --keep SEED` writes one here after libvpx and
vros-vp9 have shown the same pictures for it, and
`cargo xtask media-check --made FIRST LAST` compares the two decoders on
any number of fresh seeds without keeping them (1,560 streams of 60 and
80 frames were compared that way when the decoder was written, with no
difference).

`src/tests.rs` also checks that the clips together use every part of the
format the decoder tells apart (`vros_vp9::seen`).
