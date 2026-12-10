use super::url::Url;
use super::*;
use alloc::vec;

/// The tree of `html`'s body, as [`dom::Dom::dump`] writes it.
fn body(html: &str) -> String {
    let doc = parse(html);
    let b = doc.dom.find(dom::ROOT, "body").unwrap();
    let mut out = String::new();
    for line in doc.dom.dump().lines() {
        out.push_str(line);
        out.push('\n');
    }
    let _ = b;
    let at = out.find("  <body").unwrap();
    out[at..]
        .lines()
        .skip(1)
        .map(|l| l.strip_prefix("    ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn html_head_and_body_are_there_whether_written_or_not() {
    let doc = parse("<title> A  page </title><p>Hello");
    assert_eq!(
        doc.dom.dump(),
        "<html>\n  <head>\n    <title>\n      \" A  page \"\n  <body>\n    <p>\n      \"Hello\"\n"
    );
    assert_eq!(doc.title, "A page");
    let doc = parse(
        "<!doctype html><html lang=en><head><meta charset=utf-8></head><body class=x>Hi</body></html> ",
    );
    assert_eq!(
        doc.dom.dump(),
        "<html lang=\"en\">\n  <head>\n    <meta charset=\"utf-8\">\n  <body class=\"x\">\n    \"Hi \"\n"
    );
    // Nothing at all still has the three.
    assert_eq!(parse("").dom.dump(), "<html>\n  <head>\n  <body>\n");
}

#[test]
fn a_new_paragraph_or_item_ends_the_one_before() {
    assert_eq!(
        body("<p>one<p>two<div>three</div>four"),
        "<p>\n  \"one\"\n<p>\n  \"two\"\n<div>\n  \"three\"\n\"four\""
    );
    assert_eq!(
        body("<ul><li>a<li>b<ul><li>c</ul><li>d</ul>"),
        "<ul>\n  <li>\n    \"a\"\n  <li>\n    \"b\"\n    <ul>\n      <li>\n        \"c\"\n  <li>\n    \"d\""
    );
    assert_eq!(
        body("<dl><dt>t<dd>d<dt>u</dl><h1>a<h2>b</h2>"),
        "<dl>\n  <dt>\n    \"t\"\n  <dd>\n    \"d\"\n  <dt>\n    \"u\"\n<h1>\n  \"a\"\n<h2>\n  \"b\""
    );
    // An end tag with no start: `</p>` makes an empty paragraph, others
    // are dropped; a block's end tag ends what is open inside it.
    assert_eq!(body("a</p></div>b"), "\"a\"\n<p>\n\"b\"");
    assert_eq!(
        body("<div><p>x<span>y</div>z"),
        "<div>\n  <p>\n    \"x\"\n    <span>\n      \"y\"\n\"z\""
    );
}

#[test]
fn tables_get_the_parts_they_imply() {
    assert_eq!(
        body("<table><tr><td>a<td>b<tr><th>c</table>"),
        "<table>\n  <tbody>\n    <tr>\n      <td>\n        \"a\"\n      <td>\n        \"b\"\n    <tr>\n      <th>\n        \"c\""
    );
    assert_eq!(
        body("<table><td>x</table>"),
        "<table>\n  <tbody>\n    <tr>\n      <td>\n        \"x\""
    );
    // What may not stand between a table's parts goes before it.
    assert_eq!(
        body("<table>stray<tr><td>in</td>more<b>bold</b></tr></table>"),
        "\"straymore\"\n<b>\n  \"bold\"\n<table>\n  <tbody>\n    <tr>\n      <td>\n        \"in\""
    );
    // A table in a cell; a cell's end closes what is open in it.
    assert_eq!(
        body("<table><tr><td><p>a<table><tr><td>b</table>c<td>d</table>"),
        "<table>\n  <tbody>\n    <tr>\n      <td>\n        <p>\n          \"a\"\n        <table>\n          <tbody>\n            <tr>\n              <td>\n                \"b\"\n        \"c\"\n      <td>\n        \"d\""
    );
    // A cell with no table means nothing.
    assert_eq!(body("<td>x</td>"), "\"x\"");
}

#[test]
fn bold_is_opened_again_after_a_block_ends_inside_it() {
    assert_eq!(
        body("<p><b>one<p>two</b>three"),
        "<p>\n  <b>\n    \"one\"\n<p>\n  <b>\n    \"two\"\n  \"three\""
    );
    assert_eq!(
        body("<a href=1>x<a href=2>y"),
        "<a href=\"1\">\n  \"x\"\n<a href=\"2\">\n  \"y\""
    );
    // Not into a table cell from outside it.
    assert_eq!(
        body("<b><table><td>x</table>y"),
        "<b>\n  <table>\n    <tbody>\n      <tr>\n        <td>\n          \"x\"\n  \"y\""
    );
}

#[test]
fn void_raw_and_foreign_elements() {
    assert_eq!(
        body("a<br>b<img src=x>c<hr>d</br>"),
        "\"a\"\n<br>\n\"b\"\n<img src=\"x\">\n\"c\"\n<hr>\n\"d\"\n<br>"
    );
    assert_eq!(
        body("x<script>if (a<b) x='</p>';</script><textarea><b>&amp;</textarea>"),
        "\"x\"\n<script>\n  \"if (a<b) x='</p>';\"\n<textarea>\n  \"<b>&amp;\""
    );
    assert_eq!(
        body("<svg><path d=x /><g><circle/></g></svg>z"),
        "<svg>\n  <path d=\"x\">\n  <g>\n    <circle>\n\"z\""
    );
    assert_eq!(
        body("<select><option>a<option value=2>b<div>no</div></select>c"),
        "<select>\n  <option>\n    \"a\"\n  <option value=\"2\">\n    \"bno\"\n\"c\""
    );
}

#[test]
fn what_the_browser_needs_by_number() {
    let doc = parse(
        r#"<html><head><base href="/dir/"><link rel="stylesheet" href="a.css" media="screen">
        <style>p { color: red }</style><link rel="alternate stylesheet" href="no.css">
        <meta http-equiv="Refresh" content="5; URL='next.html'">
        <meta name="color-scheme" content="light dark"></head>
        <body><a href="one">1</a><a name="top">no</a><p id="here">x <a href="two"><img src="p.png" width=20 height="10px" alt="pic"></a>
        <img data-src="late.jpg">"#,
    );
    assert_eq!(doc.base.as_deref(), Some("/dir/"));
    assert_eq!(
        doc.sheets,
        vec![
            Sheet::Link("a.css".into(), "screen".into()),
            Sheet::Text("p { color: red }".into(), String::new())
        ]
    );
    assert_eq!(doc.refresh, Some((5, "next.html".into())));
    assert!(doc.dark_ok);
    assert_eq!(doc.links, vec!["one".to_string(), "two".to_string()]);
    assert_eq!(doc.images.len(), 2);
    assert_eq!(
        doc.images[0],
        Image {
            src: "p.png".into(),
            alt: "pic".into(),
            width: Some(20),
            height: Some(10)
        }
    );
    assert_eq!(doc.images[1].src, "late.jpg");
    // The picture is inside the second link.
    let img = doc.roles.iter().position(|r| *r == Role::Image(0)).unwrap();
    assert_eq!(doc.link_of(img), Some(1));
    let p = doc.dom.by_id("here").unwrap();
    assert_eq!(doc.dom.name(p), "p");
    assert_eq!(doc.link_of(p), None);
}

#[test]
fn forms_and_their_controls() {
    let doc = parse(
        r#"<form action="/search" method="POST">
        <input name=q value="rust os" placeholder="Search" size=30>
        <input type=hidden name=lang value=en>
        <input type=checkbox name=safe checked><input type=checkbox name=ads>
        <input type=radio name=when value=day><input type=radio name=when value=week checked>
        <select name=sort><option value=new>Newest<option selected>Best</option></select>
        <textarea name=note>
two
lines</textarea>
        <button name=go value=1> Find <b>it</b> </button>
        <input type=submit value="Lucky">
        <input type=button value="Script only">
        </form><input name=outside>"#,
    );
    assert_eq!(
        doc.forms,
        vec![Form {
            action: "/search".into(),
            post: true
        }]
    );
    let kinds: Vec<ControlKind> = doc.controls.iter().map(|c| c.kind).collect();
    use ControlKind::*;
    assert_eq!(
        kinds,
        vec![
            Text, Hidden, Checkbox, Checkbox, Radio, Radio, Select, Text, Submit, Submit, Button,
            Text
        ]
    );
    let q = &doc.controls[0];
    assert_eq!((q.label.as_str(), q.size, q.form), ("Search", 30, Some(0)));
    assert_eq!(doc.controls[6].options[1], ("Best".into(), "Best".into()));
    assert_eq!(doc.controls[6].selected, 1);
    assert_eq!(doc.controls[7].value, "two lines");
    assert_eq!(doc.controls[8].label, "Find it");
    assert_eq!(doc.controls[9].label, "Lucky");
    assert_eq!(doc.controls[11].form, None);
    assert_eq!(doc.dom.name(doc.control_node(8).unwrap()), "button");
    // What pressing the first button sends.
    let sent = form::pairs(&doc.controls, 0, Some(8));
    assert_eq!(
        form::query(&sent),
        "q=rust+os&lang=en&safe=on&when=week&sort=Best&note=two+lines&go=1"
    );
    assert_eq!(form::encode("a&b=c/é ~"), "a%26b%3Dc%2F%C3%A9+%7E");
    // A form written between a table's rows still owns the fields in
    // the rows after it; `form=` names one from anywhere.
    let doc = parse(
        r#"<table><form action=a><tr><td><input name=x></td></tr></form></table>
        <form id=f action=b></form><input name=y form=f>"#,
    );
    assert_eq!(doc.controls[0].form, Some(0));
    assert_eq!(doc.controls[1].form, Some(1));
}

#[test]
fn attributes_in_every_form() {
    let t = tokens(r#"<a HREF=x.html title='it&apos;s' data-x checked>"#);
    assert_eq!(
        t[0],
        Token::Start(
            "a".into(),
            vec![
                ("href".into(), "x.html".into()),
                ("title".into(), "it's".into()),
                ("data-x".into(), String::new()),
                ("checked".into(), String::new())
            ],
            false
        )
    );
}

#[test]
fn cookies_go_back_where_they_came_from() {
    use crate::cookies::Jar;
    let mut jar = Jar::default();
    let site = Url::parse("https://shop.example.org/account/login").unwrap();
    jar.set(&site, "sid=abc123; Path=/; Secure; HttpOnly");
    jar.set(&site, "theme=dark; Domain=example.org; Path=/");
    jar.set(&site, "here=1");
    jar.set(&site, "evil=1; Domain=other.net");
    jar.set(&site, "tld=1; Domain=org");
    assert_eq!(jar.len(), 3);
    fn at(jar: &Jar, u: &str) -> Option<String> {
        jar.header(&Url::parse(u).unwrap())
    }
    assert_eq!(
        at(&jar, "https://shop.example.org/account/x").as_deref(),
        Some("sid=abc123; theme=dark; here=1")
    );
    assert_eq!(
        at(&jar, "https://shop.example.org/other").as_deref(),
        Some("sid=abc123; theme=dark")
    );
    // Not over plain HTTP, not to a sibling host unless Domain said so.
    assert_eq!(
        at(&jar, "http://shop.example.org/").as_deref(),
        Some("theme=dark")
    );
    assert_eq!(
        at(&jar, "https://www.example.org/").as_deref(),
        Some("theme=dark")
    );
    assert_eq!(at(&jar, "https://badexample.org/"), None);
    // The same name again replaces; a date long past deletes.
    jar.set(&site, "theme=light; Domain=example.org; Path=/");
    jar.set(&site, "sid=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
    jar.set(&site, "here=; Max-Age=0");
    assert_eq!(
        at(&jar, "https://shop.example.org/account/x").as_deref(),
        Some("theme=light")
    );
}

#[test]
fn urls() {
    let base = Url::parse("http://example.org/docs/a/page.html?x=1#top").unwrap();
    assert_eq!(base.path, "/docs/a/page.html?x=1");
    assert_eq!(base.port, 80);
    let j = |l: &str| base.join(l).unwrap().to_string();
    assert_eq!(j("b.html"), "http://example.org/docs/a/b.html");
    assert_eq!(j("../c.html"), "http://example.org/docs/c.html");
    assert_eq!(j("/root"), "http://example.org/root");
    assert_eq!(j("?q=2"), "http://example.org/docs/a/page.html?q=2");
    assert_eq!(j("//other.net/x"), "http://other.net/x");
    assert_eq!(j("https://secure.net:8443/"), "https://secure.net:8443/");
    assert_eq!(
        Url::parse("10.0.2.2:8080").unwrap().to_string(),
        "http://10.0.2.2:8080/"
    );
    assert_eq!(Url::parse("ftp://x"), None);
    // Found by `cargo xtask fuzz`: a host cannot hold a colon (this one
    // printed as an address that did not read back), an empty port is no
    // port, and an address in brackets keeps them.
    assert_eq!(Url::parse("http://user@example.com::080/a"), None);
    assert_eq!(Url::parse("http://example.com:/a"), None);
    assert_eq!(Url::parse("http://a b/"), None);
    let v6 = Url::parse("https://[::1]:8443/x").unwrap();
    assert_eq!((v6.host.as_str(), v6.port), ("[::1]", 8443));
    assert_eq!(
        Url::parse("https://[::1]/").unwrap().to_string(),
        "https://[::1]/"
    );
    assert_eq!(Url::parse("https://[::1]x/"), None);
    assert_eq!(Url::parse("https://[zz]/"), None);
}

#[test]
fn http_answers() {
    let r = crate::http::parse(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=UTF-8\r\nContent-Length: 5\r\n\r\nhello world",
    )
    .unwrap();
    assert_eq!((r.status, r.body.as_slice()), (200, &b"hello"[..]));
    assert_eq!(r.content_type, "text/html; charset=utf-8");
    let r = crate::http::parse(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n7;x=1\r\n, world\r\n0\r\n\r\n",
    )
    .unwrap();
    assert_eq!(r.body, b"hello, world");
    let r = crate::http::parse(b"HTTP/1.0 302 Found\r\nLocation: /next\r\n\r\n").unwrap();
    assert_eq!(r.redirect(), Some("/next"));
    assert!(crate::http::parse(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort").is_err());
    assert!(crate::http::parse(b"SSH-2.0\r\n\r\n").is_err());
    let r = crate::http::parse(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=iso-8859-1\r\n\r\ncaf\xe9",
    )
    .unwrap();
    assert_eq!(r.text(), "caf\u{e9}");
}

#[test]
fn requests_and_answers_on_a_kept_connection() {
    use crate::http::{Request, complete, parse};
    let r = Request {
        host: "example.org",
        path: "/find",
        cookie: Some("sid=1"),
        form: Some("q=a+b"),
        picture: false,
        gzip: true,
        range: None,
    };
    let text = String::from_utf8(r.bytes()).unwrap();
    assert!(
        text.starts_with("POST /find HTTP/1.1\r\nHost: example.org\r\n"),
        "{text}"
    );
    assert!(text.contains("\r\nCookie: sid=1\r\n"));
    assert!(text.contains("\r\nContent-Length: 5\r\n"));
    assert!(text.contains("\r\nAccept-Encoding: gzip, deflate\r\n"));
    assert!(text.ends_with("\r\n\r\nq=a+b"));
    // Two answers one after the other: each is counted on its own.
    let one = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2; Path=/\r\n\r\nhello";
    let two = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Encoding: gzip\r\n\r\n3\r\nabc\r\n0\r\nX: y\r\n\r\n";
    let mut raw = one.to_vec();
    raw.extend_from_slice(two);
    for cut in 0..one.len() {
        assert_eq!(complete(&raw[..cut]), None, "cut at {cut}");
    }
    assert_eq!(complete(&raw), Some(one.len()));
    let first = parse(&raw[..one.len()]).unwrap();
    assert_eq!(first.cookies, vec!["a=1", "b=2; Path=/"]);
    assert!(first.keep);
    for cut in 0..two.len() {
        assert_eq!(complete(&two[..cut]), None, "cut at {cut}");
    }
    assert_eq!(complete(two), Some(two.len()));
    let second = parse(two).unwrap();
    assert_eq!(
        (second.body.as_slice(), second.encoding.as_str()),
        (&b"abc"[..], "gzip")
    );
    // No length: only the connection's end ends it, and it is not kept.
    let open = b"HTTP/1.1 200 OK\r\n\r\nbody";
    assert_eq!(complete(open), None);
    assert!(!parse(open).unwrap().keep);
    assert!(
        !parse(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            .unwrap()
            .keep
    );
    assert_eq!(complete(b"HTTP/1.1 304 Not Modified\r\n\r\n"), Some(29));
    let named = parse(
        b"HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=\"a.zip\"\r\nContent-Length: 0\r\n\r\n",
    )
    .unwrap();
    assert_eq!(named.file_name.as_deref(), Some("a.zip"));
    // Bytes that are not UTF-8, with nothing saying they are: Latin-1.
    assert_eq!(crate::http::text("text/html", b"caf\xe9"), "caf\u{e9}");
}

#[test]
fn character_references() {
    use crate::entities::decode;
    assert_eq!(
        decode("a &amp; b &lt;c&gt; &#233; &#x2014; &minus;5 1&thinsp;000 na&iuml;ve"),
        "a & b <c> é — −5 1\u{2009}000 naïve"
    );
    // Not a reference: left as written.
    assert_eq!(decode("AT&T &nosuch; & &#; &"), "AT&T &nosuch; & &#; &");
    // Without the semicolon, as old pages have them.
    assert_eq!(decode("&copy 2026"), "© 2026");
}

#[test]
fn the_names_are_in_order_for_the_search() {
    assert!(crate::entities::names_sorted());
}

#[test]
fn formatting_left_open_does_not_pile_up() {
    // Three alike are opened again in the next paragraph, not more.
    let doc = crate::parse("<p><b><b><b><b><b>x<p>y");
    let dom = &doc.dom;
    let depth = |mut n: usize| {
        let mut d = 0;
        while let Some(p) = dom.parent(n) {
            d += 1;
            n = p;
        }
        d
    };
    let deepest = (0..dom.nodes.len()).map(depth).max().unwrap();
    // html, body, p, five b, the text; in the second p three b.
    assert_eq!(deepest, 9);
    let last = dom.nodes.len() - 1;
    assert_eq!(depth(last), 7);
    // Thousands of paragraphs that never close their <b> and <i>.
    let mut html = alloc::string::String::new();
    for i in 0..4000 {
        html.push_str("<p>Some <b>bold <i class=c");
        html.push_str(&alloc::format!("{}", i % 40));
        html.push_str(">and");
    }
    let doc = crate::parse(&html);
    let dom = &doc.dom;
    let deepest = (0..dom.nodes.len())
        .map(|mut n| {
            let mut d = 0;
            while let Some(p) = dom.parent(n) {
                d += 1;
                n = p;
            }
            d
        })
        .max()
        .unwrap();
    // The page, html, body, p; 24 opened again and the new one; text.
    assert!(deepest <= 4 + 25 + 1, "{deepest}");
}
