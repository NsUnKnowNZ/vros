use super::url::Url;
use super::*;
use alloc::vec;

#[test]
fn a_page_becomes_blocks() {
    let doc = parse(
        r#"<!DOCTYPE html><html><head><title>A  &amp; B</title>
        <style>p { color: red }</style><script>if (a < b) { x() }</script></head>
        <body><h1>Hello</h1>
        <p>One <b>bold</b> and <a href="/two.html">a link</a>.</p>
        <ul><li>first<li>second</ul>
        <ol start="3"><li>third</li></ol>
        <pre>  keep
  spaces</pre>
        <hr><p>caf&eacute; &#233; &#x2014; &copy;</p>
        <!-- not shown --></body></html>"#,
    );
    assert_eq!(doc.title, "A & B");
    assert_eq!(doc.links, vec!["/two.html"]);
    let texts: Vec<String> = doc.blocks.iter().map(|b| b.text()).collect();
    assert_eq!(
        texts,
        vec![
            "Hello",
            "One bold and a link.",
            "first",
            "second",
            "third",
            "  keep\n  spaces",
            "",
            "café é — ©"
        ]
    );
    assert_eq!(doc.blocks[0].kind, Kind::Heading(1));
    let p = &doc.blocks[1];
    assert!(p.runs.iter().any(|r| r.text == "bold" && r.style.bold));
    assert!(
        p.runs
            .iter()
            .any(|r| r.text == "a link" && r.style.link == Some(0))
    );
    assert_eq!(
        (doc.blocks[2].kind, doc.blocks[2].marker.as_str()),
        (Kind::Item(1), "•")
    );
    assert_eq!(doc.blocks[4].marker, "3.");
    assert_eq!(doc.blocks[5].kind, Kind::Pre);
    assert_eq!(doc.blocks[6].kind, Kind::Rule);
}

#[test]
fn broken_html_still_reads() {
    let doc = parse("<p>a <b>b <i>c</b> d<p>e < f & g <div>h</p></div>");
    let texts: Vec<String> = doc.blocks.iter().map(|b| b.text()).collect();
    assert_eq!(texts, vec!["a b c d", "e < f & g", "h"]);
    // After </b>, neither bold nor italic.
    let last = doc.blocks[0].runs.last().unwrap();
    assert_eq!(
        (last.text.as_str(), last.style.bold, last.style.italic),
        (" d", false, false)
    );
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
fn tables_and_breaks() {
    let doc = parse(
        "<p>before</p><table id=t><tr><th>Name</th><td>Size</td></tr>\
         <tr><td colspan=2>a <b>b</b><td>1</table><p>x<br>y</p>",
    );
    let texts: Vec<String> = doc.blocks.iter().map(|b| b.text()).collect();
    assert_eq!(texts, vec!["before", "", "x\ny"]);
    assert_eq!(doc.blocks[1].kind, Kind::Table(0));
    assert_eq!(doc.blocks[1].ids, vec!["t"]);
    let t = &doc.tables[0];
    assert!(t.lined, "a table with a header cell has lines");
    let cell = |r: usize, c: usize| {
        let cell = &t.rows[r][c];
        let text: Vec<String> = cell.blocks.iter().map(|b| b.text()).collect();
        (text.join("|"), cell.header, cell.span)
    };
    assert_eq!(t.rows.len(), 2);
    assert_eq!(cell(0, 0), ("Name".into(), true, 1));
    assert_eq!(cell(0, 1), ("Size".into(), false, 1));
    // Cells and rows without end tags.
    assert_eq!(cell(1, 0), ("a b".into(), false, 2));
    assert_eq!(cell(1, 1), ("1".into(), false, 1));
    assert!(t.rows[0][0].blocks[0].runs[0].style.bold);
}

#[test]
fn a_table_in_a_table_and_text_between_cells() {
    let doc = parse(
        "<table><caption>Cap</caption><tr><td>outer<table><tr><td>inner</td></tr></table>after</td></tr></table>",
    );
    // The caption stands before the table.
    assert_eq!(doc.blocks[0].text(), "Cap");
    assert_eq!(doc.blocks[1].kind, Kind::Table(1));
    let outer = &doc.tables[1].rows[0][0].blocks;
    assert_eq!(outer[0].text(), "outer");
    assert_eq!(outer[1].kind, Kind::Table(0));
    assert_eq!(outer[2].text(), "after");
    assert_eq!(doc.tables[0].rows[0][0].blocks[0].text(), "inner");
    assert!(!doc.tables[0].lined);
    // A table never closed still ends with the page.
    let doc = parse("<table><tr><td>a<td>b");
    assert_eq!(doc.tables[0].rows[0].len(), 2);
}

#[test]
fn pictures_stand_in_the_text() {
    let doc = parse(
        r#"<p>See <a href="/big"><img src="cat.png" alt="A cat" width="120" height=80></a>
        <img src="count.gif" width=1 height=1><img alt="no source"> here.</p>"#,
    );
    assert_eq!(
        doc.images,
        vec![Image {
            src: "cat.png".into(),
            alt: "A cat".into(),
            width: Some(120),
            height: Some(80),
        }]
    );
    let runs = &doc.blocks[0].runs;
    let pic = runs.iter().find(|r| r.object == Object::Image(0)).unwrap();
    assert_eq!(pic.text, "A cat");
    assert_eq!(pic.style.link, Some(0), "a picture in a link is the link");
    assert_eq!(doc.blocks[0].text(), "See A cat [no source] here.");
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
    // Every control but the hidden one stands in the text.
    let shown = doc
        .blocks
        .iter()
        .flat_map(|b| &b.runs)
        .filter(|r| matches!(r.object, Object::Control(_)))
        .count();
    assert_eq!(shown, 11);
    // What pressing the first button sends.
    let sent = form::pairs(&doc.controls, 0, Some(8));
    assert_eq!(
        form::query(&sent),
        "q=rust+os&lang=en&safe=on&when=week&sort=Best&note=two+lines&go=1"
    );
    assert_eq!(form::encode("a&b=c/é ~"), "a%26b%3Dc%2F%C3%A9+%7E");
}

#[test]
fn ids_hidden_parts_and_the_head() {
    let doc = parse(
        r#"<head><base href="https://example.org/docs/"><meta http-equiv="Refresh" content="3; URL='next.html'"></head>
        <h2 id="one">One</h2><p>text <span id="mid">more</span></p>
        <div hidden>not <div>shown</div> at all</div>
        <p style="display: none">nor this<p>but this<a name="old"></a></p>
        <noscript><p>Scripts are off</p></noscript>
        <script>document.write("<p>no</p>")</script><svg><text>no</text></svg>"#,
    );
    assert_eq!(doc.base.as_deref(), Some("https://example.org/docs/"));
    assert_eq!(doc.refresh, Some((3, "next.html".into())));
    let seen: Vec<(String, Vec<String>)> = doc
        .blocks
        .iter()
        .map(|b| (b.text(), b.ids.clone()))
        .collect();
    assert_eq!(
        seen,
        vec![
            ("One".into(), vec!["one".to_string()]),
            ("text more".into(), vec!["mid".to_string()]),
            ("but this".into(), vec!["old".to_string()]),
            ("Scripts are off".into(), vec![]),
        ]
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
    };
    let text = String::from_utf8(r.bytes()).unwrap();
    assert!(
        text.starts_with("POST /find HTTP/1.1\r\nHost: example.org\r\n"),
        "{text}"
    );
    assert!(text.contains("\r\nCookie: sid=1\r\n"));
    assert!(text.contains("\r\nContent-Length: 5\r\n"));
    assert!(text.contains("\r\nAccept-Encoding: gzip\r\n"));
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
