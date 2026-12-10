# Test data for vros-codec

Small pictures and packed streams from writers other than this
repository's own code, so that the decoders are checked against
something they were not written alongside. `src/tests.rs` reads them;
so does `cargo xtask fuzz codec`, as its starting inputs, and page 11
of `cargo xtask test --browser` shows the pictures inside VROS.

All of them show the same made-up scene (a colour ramp, a yellow
ellipse, a blue bar, a white line, the word "VROS" and scattered
noise) or a text of repeated sentences, noise and zeros. Nothing here
is anyone else's picture or text.

| Files | Made with |
|---|---|
| `base-*.jpg`, `prog-*.jpg`, `grey*.jpg`, `restart-*.jpg`, `q5.jpg`, `q100.jpg`, `one.jpg`, `wide.jpg`, `tall.jpg`, `big-*.jpg` | Pillow 13.0.0 (libjpeg-turbo 3.2.0): baseline and progressive, 4:4:4, 4:2:2 and 4:2:0, optimised tables, restart markers, qualities 5 to 100 |
| `cmyk.jpg`, `rgb-keep.jpg` | Pillow: Adobe CMYK, and RGB stored without the YCbCr transform |
| `turn-1.jpg` to `turn-8.jpg` | Pillow, with Exif orientation 1 to 8 |
| `odd-*.jpg`, `ycck*.jpg` | ImageMagick 6.9.12 (`convert -sampling-factor ...`, `-interlace JPEG`, `-colorspace CMYK`): sampling factors 1x2, 1x4, 3x1, 4x1 and mixed ones, and YCCK |
| `*.png` | Pillow (libpng): RGB, grey, grey 16-bit, palette, palette with `tRNS`, one bit, RGBA, grey with alpha |
| `interlaced.png` | ImageMagick (`-interlace PNG`): RGBA in seven passes |
| `text.gz`, `named.gz`, `text.zlib`, `fixed.deflate`, `text.raw` | Python 3.13 `gzip` and `zlib` (zlib 1.3): the same text as gzip, gzip with a file name, zlib, bare deflate with the fixed codes only, and unpacked |

The CRC-32 values in `src/tests.rs` (`JPEGS`) are of the red, green and
blue bytes Pillow reads from each JPEG, after
`ImageOps.exif_transpose`: this crate's decoder gives the same bytes.
