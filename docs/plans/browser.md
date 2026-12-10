# Plan: the browser, fully our own

Andre, 2026-12-10: "How can we improve the browser without any
dependencies?", then "Lets work on it fully from scratch" and "Even
javascript fully developed not just a small interpreter".

This replaces roadmap decision R3 (no JavaScript in 0.2, Boa later) and
widens M25. The browser becomes a set of VROS crates with no third-party
code on its path, including a complete JavaScript engine. It is built in
stages; each stage is usable by itself, has a test that says whether it
is done, and goes to main when that test passes locally.

**2026-12-10, later: the browser is the product.** Andre: "Lets switch
towards the browser and lets test it locally". The browser now also
builds as a normal desktop program (Windows, Linux, macOS; `cargo run
--release -p web`, docs/DEV_SETUP.md) and that build is the main target
from here on: stages are tried there first, on real sites, on his PC.
The VROS build stays (same sources, same tests). "No third-party code on
its path" keeps its meaning for the engine: pages, styles, layout,
pictures, TLS and JavaScript are ours. The window itself comes from the
desktop through `winit` and `softbuffer`, the two crates the development
tools already used.

## Where it stands (after docs/plans/apps-friendly.md)

Ours already: HTML tokenizer and a flat page model (`vros-html`), HTTP/1.1
with kept connections, cookies, forms, TLS 1.3 (`vros-tls`), layout of
text, links, tables, pictures and form controls (`packages/web`), GIF and
QOI pictures.

Not ours yet, on the browser's path:

| Crate | What for | Replaced in |
|---|---|---|
| `miniz_oxide` | gzip answers, PNG's deflate | B2 |
| `png` (+ `fdeflate`, `flate2`, `crc32fast`, `adler2`, `simd-adler32`) | PNG pictures | B2 |
| `zune-jpeg` (+ `zune-core`) | JPEG pictures | B2 |
| `sha2`, `curve25519-dalek` | TLS hashes and key exchange | B2 |

Text shaping and glyph drawing (`rustybuzz`, `swash`) belong to the whole
system, not the browser; they are not part of this plan.

Two things the present code cannot grow into, so stage B1 rebuilds them:
the page model is a flat list of blocks (CSS and scripts need a tree),
and layout is one pass over that list.

## The crates

| Crate | Holds |
|---|---|
| `vros-html` | tokenizer, tree builder, the DOM tree (an arena of nodes) |
| `vros-css` | CSS tokenizer, parser, selectors, cascade, computed values |
| `vros-layout` | box tree, block, inline, table, flex and grid layout, the paint list |
| `vros-codec` | inflate, Brotli, PNG, JPEG, WebP, (GIF and QOI move here) |
| `vros-tls` | gains its own SHA-2, X25519 and AES-GCM |
| `vros-js` | the JavaScript engine: lexer, parser, bytecode, interpreter, garbage collector, the standard library |
| `vros-web` | what joins them: the event loop, DOM and web interfaces for scripts, loading |
| `packages/web` | the window: tabs, address field, history, downloads |

All `forbid(unsafe_code)` except where a stage says otherwise and Andre
agreed. No kernel change and no new service in any stage below.

## Stages

Sizes are lines of Rust I expect to write, from the size of the same
parts in other engines. They are estimates.

### Pages

| Stage | What | Size | Done when |
|---|---|---|---|
| **B1** Tree and CSS | HTML tree builder (the standard's insertion modes), DOM tree; CSS parser, selectors, cascade, inheritance; block and inline layout with margins, borders, padding, backgrounds, colours, font size, weight and style, `text-align`, lists, `display`, widths and heights; the default style sheet | 9,000 | host tests for parser and cascade; saved copies of 10 reading pages match golden images; M16, M17 and apps tests still pass |
| **B2** Our own decoders | inflate, PNG (all colour types, interlace), JPEG (baseline and progressive), SHA-256/384/512, X25519, AES-GCM; the crates in the table above leave the apps | 6,000 | PngSuite-style pictures made by the test match the old decoders pixel for pixel; RFC vectors for the crypto; a server that only speaks AES-GCM loads; `cargo tree` for `web` shows no decoder or crypto crate |
| **B3** Layout that sites use | floats, `position`, `overflow`, tables by the standard, flexbox, then grid; `@media`; web fonts (`@font-face`, WOFF2 needs Brotli) | 10,000 | golden images of 20 saved pages, among them documentation and forum pages |
| **B4** Network | HTTP/2 (HPACK, streams), Brotli, a page cache on disk, several downloads at once | 5,000 | a local HTTP/2 server serves the test pages; a reload of a cached page makes no request |
| **B5** The window | tabs, history kept on disk, a downloads list, cookies kept on disk, a blocking list for trackers, WebP and SVG pictures; saved logins wait for the encrypted home (M19) | 6,000 | QEMU test: two tabs, history after a restart, a blocked request |

### JavaScript

The measure is **test262**, the language's own conformance suite (about
50,000 tests). Each stage has a share of it to reach; the share is counted
over the whole suite except the optional internationalisation part
(`intl402`).

| Stage | What | Size | test262 |
|---|---|---|---|
| **J1** The core | lexer, parser for the whole syntax, bytecode compiler, interpreter, garbage collector; objects, prototypes, closures, classes, destructuring, spread, template strings, exceptions; `Object`, `Function`, `Array`, `String`, `Number`, `Boolean`, `Symbol`, `Error`, `Math`, `JSON` | 20,000 | 45% |
| **J2** The whole language | iterators and generators, `Promise`, async functions and generators, `Map`, `Set`, weak collections, `Proxy`, `Reflect`, typed arrays and `ArrayBuffer`, `BigInt`, `Date`, regular expressions (our own engine: Unicode, named groups, look-behind), modules, the Annex B web extras | 30,000 | 90%, then 98% |
| **J3** Scripts in pages | the event loop; `document`, nodes, elements, events, timers, `fetch` and `XMLHttpRequest`, forms, `localStorage`, `history`, `location`, style changes that lay the page out again | 20,000 | our own page tests; a chosen part of web-platform-tests |
| **J4** Speed | shapes and inline caches, a faster bytecode; measured on a fixed set of scripts | 8,000 | no loss |

Together about **115,000 lines**. For scale: the rest of VROS is about that
much today.

## What to expect, plainly

- After B1 to B3 reading sites, documentation, forums and search look
  right. After J3 sites that need scripts for menus, forms and loading
  content work. That is most of what a person reads.
- Heavy web apps (office suites, maps, games) need a compiling engine
  and dozens of further interfaces (WebGL, WebAssembly and more). They
  stay out of reach of this plan, with one exception since 2026-12-10:
  YouTube, which has its own section below. A compiler inside the
  engine would also need the kernel to allow memory that is written and
  then run, which is an architecture question for Andre if it ever
  comes up.
- An interpreter of this kind runs scripts 20 to 50 times slower than
  Chrome's compiler does. Pages feel fine; heavy computation does not.
- Scripts from the web are other people's programs. The engine has no
  `unsafe`, each page gets a memory limit, and a page's script reaches
  only the page and the network, as `web` itself does. A process per tab
  is a later step.

## The YouTube target

Andre, 2026-12-10, asked whether a small video player would do: "No not
the small one but actually getting youtube to work from scratch". So
**youtube.com playing a video in `web`** is a named target of this plan.
It is the hardest page there is to aim at, and this section says what
it takes without rounding anything up.

### What YouTube's page needs (looked up 2026-12-10)

- **It can be done by an engine that is not Google's, Apple's or
  Mozilla's.** Ladybird, written from scratch, plays YouTube: its August
  2026 newsletter says videos come as VP9 with Opus in WebM through
  Media Source Extensions, older ones only as H.264, the largest sizes
  only as AV1. YouTube's own help page names only the newest Chrome,
  Firefox and Safari as supported, so nothing is promised to anyone
  else, today or later.
- **Script.** The watch page loads several megabytes of minified script
  written for current browsers: the whole modern language, custom
  elements and shadow DOM, observers, `fetch` with streamed bodies,
  storage, timers, and much of CSS (flexbox, grid, custom properties).
- **Video.** The player's script fetches pieces of video and sound and
  hands them to the browser through Media Source Extensions; the
  browser decodes and shows them in step with the sound. The web player
  gets only YouTube's own streaming protocol (SABR), which its script
  speaks over `fetch`; the browser's side is `fetch` and MSE.
- **Proof of origin.** Video requests from the web player carry a token
  made by BotGuard, a deliberately obscure script that runs in the page
  and examines the browser it runs in. It is ordinary JavaScript, so a
  faithful engine runs it; but it checks many small behaviours of a
  browser, it cannot be tried offline, and whether its token is honoured
  is Google's choice. This is the one part of the target that is not in
  our hands.
- **Not possible:** films and shows that are bought or rented, and
  whatever else is protected by Widevine. That is a closed program from
  Google that cannot be written by anyone else. Ordinary videos are not
  protected that way (to my knowledge; to be confirmed at stage Y2).
  Signing in to a Google account from an unknown browser is often
  refused by Google and is not part of the target.

The decoders, the WebM and MP4 readers and the keeping of sound and
picture in step are built in the thread "Build video playback for
YouTube" (docs/plans/media.md, crate `vros-media`). This plan owns the
engine, the page's interfaces (`<video>`, `HTMLMediaElement`,
`MediaSource`, `SourceBuffer`) and their joining to `vros-media`.

### Stages

They come after J3 and B4 and do not replace anything above.

| Stage | What | Size | Done when |
|---|---|---|---|
| **Y1** The page loads | everything YouTube's scripts ask of a browser before a video starts: custom elements, shadow DOM, templates and slots; Mutation, Intersection and Resize observers; `requestAnimationFrame`; streamed `fetch`, `AbortController`, `URL`, `TextEncoder`, `crypto.getRandomValues` and `crypto.subtle` digests, `performance`; `sessionStorage`, IndexedDB; workers and messages between them; the parts of `Intl` it formats numbers and dates with; canvas 2D (probed by the scripts); CSS custom properties, `calc`, transforms, transitions and animations, icon fonts, inline SVG | 35,000 | on a machine with internet, youtube.com and a watch page show their layout, titles and thumbnails, and the console of `web` shows no script error that stops the page |
| **Y2** A video plays | `<video>` and `<audio>`, `HTMLMediaElement`, Media Source Extensions on `vros-media`; each frame painted into the page as a picture; the BotGuard token accepted | 8,000 | a public video plays at 360p with sound in step, pauses and seeks |
| **Y3** Watchable | speed work on the engine for this page (beyond J4), 720p, quality changes, full screen, captions, H.264 and AAC for old videos, then AV1 (decoders by the media thread) | 10,000 | ten minutes of a 720p video on the reference laptop without the sound breaking; the numbers below measured and written down |

With these the plan grows from about 115,000 to about **170,000
lines**, and the media thread's decoders come on top of that.

Testing: YouTube cannot be saved into the repository, and the test
machines' guest has no internet. Y1 to Y3 are therefore checked two
ways: host and QEMU tests against pages of our own that use the same
interfaces (custom elements, MSE fed from a local server, a worker),
and by hand against the real site on Andre's machine. The second can
break on any day YouTube changes its script.

### Speed, without a compiler and without a graphics card

These are estimates from the size of the work and from what comparable
programs do; each is to be replaced by a measurement when its stage is
built.

- **Scripts.** After J4 this engine is an interpreter with inline
  caches. Such engines run heavy computation 20 to 50 times slower than
  Chrome's compiler; loading a page is less far behind, because much of
  that is parsing and code that runs once. Ladybird, which is further
  along than this plan will be for a long time, reported about 3.9 on
  Speedometer 3 in August 2026, several times below the large browsers.
  My estimate for YouTube's watch page on the reference laptop (Ryzen
  6000 series): ready in 5 to 15 seconds once Y3's speed work is done,
  and slower than that before it.
- **Video.** Decoded on the processor by safe Rust with no vector
  instructions, then converted to RGB, scaled and copied to the screen
  on the processor too. On one core of that laptop: 360p and 480p at 30
  frames a second with room to spare, 720p at 30 likely, 1080p at 30
  doubtful, 60 frames a second no. Decoding on several cores helps VP9
  and AV1 some.
- **Under QEMU on the development PC** (software emulation, 10 to 30
  times slower than the processor itself; WHPX crashes there): the page
  would take minutes and video would not keep time at any size. YouTube
  in VROS is a target for real hardware (H0 to H4), or for a QEMU with
  working acceleration.
- **What would change the picture, each a decision for Andre and none
  taken:** a compiler in the engine (5 to 10 times faster scripts; needs
  `unsafe` and a kernel that allows memory written and then run);
  vector instructions in the decoders (2 to 4 times faster video; needs
  `unsafe`); a graphics driver (H5).

### In short

YouTube is reachable in principle and nobody outside the three large
engines has reached it quickly. The road is J1 to J4, B3, B4, then Y1
to Y3: most of this plan plus about half as much again, and one check
at the end that Google controls.

## Questions for Andre

1. **test262 and web-platform-tests as test inputs.** They are JavaScript
   and HTML files from other projects (BSD licence), used only to test:
   nothing of them ships in VROS. Fetching them at a pinned commit is the
   same kind of thing as the crate test suites of M3. Without them the
   conformance numbers above cannot be measured.
   **Answered 2026-12-10: yes, as test inputs only.**

## Order

B1, B2, J1, B3, J2, J3, B4, J4, Y1, Y2, B5, Y3 (until 2026-12-10: B1,
B2, J1, B3, J2, J3, B4, B5, J4; the YouTube target moved speed ahead of
the window's extras). Pages first because every later stage
shows its result through them; the engine's core early because it is the
longest road.

## Status

- **B1 done** (2026-12-10): `vros-html` builds a tree, `vros-css` and
  `vros-layout` are new, `web` uses them. `cargo xtask test --browser`
  holds ten pages to golden screens. The "saved copies of 10 reading
  pages" of the table above became ten pages written for the test
  (`tests/pages/`): real sites cannot be copied into the repository and
  the test machine's guest has no internet. Size: about 9,400 lines
  with tests. What B1 leaves to B3 is listed in docs/PROGRESS.md.
- **B2 done** (2026-12-10): `vros-tls` has its own SHA-2, X25519 and
  AES-GCM (and so the two AES-GCM cipher suites); the new `vros-codec`
  (`shared/codec`) has inflate with gzip and zlib, PNG and JPEG, and
  `view`, `files` and `web` use it. `png`, `zune-jpeg` and `miniz_oxide`
  are out of the apps; they stay as `vros-codec`'s test partners and in
  `vros-theme`, which is not part of the browser. Beyond the table
  above: JPEG follows the turn a camera notes in Exif, reads CMYK and
  YCCK, and gives the very pixels libjpeg-turbo gives; `web` also undoes
  `Content-Encoding: deflate`. Size: about 3,200 lines and 1,700 of
  tests (the table guessed 6,000).
- Next: J1 (the JavaScript engine's core). Andre agreed on 2026-12-10
  that test262 and web-platform-tests may be used as test inputs only.

Results are in docs/PROGRESS.md.
