//! Layout checked on the host with a font in which every letter is
//! half its size wide, reaches 0.8 of its size above the baseline and
//! 0.2 below: at 16 pixels a letter is 8 wide and a line 16 high.

use crate::{Font, Host, Nat, Page, What, layout};
use alloc::string::String;
use alloc::vec::Vec;
use vros_css::cascade::{Env, cascade};
use vros_css::select::Scene;
use vros_css::sheet::Media;
use vros_css::value::Color;

struct Fake {
    images: Vec<Nat>,
}

impl Host for Fake {
    fn width(&mut self, font: &Font, text: &str) -> f32 {
        text.chars().count() as f32 * font.size * 0.5
    }

    fn metrics(&mut self, font: &Font) -> (f32, f32) {
        (font.size * 0.8, font.size * 0.2)
    }

    fn image(&mut self, i: usize) -> Nat {
        self.images.get(i).copied().unwrap_or(Nat::Waiting)
    }

    fn control(&mut self, _: usize, font: &Font) -> (f32, f32) {
        (font.size * 5.0, font.size * 1.5)
    }
}

fn page_with(html: &str, width: f32, scale: f32, images: &[Nat]) -> Page {
    let doc = vros_html::parse(html);
    let sheets: Vec<vros_css::sheet::Sheet> = doc
        .sheets
        .iter()
        .filter_map(|s| match s {
            vros_html::Sheet::Text(t, _) => Some(vros_css::parse(t)),
            vros_html::Sheet::Link(..) => None,
        })
        .collect();
    let refs: Vec<&vros_css::sheet::Sheet> = sheets.iter().collect();
    let env = Env {
        media: Media {
            width: width / scale,
            height: 600.0,
            dark: false,
        },
        text: Color::BLACK,
        link: Color::rgb(0, 0, 238),
    };
    let scene = Scene {
        dom: &doc.dom,
        hover: None,
        focus: None,
        checked: &|_| false,
    };
    let styles = cascade(&doc.dom, &vros_css::default_sheet(), &refs, &env, &scene);
    let mut host = Fake {
        images: images.to_vec(),
    };
    layout(&doc, &styles, &mut host, width, scale)
}

fn page(html: &str, width: f32) -> Page {
    page_with(html, width, 1.0, &[])
}

/// The page's items, one per line.
fn dump(html: &str, width: f32) -> String {
    page(html, width).dump()
}

/// The page's text items only: `text@x,y`.
fn texts(p: &Page) -> Vec<String> {
    p.items
        .iter()
        .filter_map(|it| match &it.what {
            What::Text { text, .. } => Some(alloc::format!("{text}@{},{}", it.x, it.y)),
            _ => None,
        })
        .collect()
}

const PLAIN: &str = "<style>body { margin: 0 } p { margin: 0 }</style>";

#[test]
fn a_paragraph_and_its_margins() {
    // The paragraph's margin goes through the body to the top.
    let p = page("<body style='margin:0'><p>hello world</p>", 800.0);
    assert_eq!(p.dump(), "text \"hello world\" at 0,16 88x16\n");
    assert_eq!(p.height, 48.0);
    // The body's own margin joins it too: the larger one counts.
    let p = page("<p>hello</p><p>world</p>", 800.0);
    assert_eq!(texts(&p), ["hello@8,16", "world@8,48"]);
    assert_eq!(p.height, 80.0);
    // Padding keeps margins apart.
    let p = page("<body style='margin:0;padding:1px'><p>a</p>", 800.0);
    assert_eq!(texts(&p), ["a@1,17"]);
    assert_eq!(p.height, 50.0);
    // An empty block's margins join each other and its neighbours'.
    let p = page(
        "<body style='margin:0'><p>a</p><div style='margin:30px 0'></div><p>b</p>",
        800.0,
    );
    assert_eq!(texts(&p), ["a@0,16", "b@0,62"]);
}

#[test]
fn lines_break_where_the_width_ends() {
    let html = alloc::format!("{PLAIN}<p>hello world, this is text</p>");
    let p = page(&html, 100.0);
    assert_eq!(texts(&p), ["hello world,@0,0", "this is text@0,16"]);
    assert_eq!(p.height, 32.0);
    // White space collapses, also across elements.
    let html = alloc::format!("{PLAIN}<p>  a  <b> b </b>  c  </p>");
    let p = page(&html, 800.0);
    assert_eq!(texts(&p), ["a @0,0", "b @16,0", "c@32,0"]);
    // A word longer than a line is cut.
    let html = alloc::format!("{PLAIN}<p>ab abcdefghijkl</p>");
    let p = page(&html, 40.0);
    assert_eq!(texts(&p), ["ab@0,0", "abcde@0,16", "fghij@0,32", "kl@0,48"]);
    // `<br>` ends a line; one at the end adds none.
    let html = alloc::format!("{PLAIN}<p>a<br>b<br><br>c<br></p>");
    let p = page(&html, 800.0);
    assert_eq!(texts(&p), ["a@0,0", "b@0,16", "c@0,48"]);
    assert_eq!(p.height, 64.0);
    // `nowrap` keeps a line whole.
    let html = alloc::format!("{PLAIN}<p style='white-space:nowrap'>aaa bbb ccc</p>");
    assert_eq!(texts(&page(&html, 40.0)), ["aaa bbb ccc@0,0"]);
}

#[test]
fn preformatted_text_keeps_its_lines() {
    let html = alloc::format!("{PLAIN}<pre style='margin:0;font-size:16px'>a  b\n\tc\n</pre>");
    let p = page(&html, 800.0);
    assert_eq!(texts(&p), ["a  b@0,0", "        c@0,16"]);
    assert_eq!(p.height, 32.0);
}

#[test]
fn text_lines_up_left_centre_and_right() {
    let html = alloc::format!(
        "{PLAIN}<p style='text-align:center'>abcd</p><p style='text-align:right'>abcd</p>\
         <p style='text-indent:20px'>ab cd</p>"
    );
    let p = page(&html, 100.0);
    assert_eq!(texts(&p), ["abcd@34,0", "abcd@68,16", "ab cd@20,32"]);
}

#[test]
fn a_box_has_margin_border_padding_and_content() {
    let html = "<body style='margin:0'><div style='margin:10px;padding:5px;border:2px solid #f00;\
                background:#00f;width:100px'>x</div>";
    assert_eq!(
        dump(html, 800.0),
        "fill #0000ff at 10,10 114x30\n\
         fill #ff0000 at 10,10 114x2\n\
         fill #ff0000 at 122,10 2x30\n\
         fill #ff0000 at 10,38 114x2\n\
         fill #ff0000 at 10,10 2x30\n\
         text \"x\" at 17,17 8x16\n"
    );
    // `border-box` counts padding and border into the width.
    let html = "<body style='margin:0'><div style='padding:5px;box-sizing:border-box;width:100px;\
                height:50px;background:#00f'>x</div>";
    assert_eq!(
        dump(html, 800.0),
        "fill #0000ff at 0,0 100x50\ntext \"x\" at 5,5 8x16\n"
    );
    // Automatic margins centre a box of a set width.
    let html =
        "<body style='margin:0'><div style='margin:0 auto;max-width:200px;background:#00f'>x</div>";
    assert_eq!(
        dump(html, 800.0),
        "fill #0000ff at 300,0 200x16\ntext \"x\" at 300,0 8x16\n"
    );
    // A percentage is of the containing block.
    let html = "<body style='margin:0 100px'><div style='width:50%;background:#00f'>x</div>";
    assert_eq!(
        dump(html, 800.0),
        "fill #0000ff at 100,0 300x16\ntext \"x\" at 100,0 8x16\n"
    );
}

#[test]
fn text_beside_blocks_gets_a_block_of_its_own() {
    let html =
        alloc::format!("{PLAIN}<div>one<p>two</p>three <span>four<div>five</div>six</span></div>");
    let p = page(&html, 800.0);
    assert_eq!(
        texts(&p),
        [
            "one@0,0",
            "two@0,16",
            "three @0,32",
            "four@48,32",
            "five@0,48",
            "six@0,64"
        ]
    );
}

#[test]
fn inline_boxes_have_backgrounds_sizes_and_raises() {
    let html = alloc::format!(
        "{PLAIN}<p>a<span style='background:#ff0;padding:0 4px'>b</span>c<sup style='font-size:8px'>2</sup></p>"
    );
    assert_eq!(
        dump(&html, 800.0),
        "fill #ffff00 at 8,0 16x16\n\
         text \"a\" at 0,0 8x16\n\
         text \"b\" at 12,0 8x16\n\
         text \"c\" at 24,0 8x16\n\
         text \"2\" at 32,4 4x8\n"
    );
    // A larger font makes its line taller; baselines agree.
    let html = alloc::format!("{PLAIN}<p>a<span style='font-size:32px'>B</span></p><p>c</p>");
    let p = page(&html, 800.0);
    assert_eq!(texts(&p), ["a@0,13", "B@8,0", "c@0,32"]);
    // `line-height` sets the height of each line.
    let html = alloc::format!("{PLAIN}<p style='line-height:2'>a<br>b</p>");
    assert_eq!(texts(&page(&html, 800.0)), ["a@0,8", "b@0,40"]);
}

#[test]
fn inline_blocks_and_pictures_stand_in_the_line() {
    let html = alloc::format!(
        "{PLAIN}<p>ab <span style='display:inline-block;width:50px;height:30px;background:#0f0'></span> cd</p>"
    );
    assert_eq!(
        dump(&html, 800.0),
        "fill #00ff00 at 24,0 50x30\ntext \"ab \" at 0,17 24x16\ntext \" cd\" at 74,17 24x16\n"
    );
    // An inline block is as wide as what it holds.
    let html = alloc::format!(
        "{PLAIN}<p>ab <span style='display:inline-block;background:#0f0'>xyz</span></p>"
    );
    assert_eq!(
        dump(&html, 800.0),
        "fill #00ff00 at 24,0 24x16\ntext \"xyz\" at 24,0 24x16\ntext \"ab \" at 0,0 24x16\n"
    );
    // A picture: its own size, then scaled to what is set, never
    // wider than its place. It stands on the baseline, so the line
    // keeps the room letters need below it.
    let images = [
        Nat::Size(100, 50),
        Nat::Size(100, 50),
        Nat::Size(400, 100),
        Nat::Missing,
        Nat::Waiting,
    ];
    let html = alloc::format!(
        "{PLAIN}<p><img src=a><img src=b width=50><img src=c><img src=d alt='not there'><img src=e></p>"
    );
    let p = page_with(&html, 200.0, 1.0, &images);
    assert_eq!(
        p.dump(),
        "image 0 at 0,0 100x50\nimage 1 at 100,25 50x25\nimage 2 at 0,53 200x50\ntext \"not there\" at 0,106 72x16\n"
    );
    // A picture that is a block can be centred.
    let html = alloc::format!("{PLAIN}<img src=a style='display:block;margin:0 auto'>");
    let p = page_with(&html, 200.0, 1.0, &images);
    assert_eq!(p.dump(), "image 0 at 50,0 100x50\n");
    // Twice the scale: twice the pixels.
    let p = page_with(&html, 400.0, 2.0, &images);
    assert_eq!(p.dump(), "image 0 at 100,0 200x100\n");
}

#[test]
fn lists_have_marks() {
    let html = "<body style='margin:0'><ul style='margin:0'><li>one<li>two</ul>\
                <ol style='margin:0' start=9><li>a<li>b<li value=3>c</ol>";
    let p = page(html, 800.0);
    assert_eq!(
        p.dump(),
        "text \"one\" at 40,0 24x16\nbullet at 26,6 5x5\ntext \"two\" at 40,16 24x16\nbullet at 26,22 5x5\n\
         text \"a\" at 40,32 8x16\ntext \"9.\" at 18,32 16x16\ntext \"b\" at 40,48 8x16\n\
         text \"10.\" at 10,48 24x16\ntext \"c\" at 40,64 8x16\ntext \"3.\" at 18,64 16x16\n"
    );
}

#[test]
fn tables_size_their_columns() {
    // As wide as the cells need.
    let html = "<body style='margin:0'><table cellspacing=0 cellpadding=0>\
                <tr><td>aa<td>bbbb<tr><td>c<td>d</table>";
    let p = page(html, 800.0);
    assert_eq!(texts(&p), ["aa@0,0", "bbbb@16,0", "c@0,16", "d@16,16"]);
    assert_eq!(p.height, 32.0);
    // Spacing and padding by default: 2 between, 1 inside.
    let html = "<body style='margin:0'><table><tr><td>aa<td>b</table>";
    assert_eq!(texts(&page(html, 800.0)), ["aa@3,3", "b@23,3"]);
    // Too little room: columns give way by how much they can.
    let html = "<body style='margin:0'><table cellspacing=0 cellpadding=0>\
                <tr><td>aa aa aa aa<td>bb bb</table>";
    let p = page(html, 88.0);
    assert_eq!(
        texts(&p),
        ["aa aa@0,0", "aa aa@0,16", "bb@58,0", "bb@58,16"]
    );
    // A set width is shared out; a cell can span columns and rows.
    let html = "<body style='margin:0'><table cellspacing=0 cellpadding=0 width=200>\
                <tr><td colspan=2 bgcolor=#ff0000>top<tr><td rowspan=2>ab<td>cd<tr><td>ef</table>";
    assert_eq!(
        dump(html, 800.0),
        "fill #ff0000 at 0,0 200x16\ntext \"top\" at 0,0 24x16\ntext \"ab\" at 0,24 16x16\n\
         text \"cd\" at 100,16 16x16\ntext \"ef\" at 100,32 16x16\n"
    );
    // Borders, a caption, and a table in the middle.
    let html = "<body style='margin:0'><table border=1 cellspacing=0 cellpadding=0 align=center>\
                <caption>cap</caption><tr><td>abcd</table>";
    let p = page(html, 100.0);
    assert_eq!(texts(&p), ["cap@38,0", "abcd@34,18"]);
    assert_eq!(p.height, 36.0);
}

#[test]
fn table_parts_without_a_table_get_one() {
    let html = alloc::format!(
        "{PLAIN}<div style='display:table-cell'>ab</div><div style='display:table-cell'>cd</div><p>x</p>"
    );
    assert_eq!(texts(&page(&html, 800.0)), ["ab@0,0", "cd@16,0", "x@0,16"]);
}

#[test]
fn a_flex_row_is_a_line_of_boxes_and_a_column_a_stack() {
    let html = alloc::format!(
        "{PLAIN}<div style='display:flex'><div>one</div><div style='padding:0 8px'>two<br>2</div>text</div>\
         <div style='display:flex;flex-direction:column'><div>a</div><div>b</div></div>"
    );
    assert_eq!(
        texts(&page(&html, 800.0)),
        [
            "one@0,0",
            "two@32,0",
            "2@32,16",
            "text@64,0",
            "a@0,32",
            "b@0,48"
        ]
    );
}

#[test]
fn hidden_things_take_no_room_or_no_ink() {
    let html = alloc::format!(
        "{PLAIN}<p>a</p><p style='display:none'>b</p><p style='visibility:hidden'>c</p>\
         <p style='position:absolute;left:-9999px'>d</p>\
         <p style='overflow:hidden;height:0'>e</p><script>f</script><p hidden>g</p><p>h</p>"
    );
    assert_eq!(texts(&page(&html, 800.0)), ["a@0,0", "h@0,32"]);
}

#[test]
fn names_on_the_page_are_found() {
    let html = alloc::format!(
        "{PLAIN}<p id=one>a</p><p>b <a name=two>c</a><br><span id=three>d</span></p>"
    );
    let p = page(&html, 800.0);
    assert_eq!(
        p.anchors,
        [
            (String::from("one"), 0.0),
            (String::from("two"), 16.0),
            (String::from("three"), 32.0)
        ]
    );
}

#[test]
fn links_and_controls_carry_what_they_are() {
    let html = alloc::format!(
        "{PLAIN}<p><a href=x>go <b>now</b></a> <input name=q> <button>ok</button></p>"
    );
    let p = page(&html, 800.0);
    let links: Vec<Option<usize>> = p.items.iter().map(|i| i.link).collect();
    // What stands in a line as one thing comes before the line's text.
    assert_eq!(links, [None, None, Some(0), Some(0), None, None]);
    assert_eq!(
        p.dump(),
        "control 0 at 56,0 80x24\ncontrol 1 at 144,0 80x24\ntext \"go \" at 0,4 24x16\n\
         text \"now\" at 24,4 24x16\ntext \" \" at 48,4 8x16\ntext \" \" at 136,4 8x16\n"
    );
    // The link's own colour and line.
    match &p.items[2].what {
        What::Text {
            color, underline, ..
        } => {
            assert_eq!(*color, Color::rgb(0, 0, 238));
            assert!(underline);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_page_background_covers_the_window() {
    let p = page("<body bgcolor=#102030>x", 100.0);
    assert_eq!(p.background, Some(Color::rgb(0x10, 0x20, 0x30)));
    assert_eq!(page("<p>x", 100.0).background, None);
}

#[test]
fn deep_and_odd_pages_do_not_break_it() {
    let mut html = String::new();
    for _ in 0..400 {
        html.push_str("<div><span>");
    }
    html.push('x');
    let _ = page(&html, 300.0);
    let _ = page(
        "<table><td><table><td><table><tr><td rowspan=5 colspan=9>x</table></table>y</table>",
        10.0,
    );
    let _ = page("<table><caption><tr></table><tr><td>", 0.0);
    let _ = page(
        "<p style='width:-5px;padding:99%'>x <img src=a width=0>",
        3.0,
    );
}

#[test]
fn center_centres_blocks_and_tables_too() {
    let html = alloc::format!(
        "{PLAIN}<center><div style='width:100px;background:#111'>ab</div>\
         <table cellspacing=0 cellpadding=0><tr><td>abcd</table></center>"
    );
    assert_eq!(
        dump(&html, 400.0),
        "fill #111111 at 150,0 100x16\ntext \"ab\" at 192,0 16x16\ntext \"abcd\" at 184,16 32x16\n"
    );
    // The same with the attribute; a paragraph's own lines only.
    let html = alloc::format!("{PLAIN}<div align=center><p style='width:100px'>ab</p></div>");
    assert_eq!(dump(&html, 400.0), "text \"ab\" at 192,0 16x16\n");
    let html = alloc::format!(
        "{PLAIN}<p align=center><span style='display:block;width:100px'>ab</span></p>"
    );
    assert_eq!(dump(&html, 400.0), "text \"ab\" at 42,0 16x16\n");
}

#[test]
fn a_column_with_a_set_width_keeps_it() {
    let html = alloc::format!(
        "{PLAIN}<table width=400 cellspacing=0 cellpadding=0><tr><td width=100>ab<td>cd<td>ef</table>"
    );
    assert_eq!(
        texts(&page(&html, 800.0)),
        ["ab@0,0", "cd@100,0", "ef@250,0"]
    );
    // Too narrow for what it holds: it is as wide as that.
    let html = alloc::format!(
        "{PLAIN}<table cellspacing=0 cellpadding=0><tr><td width=10>abcd<td>cd</table>"
    );
    assert_eq!(texts(&page(&html, 800.0)), ["abcd@0,0", "cd@32,0"]);
}

#[test]
fn a_rounded_border_is_two_rounded_fills() {
    let html = alloc::format!(
        "{PLAIN}<div style='border:2px solid #333;border-radius:8px;background:#eee;width:60px'>ab</div>"
    );
    let p = page(&html, 400.0);
    assert_eq!(
        p.dump(),
        "fill #333333 at 0,0 64x20\nfill #eeeeee at 2,2 60x16\ntext \"ab\" at 2,2 16x16\n"
    );
    assert_eq!(
        p.items[0].what,
        What::Fill {
            color: Color::rgb(0x33, 0x33, 0x33),
            radius: 8.0
        }
    );
}

#[test]
fn a_box_floated_right_stands_at_the_right() {
    let html = alloc::format!(
        "{PLAIN}<div><span style='float:right'>menu</span><span style='float:right'>x</span>title</div>"
    );
    assert_eq!(
        texts(&page(&html, 400.0)),
        ["menu@368,0", "x@360,0", "title@0,0"]
    );
}
