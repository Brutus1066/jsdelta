//! Reading one watched page and every script it loads, as a browser would
//! fetch them. Nothing is run.

use crate::extract;
use crate::http::{Web, get_patiently};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use url::Url;

/// Scripts read for one page at most; a few hundred chunks is a big app.
pub const MAX_FILES: usize = 400;
/// Page, script, chunk, and chunks that chunks load.
const MAX_DEPTH: usize = 4;
const WORKERS: usize = 6;
const MAX_REDIRECTS: usize = 5;
const WAITS: [Duration; 2] = if cfg!(test) {
    [Duration::ZERO; 2]
} else {
    [Duration::from_secs(3), Duration::from_secs(10)]
};

#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// Sent to the watched host only, never to a CDN or anyone else.
    pub headers: Vec<(String, String)>,
    /// Also read analytics, ads and widget scripts.
    pub third_party: bool,
}

#[derive(Debug, Default)]
pub struct Crawl {
    /// Every endpoint, with the first file it was read from.
    pub found: BTreeMap<String, String>,
    /// Scripts read.
    pub scripts: usize,
    /// Scripts the page names that could not be read.
    pub missed: Vec<String>,
    /// More scripts than `MAX_FILES` were named.
    pub capped: bool,
}

impl Crawl {
    /// The page and every script it names were read.
    pub fn complete(&self) -> bool {
        self.missed.is_empty()
    }
}

/// An address on this computer or a private network, as written in the
/// address. A watched page must not be able to make jsdelta call services
/// there, unless it is there itself. Names that only resolve to such an
/// address are stopped where they are resolved (see `http`).
pub fn is_private(url: &Url) -> bool {
    use kindware_core::net::not_public;
    match url.host() {
        Some(url::Host::Domain(name)) => {
            let name = name.to_ascii_lowercase();
            let name = name.trim_end_matches('.');
            name == "localhost"
                || name.ends_with(".localhost")
                || name.ends_with(".local")
                || name.ends_with(".internal")
                || name.ends_with(".home.arpa")
        }
        Some(url::Host::Ipv4(ip)) => not_public(ip.into()).is_some(),
        Some(url::Host::Ipv6(ip)) => not_public(ip.into()).is_some(),
        None => true,
    }
}

/// Follows redirects by hand, so that custom headers go to the watched host
/// only, and only over the same scheme it was given with.
fn fetch(
    web: &dyn Web,
    start: &Url,
    target: &Url,
    settings: &Settings,
) -> Result<(Url, crate::http::Reply), String> {
    let mut url = start.clone();
    for _ in 0..=MAX_REDIRECTS {
        if is_private(&url) && !is_private(target) {
            return Err("it points into a private network; not followed".into());
        }
        let ours = url.host_str() == target.host_str()
            && url.port_or_known_default() == target.port_or_known_default()
            && url.scheme() == target.scheme();
        let headers: Vec<(&str, &str)> = if ours {
            settings
                .headers
                .iter()
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .collect()
        } else {
            Vec::new()
        };
        let reply = get_patiently(web, url.as_str(), &headers, &WAITS)?;
        if (300..400).contains(&reply.status)
            && let Some(location) = &reply.location
        {
            let next = url
                .join(location)
                .map_err(|_| "it redirects to an address that is not valid".to_string())?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err("it redirects to something that is not a web address".into());
            }
            url = next;
            continue;
        }
        return Ok((url, reply));
    }
    Err("it redirects too many times".into())
}

/// A short name for a file in messages: its path on the watched host, or
/// its whole address elsewhere.
pub fn short(file: &str, target: &Url) -> String {
    match Url::parse(file) {
        Ok(url) if url.host_str() == target.host_str() => {
            let mut out = url.path().to_string();
            if let Some(query) = url.query() {
                out.push('?');
                out.push_str(query);
            }
            out
        }
        _ => file.to_string(),
    }
}

struct Read {
    url: Url,
    result: Result<String, String>,
}

/// Fetches a list of scripts, several at a time. The answers keep the order
/// of the list, so a run always credits an endpoint to the same file.
fn read_all(web: &dyn Web, urls: &[Url], target: &Url, settings: &Settings) -> Vec<Read> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, Read)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(urls.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(url) = urls.get(index) else { break };
                    let result = fetch(web, url, target, settings).and_then(|(_, reply)| {
                        if !(200..300).contains(&reply.status) {
                            return Err(format!("HTTP {}", reply.status));
                        }
                        if !extract::is_script(&reply.body, reply.content_type.as_deref()) {
                            return Err("not a script (the server sent a web page)".into());
                        }
                        Ok(String::from_utf8_lossy(&reply.body).into_owned())
                    });
                    let read = Read {
                        url: url.clone(),
                        result,
                    };
                    done.lock().expect("no worker panics").push((index, read));
                }
            });
        }
    });
    let mut done = done.into_inner().expect("no worker panics");
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, read)| read).collect()
}

pub fn crawl(web: &dyn Web, target: &Url, settings: &Settings) -> Result<Crawl, String> {
    let (page_url, reply) = fetch(web, target, target, settings)?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("the page answered HTTP {}", reply.status));
    }
    let html = String::from_utf8_lossy(&reply.body);
    let page = extract::page(&html, &page_url);
    let mut crawl = Crawl::default();
    for endpoint in extract::endpoints(&page.inline) {
        crawl.found.insert(endpoint, page_url.to_string());
    }
    let mut named: Vec<Url> = page
        .scripts
        .into_iter()
        .filter(|u| settings.third_party || !extract::is_third_party(u))
        .collect();
    if named.len() > MAX_FILES {
        named.truncate(MAX_FILES);
        crawl.capped = true;
    }
    let mut seen: BTreeSet<Url> = named.iter().cloned().collect();
    let mut level = named.clone();
    for _ in 0..MAX_DEPTH {
        if level.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for read in read_all(web, &level, target, settings) {
            match read.result {
                Ok(js) => {
                    crawl.scripts += 1;
                    for endpoint in extract::endpoints(&js) {
                        crawl
                            .found
                            .entry(endpoint)
                            .or_insert_with(|| read.url.to_string());
                    }
                    for chunk in extract::chunks(&js, &read.url) {
                        if seen.len() >= MAX_FILES {
                            crawl.capped = true;
                            break;
                        }
                        if seen.insert(chunk.clone()) {
                            next.push(chunk);
                        }
                    }
                }
                // Chunk names are guesses; only the page's own scripts count.
                Err(why) if named.contains(&read.url) => {
                    crawl
                        .missed
                        .push(format!("{}: {why}", short(read.url.as_str(), target)));
                }
                Err(_) => {}
            }
        }
        level = next;
    }
    Ok(crawl)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::fake::Fake;

    fn target() -> Url {
        Url::parse("https://app.example.com/").unwrap()
    }

    #[test]
    fn the_page_its_scripts_and_their_chunks_are_read() {
        let web = Fake::default();
        web.redirect("https://app.example.com/", "/login");
        web.answer(
            "https://app.example.com/login",
            200,
            r#"<script src="/static/js/main.1.js"></script>
               <script src="https://cdn.example.net/app/vendor.js"></script>
               <script src="https://www.googletagmanager.com/gtm.js"></script>
               <script>window.cfg={api:"/api/config"}</script>"#,
        );
        web.answer(
            "https://app.example.com/static/js/main.1.js",
            200,
            r#"fetch("/api/users");import("./admin.2.js");"static/js/gone.3.js""#,
        );
        web.answer(
            "https://cdn.example.net/app/vendor.js",
            200,
            r#"x("/api/vendor/ping")"#,
        );
        web.answer(
            "https://app.example.com/static/js/admin.2.js",
            200,
            r#"y("/api/admin/stats")"#,
        );
        // A guessed chunk that the server answers with its HTML page.
        web.answer(
            "https://app.example.com/static/js/gone.3.js",
            200,
            "<!doctype html>",
        );
        let settings = Settings {
            headers: vec![("X-Bug-Bounty".into(), "me".into())],
            third_party: false,
        };
        let crawl = crawl(&web, &target(), &settings).unwrap();
        let found: Vec<&str> = crawl.found.keys().map(String::as_str).collect();
        assert_eq!(
            found,
            [
                "/api/admin/stats",
                "/api/config",
                "/api/users",
                "/api/vendor/ping"
            ]
        );
        assert_eq!(
            crawl.found["/api/admin/stats"],
            "https://app.example.com/static/js/admin.2.js"
        );
        assert_eq!(crawl.scripts, 3);
        assert!(crawl.complete(), "{:?}", crawl.missed);
        let asked = web.asked.lock().unwrap();
        assert!(!asked.iter().any(|u| u.contains("googletagmanager")));
        // The header goes to the watched host only.
        for (url, headers) in web.headers.lock().unwrap().iter() {
            assert_eq!(
                url.starts_with("https://app.example.com/"),
                !headers.is_empty(),
                "{url}"
            );
        }
    }

    #[test]
    fn a_page_script_that_fails_makes_the_look_incomplete() {
        let web = Fake::default();
        web.answer(
            "https://app.example.com/",
            200,
            r#"<script src="/main.js"></script>"#,
        );
        web.answer("https://app.example.com/main.js", 404, "");
        let crawl = crawl(&web, &target(), &Settings::default()).unwrap();
        assert_eq!(crawl.missed, ["/main.js: HTTP 404"]);
        assert!(!crawl.complete());
    }

    #[test]
    fn a_public_page_cannot_send_jsdelta_into_your_network() {
        let web = Fake::default();
        web.answer(
            "https://app.example.com/",
            200,
            r#"<script src="http://127.0.0.1:9000/admin/reset.js"></script>
               <script src="/main.js"></script>"#,
        );
        web.redirect("https://app.example.com/main.js", "http://192.168.1.1/x.js");
        let crawl = crawl(&web, &target(), &Settings::default()).unwrap();
        let asked = web.asked.lock().unwrap();
        assert!(
            !asked
                .iter()
                .any(|u| u.contains("127.0.0.1") || u.contains("192.168"))
        );
        assert_eq!(crawl.missed.len(), 2);
        for private in [
            "http://localhost/",
            "http://localhost./",
            "http://10.0.0.5/",
            "http://100.64.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://printer.home.arpa/",
            "http://metadata.google.internal/",
        ] {
            assert!(is_private(&Url::parse(private).unwrap()), "{private}");
        }
        assert!(!is_private(&target()));
    }

    #[test]
    fn a_page_that_fails_is_an_error() {
        let web = Fake::default();
        web.answer("https://app.example.com/", 403, "");
        let err = crawl(&web, &target(), &Settings::default()).unwrap_err();
        assert_eq!(err, "the page answered HTTP 403");
    }

    #[test]
    fn headers_are_not_carried_to_another_host_or_scheme() {
        let web = Fake::default();
        web.redirect("https://app.example.com/", "http://app.example.com/x");
        web.answer("http://app.example.com/x", 200, "");
        let settings = Settings {
            headers: vec![("Cookie".into(), "session=1".into())],
            third_party: false,
        };
        crawl(&web, &target(), &settings).unwrap();
        let headers = web.headers.lock().unwrap();
        assert!(!headers[0].1.is_empty());
        assert!(headers[1].1.is_empty(), "sent over plain http");
    }
}
