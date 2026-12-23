//! Reading one watched page and every script it loads, as a browser would
//! fetch them. Nothing is run.

use crate::extract::{self, Endpoints};
use crate::http::{Web, get_patiently};
use crate::{expression, html, js};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use url::Url;

/// Scripts asked for on one page at most, unless you say otherwise; a few
/// hundred chunks is a big app.
pub const MAX_SCRIPTS: usize = 1000;
const WORKERS: usize = 6;
const MAX_REDIRECTS: usize = 5;
const WAITS: [Duration; 2] = if cfg!(test) {
    [Duration::ZERO; 2]
} else {
    [Duration::from_secs(3), Duration::from_secs(10)]
};

#[derive(Clone, Debug)]
pub struct Settings {
    /// Sent to the watched host only, never to a CDN or anyone else.
    pub headers: Vec<(String, String)>,
    /// Also read analytics, ads and widget scripts.
    pub third_party: bool,
    pub max_scripts: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            headers: Vec::new(),
            third_party: false,
            max_scripts: MAX_SCRIPTS,
        }
    }
}

/// Where an endpoint was read, and how it is called there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The first file that mentions it.
    pub file: String,
    /// HTTP methods, as far as the code says.
    pub methods: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub struct Crawl {
    pub found: BTreeMap<String, Found>,
    /// Scripts read.
    pub scripts: usize,
    /// Scripts that could not be read.
    pub missed: Vec<String>,
    /// Set when there were more scripts than this limit.
    pub capped: Option<usize>,
}

impl Crawl {
    /// The page and every script it loads were read.
    pub fn complete(&self) -> bool {
        self.missed.is_empty() && self.capped.is_none()
    }

    /// What is missing from this look, for people.
    pub fn problem(&self) -> Option<String> {
        const NAMED: usize = 5;
        let mut parts = Vec::new();
        if !self.missed.is_empty() {
            let mut names = self.missed[..self.missed.len().min(NAMED)].join(", ");
            if self.missed.len() > NAMED {
                names.push_str(&format!(" and {} more", self.missed.len() - NAMED));
            }
            parts.push(format!("could not read {names}"));
        }
        if let Some(limit) = self.capped {
            parts.push(format!(
                "only the first {limit} scripts were read; raise it with --max-scripts"
            ));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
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

/// Why a script was not read.
enum Missed {
    /// The server has no such script. For a guessed name that is an answer.
    NoSuchScript(String),
    /// It could not be asked, so nobody knows what is in it.
    Failed(String),
}

struct Script {
    endpoints: Endpoints,
    chunks: BTreeSet<Url>,
}

fn read(
    web: &dyn Web,
    url: &Url,
    target: &Url,
    settings: &Settings,
    hosts: &BTreeSet<String>,
) -> Result<Script, Missed> {
    let (_, reply) = fetch(web, url, target, settings).map_err(Missed::Failed)?;
    match reply.status {
        200..300 => {}
        // Storage services answer 403 for a file that does not exist.
        403 | 404 | 410 => return Err(Missed::NoSuchScript(format!("HTTP {}", reply.status))),
        other => return Err(Missed::Failed(format!("HTTP {other}"))),
    }
    if !extract::is_script(&reply.body, reply.content_type.as_deref()) {
        let why = "not a script (the server sent a web page)";
        return Err(Missed::NoSuchScript(why.into()));
    }
    let js = String::from_utf8_lossy(&reply.body);
    Ok(Script {
        endpoints: extract::endpoints(&js),
        chunks: extract::chunks(&js, url, hosts),
    })
}

/// Reads a list of scripts, several at a time. The answers keep the order
/// of the list, so a run always credits an endpoint to the same file.
fn read_all(
    web: &dyn Web,
    urls: &[Url],
    target: &Url,
    settings: &Settings,
    hosts: &BTreeSet<String>,
) -> Vec<Result<Script, Missed>> {
    let next = AtomicUsize::new(0);
    let done = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(urls.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(url) = urls.get(index) else { break };
                    let result = read(web, url, target, settings, hosts);
                    done.lock().expect("no worker panics").push((index, result));
                }
            });
        }
    });
    let mut done = done.into_inner().expect("no worker panics");
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

impl Crawl {
    pub(crate) fn add(&mut self, endpoints: Endpoints, file: &str) {
        for (endpoint, methods) in endpoints {
            self.found
                .entry(endpoint)
                .or_insert_with(|| Found {
                    file: file.to_string(),
                    methods: BTreeSet::new(),
                })
                .methods
                .extend(methods);
        }
    }
}

pub fn crawl(web: &dyn Web, target: &Url, settings: &Settings) -> Result<Crawl, String> {
    let (page_url, reply) = fetch(web, target, target, settings)?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("the page answered HTTP {}", reply.status));
    }
    let html = String::from_utf8_lossy(&reply.body);
    let mut page = html::page(&html, &page_url);
    // Next.js sends part of the page as text inside its inline scripts.
    let stream: String = page
        .inline
        .iter()
        .map(|code| expression::next_stream(&js::read(code)))
        .collect();
    page.inline.push(stream);
    page.inline.retain(|code| !code.trim().is_empty());
    page.scripts
        .retain(|u| settings.third_party || !extract::is_third_party(u));
    if page.scripts.is_empty() && page.inline.is_empty() {
        // Every endpoint would be news once the real page comes back.
        return Err("the page has no JavaScript; is it a login page or a bot check?".into());
    }

    let mut crawl = Crawl::default();
    let hosts: BTreeSet<String> = std::iter::once(&page_url)
        .chain(&page.scripts)
        .filter_map(|u| u.host_str().map(str::to_string))
        .collect();
    let base = page.base.as_ref().unwrap_or(&page_url);
    let named: BTreeSet<Url> = page.scripts.iter().cloned().collect();
    let mut seen = BTreeSet::new();
    // Guessed names count too: each is a request.
    let mut asked = 0;
    let mut level = page.scripts;
    for code in &page.inline {
        crawl.add(extract::endpoints(code), page_url.as_str());
        level.extend(extract::chunks(code, base, &hosts));
    }
    loop {
        level.retain(|url| seen.insert(url.clone()));
        let room = settings.max_scripts.saturating_sub(asked);
        if level.len() > room {
            crawl.capped = Some(settings.max_scripts);
            level.truncate(room);
        }
        if level.is_empty() {
            return Ok(crawl);
        }
        asked += level.len();
        let mut next = Vec::new();
        for (url, result) in level
            .iter()
            .zip(read_all(web, &level, target, settings, &hosts))
        {
            match result {
                Ok(script) => {
                    crawl.scripts += 1;
                    crawl.add(script.endpoints, url.as_str());
                    next.extend(script.chunks);
                }
                // Chunk names are guesses, unless the page itself names them.
                Err(Missed::NoSuchScript(_)) if !named.contains(url) => {}
                Err(Missed::NoSuchScript(why) | Missed::Failed(why)) => {
                    crawl
                        .missed
                        .push(format!("{}: {why}", short(url.as_str(), target)));
                }
            }
        }
        level = next;
    }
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
            ..Settings::default()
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
            crawl.found["/api/admin/stats"].file,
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
    fn a_chunk_that_fails_is_missed_and_one_that_does_not_exist_is_not() {
        let web = Fake::default();
        let page = r#"<script src="/main.js"></script>"#;
        web.answer("https://app.example.com/", 200, page);
        web.answer(
            "https://app.example.com/main.js",
            200,
            r#"import("./a-1.js");import("./b-2.js");import("./c-3.js")"#,
        );
        web.answer("https://app.example.com/a-1.js", 404, "");
        web.answer("https://app.example.com/b-2.js", 429, "");
        web.answer("https://app.example.com/c-3.js", 200, r#"x("/api/c")"#);
        let crawl = crawl(&web, &target(), &Settings::default()).unwrap();
        assert_eq!(crawl.missed, ["/b-2.js: HTTP 429"]);
        assert_eq!(
            crawl.problem().as_deref(),
            Some("could not read /b-2.js: HTTP 429")
        );
        assert!(crawl.found.contains_key("/api/c"));
    }

    #[test]
    fn inline_scripts_load_chunks_too() {
        let web = Fake::default();
        web.answer(
            "https://app.example.com/",
            200,
            r#"<script type="module">import("/app/start-1.js")</script>
               <script>self.__next_f.push([1,"3:I[\"static/chu"])</script>
               <script>self.__next_f.push([1,"nks/page-2.js\"]"])</script>"#,
        );
        web.answer(
            "https://app.example.com/app/start-1.js",
            200,
            r#"x("/api/start")"#,
        );
        web.answer(
            "https://app.example.com/static/chunks/page-2.js",
            200,
            r#"x("/api/page")"#,
        );
        let crawl = crawl(&web, &target(), &Settings::default()).unwrap();
        let found: Vec<&str> = crawl.found.keys().map(String::as_str).collect();
        assert_eq!(found, ["/api/page", "/api/start"]);
    }

    #[test]
    fn more_scripts_than_the_limit_is_an_incomplete_look() {
        let web = Fake::default();
        web.answer(
            "https://app.example.com/",
            200,
            r#"<script src="/1.js"></script><script src="/2.js"></script>"#,
        );
        web.answer("https://app.example.com/1.js", 200, "");
        let settings = Settings {
            max_scripts: 1,
            ..Settings::default()
        };
        let crawl = crawl(&web, &target(), &settings).unwrap();
        assert_eq!((crawl.scripts, crawl.complete()), (1, false));
        assert!(crawl.problem().unwrap().contains("--max-scripts"));
    }

    #[test]
    fn a_page_without_scripts_is_an_error() {
        let web = Fake::default();
        web.answer("https://app.example.com/", 200, "<h1>Are you a robot?</h1>");
        let err = crawl(&web, &target(), &Settings::default()).unwrap_err();
        assert!(err.contains("no JavaScript"), "{err}");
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
        web.answer("http://app.example.com/x", 200, "<script>1</script>");
        let settings = Settings {
            headers: vec![("Cookie".into(), "session=1".into())],
            ..Settings::default()
        };
        crawl(&web, &target(), &settings).unwrap();
        let headers = web.headers.lock().unwrap();
        assert!(!headers[0].1.is_empty());
        assert!(headers[1].1.is_empty(), "sent over plain http");
    }
}
