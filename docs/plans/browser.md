# Plan: the browser, fully our own

Andre, 2026-12-10: "How can we improve the browser without any
dependencies?", then "Lets work on it fully from scratch" and "Even
javascript fully developed not just a small interpreter".

This replaces roadmap decision R3 (no JavaScript in 0.2, Boa later) and
widens M25. The browser becomes a set of VROS crates with no third-party
code on its path, including a complete JavaScript engine. It is built in
stages; each stage is usable by itself, has a test that says whether it
is done, and goes to main when that test passes locally.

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
- Heavy web apps (video sites, office suites, maps) need a compiling
  engine and dozens of further interfaces (media, WebGL, workers,
  WebAssembly, IndexedDB). They stay out of reach of this plan. A
  compiler inside the engine would also need the kernel to allow memory
  that is written and then run, which is an architecture question for
  Andre if it ever comes up.
- An interpreter of this kind runs scripts 20 to 50 times slower than
  Chrome's compiler does. Pages feel fine; heavy computation does not.
- Scripts from the web are other people's programs. The engine has no
  `unsafe`, each page gets a memory limit, and a page's script reaches
  only the page and the network, as `web` itself does. A process per tab
  is a later step.

## Questions for Andre

1. **test262 and web-platform-tests as test inputs.** They are JavaScript
   and HTML files from other projects (BSD licence), used only to test:
   nothing of them ships in VROS. Fetching them at a pinned commit is the
   same kind of thing as the crate test suites of M3. Without them the
   conformance numbers above cannot be measured.

## Order

B1, B2, J1, B3, J2, J3, B4, B5, J4. Pages first because every later stage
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
- Next: B2 (our own inflate, PNG, JPEG, SHA-2, X25519, AES-GCM).

Results are in docs/PROGRESS.md.
