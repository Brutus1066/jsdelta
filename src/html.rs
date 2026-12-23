//! Which scripts a page loads, read from its HTML the way a browser does:
//! comments do not count, and `data-src` is not `src`.

use std::collections::{BTreeMap, BTreeSet};
use url::Url;

/// What a page loads: its scripts, and its inline code.
#[derive(Debug, Default)]
pub struct Page {
    pub scripts: Vec<Url>,
    /// Inline scripts and data islands, such as Next.js's `__NEXT_DATA__`.
    pub inline: Vec<String>,
    /// What relative addresses are relative to.
    pub base: Option<Url>,
}

/// Resolves a reference to a web address, which must be http or https.
pub fn join(base: &Url, reference: &str) -> Option<Url> {
    let mut url = base.join(reference.trim()).ok()?;
    url.set_fragment(None);
    matches!(url.scheme(), "http" | "https").then_some(url)
}

pub fn page(html: &str, url: &Url) -> Page {
    let mut found = Page::default();
    let mut references = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            // `<!-->` is a whole comment too.
            let end = comment.find("-->").map(|n| n + 3);
            let end = if comment.starts_with('>') {
                Some(1)
            } else {
                end
            };
            rest = end.map_or("", |n| &comment[n..]);
            continue;
        }
        let name: String = rest[1..]
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .take(16)
            .collect::<String>()
            .to_ascii_lowercase();
        if name.is_empty() {
            rest = &rest[1..];
            continue;
        }
        let (attributes, after) = attributes(&rest[1 + name.len()..]);
        rest = after;
        match name.as_str() {
            "base" if found.base.is_none() => {
                found.base = attributes.get("href").and_then(|h| join(url, h));
            }
            "script" => {
                let (code, after) = raw_text(rest, "script");
                rest = after;
                match attributes.get("src") {
                    Some(src) => references.push(src.clone()),
                    // Facts for search engines: the site's pages, not its code.
                    None if attributes
                        .get("type")
                        .is_some_and(|t| t.contains("ld+json")) => {}
                    None => found.inline.push(code.to_string()),
                }
            }
            "style" | "textarea" | "title" => rest = raw_text(rest, &name).1,
            "link" => {
                let value = |name: &str| {
                    attributes
                        .get(name)
                        .map_or(String::new(), |v| v.to_ascii_lowercase())
                };
                let rel = value("rel");
                let has = |word: &str| rel.split_ascii_whitespace().any(|r| r == word);
                if has("modulepreload") || (has("preload") && value("as") == "script") {
                    references.extend(attributes.get("href").cloned());
                }
            }
            _ => {}
        }
    }
    let base = found.base.get_or_insert_with(|| url.clone());
    let mut seen = BTreeSet::new();
    for reference in references.iter().filter(|r| !r.trim().is_empty()) {
        if let Some(script) = join(base, reference)
            && seen.insert(script.clone())
        {
            found.scripts.push(script);
        }
    }
    found
}

/// The text up to the closing tag of `name`, and what follows it.
fn raw_text<'a>(html: &'a str, name: &str) -> (&'a str, &'a str) {
    let mut from = 0;
    while let Some(at) = html[from..].find("</") {
        let start = from + at;
        let tail = &html[start + 2..];
        if tail
            .get(..name.len())
            .is_some_and(|t| t.eq_ignore_ascii_case(name))
            && !tail[name.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-')
        {
            let after = tail.find('>').map_or("", |n| &tail[n + 1..]);
            return (&html[..start], after);
        }
        from = start + 2;
    }
    (html, "")
}

/// The attributes of a tag, names in lower case, and what follows its `>`.
/// The first of two with one name counts, as in a browser.
fn attributes(mut rest: &str) -> (BTreeMap<String, String>, &str) {
    let mut found = BTreeMap::new();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if let Some(after) = rest.strip_prefix('>') {
            return (found, after);
        }
        if rest.is_empty() {
            return (found, rest);
        }
        // A name may start with `=`, which browsers take as part of it.
        let first = rest.chars().next().map_or(1, char::len_utf8);
        let end = rest[first..]
            .find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '>' | '/'))
            .map_or(rest.len(), |n| first + n);
        let name = rest[..end].to_ascii_lowercase();
        rest = rest[end..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        let mut value = "";
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start_matches(|c: char| c.is_ascii_whitespace());
            let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''));
            (value, rest) = match quote {
                Some(quote) => after[1..].split_once(quote).unwrap_or((&after[1..], "")),
                None => after.split_at(
                    after
                        .find(|c: char| c.is_ascii_whitespace() || c == '>')
                        .unwrap_or(after.len()),
                ),
            };
        }
        found.entry(name).or_insert_with(|| decode_entities(value));
    }
}

/// The character references an attribute may hold, decoded in one pass, so
/// that `&amp;quot;` stays `&quot;` as the browser reads it.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest
            .bytes()
            .take(11)
            .position(|b| b == b';')
            .and_then(|end| {
                let name = &rest[1..end];
                let c = match name {
                    "amp" => Some('&'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    _ => {
                        let number = name.strip_prefix('#')?;
                        let code = match number.strip_prefix(['x', 'X']) {
                            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                            None => number.parse().ok()?,
                        };
                        char::from_u32(code).filter(|c| !c.is_control())
                    }
                };
                c.map(|c| (c, end))
            });
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(html: &str) -> (Vec<String>, Vec<String>) {
        let page = page(html, &Url::parse("https://app.example.com/login").unwrap());
        (
            page.scripts.into_iter().map(String::from).collect(),
            page.inline,
        )
    }

    #[test]
    fn a_page_names_its_scripts_and_preloads() {
        let (scripts, inline) = read(
            r#"<html><head><base href="/app/">
            <script src="static/js/main.3f9a1c.js" defer></script>
            <script type=module src=/assets/index-Bx1.js></script>
            <link rel="modulepreload" href="/assets/vendor-9a.js">
            <link rel="preload" as="style" href="/x.css">
            <LINK AS=script REL='nofollow preload' HREF='/p.js?a=1&amp;b=2'>
            <script src="https://www.googletagmanager.com/gtm.js?id=1"></script>
            <script src="/assets/index-Bx1.js"></script>
            <script id="__NEXT_DATA__" type="application/json">{"api":"/api/session"}</script>
            </head></html>"#,
        );
        assert_eq!(
            scripts,
            [
                "https://app.example.com/app/static/js/main.3f9a1c.js",
                "https://app.example.com/assets/index-Bx1.js",
                "https://app.example.com/assets/vendor-9a.js",
                "https://app.example.com/p.js?a=1&b=2",
                "https://www.googletagmanager.com/gtm.js?id=1",
            ]
        );
        assert_eq!(inline, [r#"{"api":"/api/session"}"#]);
    }

    #[test]
    fn what_a_browser_would_not_load_is_left_out() {
        let (scripts, inline) = read(
            r#"<!-- <script src="/old.js"></script> --><!--><script src="/a.js"></script>
            <script data-src="/later.js" nonce="src">x('<script src="/no.js"><\/script>')</script>
            <title><script src="/title.js"></title><a title='<script src="/b.js">'>
            <script src=""></script><script src="data:text/javascript,1"></script>
            <script type="application/ld+json">{"url":"https://example.net/a"}</script>
            <SCRIPT>y("</scripts>")</SCRIPT >"#,
        );
        assert_eq!(scripts, ["https://app.example.com/a.js"]);
        assert_eq!(
            inline,
            [
                r#"x('<script src="/no.js"><\/script>')"#,
                r#"y("</scripts>")"#
            ]
        );
    }

    #[test]
    fn broken_pages_are_read_to_the_end() {
        for html in [
            "<",
            "<script",
            "<script src",
            "<script src=",
            "<script src='",
            "<!--",
            "<a =",
            "<é",
            "</",
            "<script></é",
            "<a é=ü>",
            "<script>x",
        ] {
            read(html);
        }
        assert_eq!(read("<script>x").1, ["x"]);
    }

    #[test]
    fn character_references_are_read_once() {
        assert_eq!(decode_entities("/a?x=1&amp;y=2"), "/a?x=1&y=2");
        assert_eq!(decode_entities("&amp;quot;"), "&quot;");
        assert_eq!(decode_entities("&#x2F;api&#47;v1"), "/api/v1");
        assert_eq!(
            decode_entities("a&b; &unknown; &#0; &"),
            "a&b; &unknown; &#0; &"
        );
        assert_eq!(decode_entities("&lt;&gt;&apos;"), "<>'");
    }
}
