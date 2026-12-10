//! The style sheet every page starts from: what HTML's elements look
//! like before a page says anything (after the HTML standard's
//! "Rendering" section).

pub const SHEET: &str = r#"
html, body, address, article, aside, blockquote, center, details, dialog, dd, div, dl, dt,
fieldset, figcaption, figure, footer, form, h1, h2, h3, h4, h5, h6, header, hgroup, hr, legend,
main, menu, nav, ol, p, pre, section, summary, ul, optgroup, search, listing, xmp, plaintext,
dir { display: block }
head, script, style, template, title, meta, link, base, noembed, noframes, param, source, track,
area, datalist, svg, math, iframe, canvas, video, audio, object, embed, map, frame, frameset,
dialog:not([open]), [hidden], input[type=hidden], details:not([open]) > :not(summary) {
  display: none
}
body { margin: 8px }
p, dl, blockquote, figure, pre, ul, ol, menu, dir, listing, xmp { margin-top: 1em; margin-bottom: 1em }
blockquote, figure { margin-left: 40px; margin-right: 40px }
dd { margin-left: 40px }
h1 { font-size: 2em; margin: .67em 0; font-weight: bold }
h2 { font-size: 1.5em; margin: .83em 0; font-weight: bold }
h3 { font-size: 1.17em; margin: 1em 0; font-weight: bold }
h4 { margin: 1.33em 0; font-weight: bold }
h5 { font-size: .83em; margin: 1.67em 0; font-weight: bold }
h6 { font-size: .67em; margin: 2.33em 0; font-weight: bold }
ul, ol, menu, dir { padding-left: 40px }
ul ul, ul ol, ol ul, ol ol { margin-top: 0; margin-bottom: 0 }
ol { list-style-type: decimal }
ul ul, ol ul { list-style-type: circle }
ul ul ul, ol ul ul, ul ol ul, ol ol ul { list-style-type: square }
li { display: list-item }
b, strong, th { font-weight: bold }
i, em, cite, var, dfn, address { font-style: italic }
pre, listing, xmp, plaintext { font-family: monospace; font-size: 13px; white-space: pre }
code, kbd, samp, tt { font-family: monospace; font-size: .8125em }
pre code, pre kbd, pre samp, pre tt { font-size: 1em }
small { font-size: smaller }
big { font-size: larger }
sub { vertical-align: sub; font-size: smaller }
sup { vertical-align: super; font-size: smaller }
u, ins { text-decoration: underline }
s, strike, del { text-decoration: line-through }
a:link { color: -vros-link; text-decoration: underline }
center { text-align: -vros-center }
nobr { white-space: nowrap }
mark { background: yellow; color: black }
q::before { content: "\201C" }
q::after { content: "\201D" }
hr { border-top: 1px solid gray; margin: 8px 0 }
table { display: table; border-spacing: 2px; border-collapse: separate; text-indent: 0;
  box-sizing: border-box; text-align: start; white-space: normal; font-size: medium;
  font-weight: normal; font-style: normal; line-height: normal }
thead { display: table-header-group; vertical-align: middle }
tbody { display: table-row-group; vertical-align: middle }
tfoot { display: table-footer-group; vertical-align: middle }
tr { display: table-row; vertical-align: inherit }
td, th { display: table-cell; padding: 1px; vertical-align: inherit }
th { text-align: center }
caption { display: table-caption; text-align: center }
col { display: table-column }
colgroup { display: table-column-group }
table[border] { border: 1px solid gray }
table[border] > tr > td, table[border] > tr > th, table[border] > * > tr > td,
table[border] > * > tr > th { border: 1px solid gray }
table[border="0"], table[border="0"] > tr > td, table[border="0"] > tr > th,
table[border="0"] > * > tr > td, table[border="0"] > * > tr > th { border-style: none }
img, input, button, select, textarea { display: inline-block }
fieldset { border: 2px solid gray; padding: .35em .75em .625em; margin: 0 2px }
legend { padding: 0 2px }
"#;
