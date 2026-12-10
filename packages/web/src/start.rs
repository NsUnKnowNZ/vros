//! The start page (`about:start`): a search box and the bookmarks. Made
//! as HTML and read like any page. Bookmarks are lines of
//! `web/bookmarks.txt` in the home directory (address, a tab, title);
//! `web/search.txt` may hold another search address, with `%s` where
//! the words go.

use vros_html::form;

pub const START: &str = "about:start";
/// The action of the start page's search form.
pub const SEARCH: &str = "about:search";
/// The browser's own files: `web/` in the home directory (inside VROS
/// that is `/web`; on a normal desktop see `vros_fetch::place::home`).
fn own(name: &str) -> std::path::PathBuf {
    vros_fetch::place::home().join("web").join(name)
}
const BOOKMARKS: &str = "bookmarks.txt";
const SEARCH_FILE: &str = "search.txt";

/// Whether `address` is the path of a file: it starts with `/`, or on
/// Windows with a drive (`D:/pages/a.html`).
pub fn is_path(address: &str) -> bool {
    let b = address.as_bytes();
    address.starts_with('/')
        || (cfg!(windows)
            && b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && b[2] == b'/')
}
/// A search that answers with plain HTML (no scripts needed).
const SEARCH_DEFAULT: &str = "https://html.duckduckgo.com/html/?q=%s";

/// The address that searches the web for `words`.
pub fn search_address(words: &str) -> String {
    let pattern = std::fs::read_to_string(own(SEARCH_FILE))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.contains("%s"))
        .unwrap_or_else(|| SEARCH_DEFAULT.to_string());
    pattern.replace("%s", &form::encode(words.trim()))
}

/// What was typed in the address field as an address: a path, a web
/// address, or words to search for.
pub fn typed(text: &str) -> String {
    let text = text.trim();
    // A Windows path is kept with `/`, which Windows reads as well.
    let drive = text.as_bytes();
    let text = &if cfg!(windows)
        && drive.len() >= 3
        && drive[0].is_ascii_alphabetic()
        && drive[1] == b':'
        && drive[2] == b'\\'
    {
        text.replace('\\', "/")
    } else {
        text.to_string()
    };
    let first = text.split(['/', '?']).next().unwrap_or("");
    let address = is_path(text)
        || text.starts_with("about:")
        || text.contains("://")
        || (!text.contains(' ')
            && (first.contains('.') || first.contains(':') || first == "localhost"));
    if address {
        text.to_string()
    } else {
        search_address(text)
    }
}

/// The bookmarks: (address, title).
pub fn bookmarks() -> Vec<(String, String)> {
    let text = std::fs::read_to_string(own(BOOKMARKS)).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (address, title) = l.split_once('\t').unwrap_or((l, l));
            (!address.trim().is_empty()).then(|| (address.trim().to_string(), title.to_string()))
        })
        .collect()
}

pub fn is_bookmark(address: &str) -> bool {
    bookmarks().iter().any(|b| b.0 == address)
}

/// Adds `address` to the bookmarks, or takes it out if it is one;
/// whether it is a bookmark now.
pub fn toggle_bookmark(address: &str, title: &str) -> Result<bool, String> {
    let mut all = bookmarks();
    let had = all.iter().any(|b| b.0 == address);
    if had {
        all.retain(|b| b.0 != address);
    } else {
        let title: String = title.chars().filter(|c| !c.is_control()).collect();
        all.push((address.to_string(), title));
    }
    let text: String = all.iter().map(|(a, t)| format!("{a}\t{t}\n")).collect();
    let file = own(BOOKMARKS);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    }
    std::fs::write(&file, text).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    Ok(!had)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The start page.
pub fn html() -> String {
    let mut s = String::from(crate::load::OWN_HEAD);
    s.push_str(
        "<title>Start</title><h1>Start</h1>\
         <form action=\"about:search\"><p>\
         <input type=\"text\" name=\"q\" size=\"44\" placeholder=\"Search the web\"> \
         <input type=\"submit\" value=\"Search\"></p></form>\
         <p>Click the address at the top (or press o) and type an address or a few words. \
         Click a link to follow it. F1 lists every key.</p>\
         <h2>Bookmarks</h2>",
    );
    let marks = bookmarks();
    if marks.is_empty() {
        s.push_str("<p>None yet. The Bookmark button (or Ctrl+D) keeps the page you are on.</p>");
    } else {
        s.push_str("<ul>");
        for (address, title) in &marks {
            let title = if title.trim().is_empty() {
                address
            } else {
                title
            };
            s.push_str(&format!(
                "<li><a href=\"{}\">{}</a></li>",
                escape(address),
                escape(title)
            ));
        }
        s.push_str("</ul>");
    }
    s
}
