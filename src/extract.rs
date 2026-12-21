//! Reading pages and scripts: which scripts a page loads, which further
//! scripts a script loads, and the endpoints a script mentions.
//!
//! This reads text, it never runs it. Minified code is full of strings, so
//! every rule here leans towards leaving a string out: a missed endpoint
//! comes back with the next deploy, a noisy one is sent to you every time.

use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use url::Url;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static SCRIPT_SRC: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?is)<script\b[^>]*?\bsrc\s*=\s*(?:"([^"]+)"|'([^']+)'|([^\s>]+))"#));
static LINK: LazyLock<Regex> = LazyLock::new(|| re(r"(?is)<link\b[^>]*>"));
static ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?is)\b(rel|as|href)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#));
static INLINE: LazyLock<Regex> = LazyLock::new(|| re(r"(?is)<script\b([^>]*)>(.*?)</script\s*>"));
static BASE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?is)<base\b[^>]*?\bhref\s*=\s*(?:"([^"]+)"|'([^']+)')"#));
/// String literals, in all three quotes. A template literal may span lines.
/// Empty and one-letter strings are matched too, so that their quotes are
/// used up and the next quote is read as the start of a string, not its end.
static STRINGS: LazyLock<Regex> =
    LazyLock::new(|| re(r#""((?:[^"\\\r\n]|\\.)*)"|'((?:[^'\\\r\n]|\\.)*)'|`((?:[^`\\]|\\.)*)`"#));
static TEMPLATE_PART: LazyLock<Regex> = LazyLock::new(|| re(r"\$\{[^}]*\}"));
/// `query GetUser(`, in a gql template or a persisted document.
static GRAPHQL_TEXT: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(query|mutation|subscription)\s+([A-Za-z_][A-Za-z0-9_]{2,80})\s*[({]"));
/// The same, after Apollo or Relay compiled the document to objects.
static GRAPHQL_AST: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"operation:\s*"(query|mutation|subscription)",\s*name:\s*\{\s*kind:\s*"Name",\s*value:\s*"([A-Za-z_][A-Za-z0-9_]{2,80})""#,
    )
});
/// webpack's chunk file names: `"static/js/"+e+"."+{12:"ab12",...}[e]+".chunk.js"`.
static WEBPACK_MAP: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#""([\w./-]*)"\s*\+\s*(?:\(\s*\{[^{}]*\}\s*\[\s*\w+\s*\]\s*\|\|\s*\w+\s*\)|\w+)\s*\+\s*"\."\s*\+\s*\{([^{}]*)\}\s*\[\s*\w+\s*\]\s*\+\s*"([\w.-]*\.m?js)""#,
    )
});
static WEBPACK_ENTRY: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(\d+|"[\w-]+"|[A-Za-z_]\w*)\s*:\s*"([0-9a-fA-F]{4,40})""#));

/// Scripts that belong to analytics, ads, chat widgets and the like. Their
/// endpoints are someone else's.
const THIRD_PARTY: &[&str] = &[
    "googletagmanager.com",
    "google-analytics.com",
    "googleadservices.com",
    "doubleclick.net",
    "googlesyndication.com",
    "google.com",
    "gstatic.com",
    "facebook.net",
    "facebook.com",
    "hotjar.com",
    "hs-scripts.com",
    "hs-analytics.net",
    "hsforms.net",
    "hubspot.com",
    "intercom.io",
    "intercomcdn.com",
    "segment.com",
    "segment.io",
    "cloudflareinsights.com",
    "newrelic.com",
    "nr-data.net",
    "sentry-cdn.com",
    "stripe.com",
    "stripe.network",
    "clarity.ms",
    "cookielaw.org",
    "onetrust.com",
    "cookiebot.com",
    "jsdelivr.net",
    "unpkg.com",
    "cdnjs.cloudflare.com",
    "ajax.googleapis.com",
    "code.jquery.com",
    "polyfill.io",
    "youtube.com",
    "ytimg.com",
    "twitter.com",
    "twimg.com",
    "licdn.com",
    "linkedin.com",
    "tiktok.com",
    "bing.com",
    "zdassets.com",
    "zendesk.com",
    "drift.com",
    "driftt.com",
    "crisp.chat",
    "tawk.to",
    "optimizely.com",
    "amplitude.com",
    "mixpanel.com",
    "fullstory.com",
    "datadoghq-browser-agent.com",
    "ampproject.org",
    "plausible.io",
    "statcounter.com",
    "quantserve.com",
    "adroll.com",
    "taboola.com",
    "outbrain.com",
    "criteo.com",
    "criteo.net",
    "recaptcha.net",
    "hcaptcha.com",
    "paypal.com",
    "paypalobjects.com",
    "trustpilot.com",
    "usercentrics.eu",
    "consensu.org",
    "pinimg.com",
    "pinterest.com",
    "snapchat.com",
    "reddit.com",
    "redditstatic.com",
    "yandex.ru",
    "mc.yandex.ru",
    "vimeo.com",
    "vimeocdn.com",
    "wistia.com",
    "wistia.net",
    "typekit.net",
    "fontawesome.com",
];

/// Hosts that minified code links to for documentation, namespaces or licences.
const NOISE_HOSTS: &[&str] = &[
    "w3.org",
    "reactjs.org",
    "react.dev",
    "fb.me",
    "schema.org",
    "mozilla.org",
    "momentjs.com",
    "angular.io",
    "angular.dev",
    "vuejs.org",
    "nextjs.org",
    "svelte.dev",
    "github.com",
    "githubusercontent.com",
    "mathiasbynens.be",
    "feross.org",
    "tc39.es",
    "whatwg.org",
    "purl.org",
    "adobe.com",
    "apple.com",
    "xml.org",
    "ietf.org",
    "npmjs.com",
    "npms.io",
    "jquery.com",
    "jquery.org",
    "lodash.com",
    "babeljs.io",
    "webpack.js.org",
    "vitejs.dev",
    "mui.com",
    "material-ui.com",
    "tailwindcss.com",
    "getbootstrap.com",
    "fontawesome.com",
    "opensource.org",
    "apache.org",
    "gnu.org",
    "creativecommons.org",
    "example.com",
    "example.org",
    "openxmlformats.org",
    "microsoft.com",
    "stackoverflow.com",
    "wikipedia.org",
    "goo.gl",
    "bit.ly",
    "googleapis.com",
    "gstatic.com",
    "ecma-international.org",
    "chromium.org",
    "webkit.org",
    "caniuse.com",
    "polyfill.io",
    "graphql.org",
    "apollographql.com",
    "redux.js.org",
    "immerjs.github.io",
    "sentry.io",
    "json-schema.org",
    "wikidata.org",
    "x.com",
    "bsky.app",
    "instagram.com",
    "t.me",
    "youtu.be",
    "medium.com",
    "letsencrypt.org",
    "icann.org",
    "markdownguide.org",
    "stackblitz.com",
    "codesandbox.io",
    "gravatar.com",
    "acme.com",
    "ibm.com",
    "invalid",
    "test",
    "local",
];

/// First labels of hosts that serve pages for people, not endpoints.
const PAGE_HOSTS: &[&str] = &[
    "docs",
    "doc",
    "answers",
    "help",
    "support",
    "blog",
    "community",
    "forum",
    "forums",
    "status",
    "learn",
    "academy",
    "developers",
    "developer",
    "explorers",
    "kb",
    "news",
    "press",
];

/// First parts of paths that are pages for people, on any host.
const PAGE_PATHS: &[&str] = &[
    "docs",
    "blog",
    "legal",
    "privacy",
    "terms",
    "pricing",
    "contact",
    "careers",
    "jobs",
    "changelog",
    "press",
    "about",
    "help",
    "support",
    "learn",
    "guides",
    "tutorials",
];

const ASSETS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "svg", "webp", "avif", "ico", "bmp", "css", "scss", "less",
    "woff", "woff2", "ttf", "otf", "eot", "map", "mp4", "webm", "mp3", "wav", "ogg", "js", "mjs",
    "cjs", "ts", "tsx", "jsx", "vue", "md", "pdf", "zip", "gz", "dtd", "xsd", "html", "htm",
];

/// Words that make an endpoint worth reading first. A word of the endpoint
/// must be one of these, or start with one ending in `*`: `keys` and
/// `apikey` count, `keyboard` and `latest` do not.
const INTERESTING: &[&str] = &[
    "admin*",
    "administrator",
    "internal",
    "debug*",
    "staging",
    "dev",
    "test",
    "tests",
    "testing",
    "beta",
    "private",
    "secret*",
    "token*",
    "password*",
    "passwd",
    "reset",
    "invite*",
    "invitation*",
    "upload*",
    "export*",
    "import",
    "imports",
    "impersonat*",
    "sudo",
    "role",
    "roles",
    "permission*",
    "billing",
    "payment*",
    "graphql",
    "backup*",
    "config*",
    "configuration",
    "console",
    "metrics",
    "actuator",
    "swagger*",
    "openapi",
    "webhook*",
    "key",
    "keys",
    "apikey*",
    "credential*",
    "superuser",
    "phpmyadmin",
];

fn host_in(host: &str, list: &[&str]) -> bool {
    list.iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

pub fn is_third_party(url: &Url) -> bool {
    url.host_str().is_some_and(|h| host_in(h, THIRD_PARTY))
}

pub fn is_interesting(endpoint: &str) -> bool {
    words(&judged_part(endpoint)).iter().any(|word| {
        INTERESTING.iter().any(|w| match w.strip_suffix('*') {
            Some(stem) => word.starts_with(stem),
            None => word == w,
        })
    })
}

/// What words are read from: a full address without its scheme and without
/// the last label of its host, so that `https://kindware.dev` is not "dev"
/// while `https://dev.example.com` is.
fn judged_part(endpoint: &str) -> String {
    if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
        return endpoint.to_string();
    }
    let Ok(url) = Url::parse(endpoint) else {
        return endpoint.to_string();
    };
    let host = url.host_str().unwrap_or("");
    let host = match host.rsplit_once('.') {
        Some((rest, _)) if url.domain().is_some() => rest,
        _ => host,
    };
    let mut out = format!("{host} {}", url.path());
    if let Some(query) = url.query() {
        out.push('?');
        out.push_str(query);
    }
    out
}

/// The words of an endpoint, lower case: split at anything that is not a
/// letter or digit, and where a lower-case letter meets an upper-case one
/// (`resetPassword`, `ApiKey`), so the names code uses read as words too.
fn words(endpoint: &str) -> Vec<String> {
    let mut all = Vec::new();
    let mut word = String::new();
    let mut last_lower = false;
    for c in endpoint.chars() {
        if !c.is_ascii_alphanumeric() {
            all.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
            last_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && last_lower {
            all.push(std::mem::take(&mut word));
        }
        last_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        word.push(c.to_ascii_lowercase());
    }
    all.extend((!word.is_empty()).then_some(word));
    all
}

fn first(captures: &regex::Captures, groups: &[usize]) -> Option<String> {
    groups
        .iter()
        .find_map(|&g| captures.get(g))
        .map(|m| decode_entities(m.as_str().trim()))
}

/// The character references an attribute may hold, decoded in one pass, so
/// that `&amp;quot;` stays `&quot;` as the browser reads it.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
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

/// Resolves a reference to a web address, which must be http or https.
fn join(base: &Url, reference: &str) -> Option<Url> {
    let mut url = base.join(reference).ok()?;
    url.set_fragment(None);
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// What a page loads: its scripts, and its inline code.
pub struct Page {
    pub scripts: Vec<Url>,
    pub inline: String,
}

pub fn page(html: &str, url: &Url) -> Page {
    let base = BASE
        .captures(html)
        .and_then(|c| first(&c, &[1, 2]))
        .and_then(|href| join(url, &href))
        .unwrap_or_else(|| url.clone());
    let mut scripts = Vec::new();
    let mut add = |url: Option<Url>| {
        if let Some(url) = url
            && !scripts.contains(&url)
        {
            scripts.push(url);
        }
    };
    for captures in SCRIPT_SRC.captures_iter(html) {
        add(first(&captures, &[1, 2, 3]).and_then(|s| join(&base, &s)));
    }
    // `<link rel="modulepreload">` and `<link rel="preload" as="script">`.
    for tag in LINK.find_iter(html) {
        let (mut rel, mut kind, mut href) = (String::new(), String::new(), None);
        for a in ATTRIBUTE.captures_iter(tag.as_str()) {
            let value = first(&a, &[2, 3, 4]).unwrap_or_default();
            match a[1].to_ascii_lowercase().as_str() {
                "rel" => rel = value.to_ascii_lowercase(),
                "as" => kind = value.to_ascii_lowercase(),
                _ => href = Some(value),
            }
        }
        let preload = rel.split_whitespace().any(|r| r == "modulepreload")
            || (rel.split_whitespace().any(|r| r == "preload") && kind == "script");
        if preload {
            add(href.and_then(|h| join(&base, &h)));
        }
    }
    let mut inline = String::new();
    for captures in INLINE.captures_iter(html) {
        let attributes = captures[1].to_ascii_lowercase();
        // JSON data islands, such as Next.js's __NEXT_DATA__, hold paths too.
        if !attributes.contains("src") {
            inline.push_str(&captures[2]);
            inline.push('\n');
        }
    }
    Page { scripts, inline }
}

/// Further scripts a script names: lazy-loaded chunks and build manifests.
/// They are guesses, so the caller ignores the ones that fail.
pub fn chunks(js: &str, script: &Url) -> Vec<Url> {
    let mut found = BTreeSet::new();
    for captures in STRINGS.captures_iter(js) {
        let Some(text) = first(&captures, &[1, 2, 3]) else {
            continue;
        };
        let text = text.replace("\\/", "/");
        let file = text.rsplit('/').next().unwrap_or("");
        let shaped = text.len() <= 300
            && !file.starts_with('.')
            && (text.ends_with(".js") || text.ends_with(".mjs"))
            && !text.starts_with("//")
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-~@:".contains(c));
        if shaped && let Some(url) = chunk_url(script, &text) {
            found.insert(url);
        }
    }
    for captures in WEBPACK_MAP.captures_iter(js) {
        let (prefix, map, suffix) = (&captures[1], &captures[2], &captures[3]);
        for entry in WEBPACK_ENTRY.captures_iter(map) {
            let id = entry[1].trim_matches('"');
            if let Some(url) = chunk_url(script, &format!("{prefix}{id}.{}{suffix}", &entry[2])) {
                found.insert(url);
            }
        }
    }
    // Only beside the script itself: chunks never live on another host.
    found
        .into_iter()
        .filter(|u| u.host_str() == script.host_str() && u != script)
        .collect()
}

/// Where a chunk path leads. `static/js/2.chunk.js` named in
/// `/app/static/js/main.js` means `/app/static/js/2.chunk.js`, the way
/// webpack and Next.js mean it; `./x.js` is beside the script.
fn chunk_url(script: &Url, path: &str) -> Option<Url> {
    if path.starts_with("http://") || path.starts_with("https://") || path.starts_with('/') {
        return join(script, path);
    }
    if path.starts_with("./") || path.starts_with("../") {
        return join(script, path);
    }
    let first = path.split('/').next()?;
    let marker = format!("/{first}/");
    match script.path().find(&marker) {
        Some(at) => join(script, &format!("{}{path}", &script.path()[..=at])),
        None => join(script, path),
    }
}

/// The endpoints a script mentions, in order.
pub fn endpoints(js: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for captures in STRINGS.captures_iter(js) {
        if let Some(text) = first(&captures, &[1, 2, 3])
            && (3..=2000).contains(&text.len())
            && let Some(endpoint) = endpoint(&text)
        {
            found.insert(endpoint);
        }
    }
    for pattern in [&*GRAPHQL_TEXT, &*GRAPHQL_AST] {
        for captures in pattern.captures_iter(js) {
            found.insert(format!("graphql {} {}", &captures[1], &captures[2]));
        }
    }
    found
}

/// One string as an endpoint, if it looks like one.
pub fn endpoint(text: &str) -> Option<String> {
    let text = text
        .replace("\\/", "/")
        .replace("\\u002F", "/")
        .replace("\\u002f", "/");
    let text = TEMPLATE_PART.replace_all(&text, "{}");
    let text = text.replace("{}{}", "{}");
    let text = text.trim().trim_end_matches(['?', '&']);
    if text.len() > 300 {
        return None;
    }
    // What is left of code: a template part cut short, or a call.
    let braces = text.replace("{}", "");
    if braces.contains(['{', '}', '(', ')', '$', '<', '>', '"', '\'', '`', '\\']) {
        return None;
    }
    if text.starts_with("http://") || text.starts_with("https://") {
        return absolute(text);
    }
    let lower = text.to_ascii_lowercase();
    let api_like = [
        "api/",
        "graphql",
        "rest/",
        "internal/",
        "admin/",
        "auth/",
        "oauth",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
        || (lower.starts_with('v')
            && lower[1..].split('/').next().is_some_and(|n| {
                !n.is_empty() && n.len() <= 2 && n.chars().all(|c| c.is_ascii_digit())
            })
            && lower.contains('/'));
    let path = if text.starts_with('/') {
        text.to_string()
    } else if api_like {
        format!("/{text}")
    } else {
        return None;
    };
    is_path(&path).then_some(path)
}

fn is_path(path: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "/-_.~{}:?=&%+@,;".contains(c);
    // `/g,` and `/,alias:` are pieces of regular expressions and objects.
    let second = path.chars().nth(1).unwrap_or(' ');
    if !(second.is_ascii_alphanumeric() || "_.{~:".contains(second))
        || path.ends_with([',', ';', ':'])
        || path.contains("node_modules")
    {
        return false;
    }
    let bare = path.split('?').next().unwrap_or(path);
    let last = bare.rsplit('/').next().unwrap_or("");
    let extension = last.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    path.len() >= 3
        && path.chars().all(allowed)
        && !path.starts_with("//")
        && !path.contains("//")
        && !path.contains("..")
        // At least one part of the path that reads like a word.
        && bare
            .split('/')
            .any(|part| part.len() >= 2 && part.chars().any(|c| c.is_ascii_alphabetic()))
        && !extension.is_some_and(|e| ASSETS.contains(&e.as_str()))
        && !["/node_modules/", "/webpack", "/__webpack", "/src/", "/static/media/"]
            .iter()
            .any(|p| path.starts_with(p))
}

fn absolute(text: &str) -> Option<String> {
    if text.contains(char::is_whitespace) {
        return None;
    }
    let mut url = Url::parse(text).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let label = host.split('.').next().unwrap_or("");
    let part = url.path_segments().and_then(|mut s| s.next()).unwrap_or("");
    if host.contains(['{', '}', '%']) || PAGE_HOSTS.contains(&label) || PAGE_PATHS.contains(&part) {
        return None;
    }
    if host_in(&host, NOISE_HOSTS) || host_in(&host, THIRD_PARTY) || !host.contains('.') {
        // localhost is the exception: a forgotten development address.
        if host != "localhost" {
            return None;
        }
    }
    url.set_fragment(None);
    let last = url.path().rsplit('/').next().unwrap_or("");
    let extension = last.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    if extension.is_some_and(|e| ASSETS.contains(&e.as_str())) {
        return None;
    }
    let mut out = url.to_string().replace("%7B%7D", "{}");
    // `https://api.example.com/` and `https://api.example.com` are one.
    if url.path() == "/" && url.query().is_none() {
        out.pop();
    }
    Some(out)
}

/// Whether a reply is a script at all. Single-page apps answer every
/// unknown path with their HTML page and status 200.
pub fn is_script(body: &[u8], content_type: Option<&str>) -> bool {
    let html_type = content_type.is_some_and(|t| t.to_ascii_lowercase().contains("text/html"));
    let start = body.iter().find(|b| !b.is_ascii_whitespace());
    !html_type && start != Some(&b'<')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn found(js: &str) -> Vec<String> {
        endpoints(js).into_iter().collect()
    }

    #[test]
    fn paths_and_api_urls_are_found() {
        let js = r#"fetch("/api/v2/users/"+id);a.get(`/api/orders/${o.id}/refund`);
            const u='https://api.example.net/v1/charge?mode=live';x="v1/accounts/me";
            y="\/internal\/flags";"#;
        assert_eq!(
            found(js),
            [
                "/api/orders/{}/refund",
                "/api/v2/users/",
                "/internal/flags",
                "/v1/accounts/me",
                "https://api.example.net/v1/charge?mode=live",
            ]
        );
    }

    #[test]
    fn noise_in_minified_code_is_left_out() {
        let js = r#"a="/";b="//";c="text/html";d="/static/media/logo.4f2a.svg";e="/a/b";
            f="http://www.w3.org/2000/svg";g="https://reactjs.org/docs/error-decoder.html?invariant=";
            h="/^\\s*$/";i="M10 20/30";j="/favicon.ico";k="https://www.googletagmanager.com/gtm.js";
            l="application/json";m="/node_modules/x";n="Hello world";o="../x/y";
            p="/g,";q="/,alias:";r="/ROOT/node_modules/.pnpm/next";s="https://docs.example.net/x";
            t="https://www.example.net/pricing/";u="https://app.example.net${ue(e,";v="https://{}--{}.{}";
            w="https://x.com/someone";"#;
        assert_eq!(found(js), Vec::<String>::new());
    }

    #[test]
    fn graphql_operations_are_found_in_text_and_compiled_documents() {
        let js = r#"const Q=gql`mutation DeleteUser($id: ID!) { deleteUser(id: $id) }`;
            const D={kind:"Document",definitions:[{kind:"OperationDefinition",operation:"query",name:{kind:"Name",value:"AdminStats"}}]};"#;
        assert_eq!(
            found(js),
            ["graphql mutation DeleteUser", "graphql query AdminStats"]
        );
    }

    #[test]
    fn localhost_is_kept_as_a_leftover() {
        assert_eq!(
            endpoint("http://localhost:8080/api/debug").as_deref(),
            Some("http://localhost:8080/api/debug")
        );
        assert_eq!(
            endpoint("https://API.example.net/").as_deref(),
            Some("https://api.example.net")
        );
        assert_eq!(endpoint("/api/avatar/?").as_deref(), Some("/api/avatar/"));
        assert_eq!(
            endpoint("https://api.example.net/saml/${id}/acs").as_deref(),
            Some("https://api.example.net/saml/{}/acs")
        );
    }

    #[test]
    fn a_page_names_its_scripts_and_preloads() {
        let html = r#"<html><head><base href="/app/">
            <script src="static/js/main.3f9a1c.js" defer></script>
            <script type=module src=/assets/index-Bx1.js></script>
            <link rel="modulepreload" href="/assets/vendor-9a.js">
            <link rel="preload" as="style" href="/x.css">
            <script src="https://www.googletagmanager.com/gtm.js?id=1"></script>
            <script id="__NEXT_DATA__" type="application/json">{"api":"/api/session"}</script>
            </head></html>"#;
        let page = page(html, &url("https://app.example.com/login"));
        let scripts: Vec<&str> = page.scripts.iter().map(Url::as_str).collect();
        assert_eq!(
            scripts,
            [
                "https://app.example.com/app/static/js/main.3f9a1c.js",
                "https://app.example.com/assets/index-Bx1.js",
                "https://www.googletagmanager.com/gtm.js?id=1",
                "https://app.example.com/assets/vendor-9a.js",
            ]
        );
        assert!(is_third_party(&page.scripts[2]));
        assert_eq!(found(&page.inline), ["/api/session"]);
    }

    #[test]
    fn chunks_are_found_however_the_bundler_names_them() {
        let main = url("https://app.example.com/app/static/js/main.3f9a.js");
        let js = r#"r.u=e=>"static/js/"+e+"."+{112:"0a4d1c",87:"ffe001"}[e]+".chunk.js";
            import("./Settings-Aa1.js");n="/_next/static/chunks/pages/admin-77.js";
            x="https://cdn.other.net/lib.js";y="main.3f9a.js";"#;
        let all: Vec<String> = chunks(js, &main).into_iter().map(String::from).collect();
        assert_eq!(
            all,
            [
                "https://app.example.com/_next/static/chunks/pages/admin-77.js",
                "https://app.example.com/app/static/js/112.0a4d1c.chunk.js",
                "https://app.example.com/app/static/js/87.ffe001.chunk.js",
                "https://app.example.com/app/static/js/Settings-Aa1.js",
            ]
        );
        let next = url("https://x.example/_next/static/BUILD/_buildManifest.js");
        let all = chunks(r#"{"/admin":["static/chunks/pages/admin-1.js"]}"#, &next);
        assert_eq!(
            all[0].as_str(),
            "https://x.example/_next/static/chunks/pages/admin-1.js"
        );
    }

    #[test]
    fn an_html_fallback_is_not_a_script() {
        assert!(!is_script(b"  <!doctype html>", None));
        assert!(!is_script(b"var a", Some("text/html; charset=utf-8")));
        assert!(is_script(b"(()=>{})()", Some("application/javascript")));
    }

    #[test]
    fn interesting_words_are_marked() {
        for yes in [
            "/api/admin/users",
            "/api/administrators",
            "/v1/apiKeys",
            "/api/keys/rotate",
            "/auth/resetPassword",
            "/api/users/{}/impersonate",
            "/dev/flags",
            "graphql mutation DeleteTeam",
            "https://internal-api.example.net/v2/export",
            "/api/test",
            "/billing/invoices",
            "https://dev.example.com/api",
            "https://api.example.net/v1/tokens",
        ] {
            assert!(is_interesting(yes), "{yes}");
        }
        for no in [
            "/api/products",
            "/api/keyboard-layouts",
            "/blog/latest",
            "/api/contests",
            "/api/devices",
            "/api/presets",
            "/api/important-dates",
            "/api/controllers",
            "/api/monkeys",
            "/api/attestations",
            "https://kindware.dev",
            "https://example.dev/api/products",
            "https://app.example.test/x",
            "http://localhost:8080/api/users",
        ] {
            assert!(!is_interesting(no), "{no}");
        }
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
