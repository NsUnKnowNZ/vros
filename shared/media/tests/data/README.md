# Test data for vros-media

WebM files, with what ffmpeg's own reader and decoder find in them
recorded in `expected.txt`: for each file the number of packets, a
checksum of the packets (track, time, duration, key or not, padding to
drop, contents), the number of pictures its video shows and a checksum
of their samples. `src/webm/tests.rs` reads every file, decodes its
video with vros-vp9 and holds to that file; `cargo xtask fuzz webm`
starts from the files.

`expected.txt` is not written by hand and not from this reader's own
word alone. `cargo xtask media-check --bless` lists every file's packets
with `ffprobe` and decodes its video with `ffmpeg` (tools beside the
build, like QEMU), stops if a packet's track, time, size, key flag or
contents differ, or a sample of a picture, and only then writes the
file.

## The files

Made with ffmpeg 6.1.1 from its built-in test pattern (`testsrc2`, 64x48
at 15 pictures a second, a key frame every 10) and a 440 Hz tone, two
seconds each. Nothing here is anyone's film or music.

| File | Made with | Why |
|---|---|---|
| `plain.webm` | `-c:v libvpx-vp9 -b:v 20k -g 10 -c:a libopus -b:a 16k` | the everyday file: VP9 and Opus, places to jump to listed at the end, the last sound packet in a block group that says how much padding to drop |
| `live.webm` | the same with `-f webm -live 1` | a stream written as it is made: neither the file nor its clusters say their sizes, no length, no places to jump to |
| `dash.webm` | video only, `-dash 1 -reserve_index_space 512` | the layout a video site serves: places to jump to listed before the first cluster, a cluster for each key frame |
| `sound.webm` | sound only, `-cluster_time_limit 500` | Opus alone in short clusters |

The sources were `-f lavfi -i testsrc2=size=64x48:rate=15:duration=2`
and `-f lavfi -i sine=frequency=440:sample_rate=48000:duration=2`.

What ffmpeg does not write (frames laced together in one block, the
three ways; block groups that refer to other blocks; a second file's
start in the middle of a stream; other time scales; elements that lie
about their sizes) is built element by element in the tests themselves.
