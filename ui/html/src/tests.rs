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
        "<table><tr><th>Name</th><td>Size</td></tr><tr><td>a</td><td>1</td></tr></table><p>x<br>y</p>",
    );
    let texts: Vec<String> = doc.blocks.iter().map(|b| b.text()).collect();
    assert_eq!(texts, vec!["Name   Size", "a   1", "x\ny"]);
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
