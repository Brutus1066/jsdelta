//! Reading scripts: the endpoints a script mentions, how they are called,
//! and which further scripts it loads.
//!
//! This reads code, it never runs it. Minified code is full of strings, so
//! every rule here leans towards leaving a string out: a missed endpoint
//! comes back with the next deploy, a noisy one is sent to you every time.

use crate::expression::{self, Text};
use crate::html::join;
use crate::js::{self, Code, Kind};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;
use url::Url;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

/// Raised whenever scripts are read in another way, so that a page's next
/// look learns the difference instead of reporting it as news.
pub const READER: i64 = 2;

/// `query GetUser(` or `query GetUser {`, where a document or one of its
/// operations starts. Prose such as "query string (" is not one.
static GRAPHQL_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?:^|[\n}])\s*(query|mutation|subscription)\s+([A-Za-z_][A-Za-z0-9_]{2,80})\s*(?:\(\s*[${]|@|\{)",
    )
});
/// The same, after Apollo compiled the document to objects.
static GRAPHQL_AST: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"operation:\s*"(query|mutation|subscription)",\s*name:\s*\{\s*kind:\s*"Name",\s*value:\s*"([A-Za-z_][A-Za-z0-9_]{2,80})""#,
    )
});
/// And after Relay did, which often leaves the text on the server.
static GRAPHQL_RELAY: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"name:\s*"([A-Za-z_][A-Za-z0-9_]{2,80})",\s*operationKind:\s*"(query|mutation|subscription)""#,
    )
});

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
    "aka.ms",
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

/// First parts of paths a framework uses for itself. They change with its
/// version, not with the site.
const FRAMEWORK_PATHS: &[&str] = &[
    "_next",
    "_app",
    "_document",
    "_error",
    "_global-error",
    "_not-found",
    "_head",
    "_index",
    "_tree",
    "ROOT",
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
    "wasm", "bin", "jsonc",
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
    if !endpoint.contains("://") {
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

/// Endpoints, each with the HTTP methods it was seen called with.
pub type Endpoints = BTreeMap<String, BTreeSet<String>>;

/// The endpoints a script mentions.
pub fn endpoints(js: &str) -> Endpoints {
    let mut found = Endpoints::new();
    read_endpoints(js, &mut found, true);
    found
}

fn read_endpoints(js: &str, found: &mut Endpoints, look_inside: bool) {
    let code = js::read(js);
    for Text { text, start, end } in expression::texts(&code) {
        if (3..=2000).contains(&text.len())
            && let Some(endpoint) = endpoint(&text)
        {
            let methods = expression::methods(&code, start, end);
            found.entry(endpoint).or_default().extend(methods);
        } else if look_inside && expression::is_parsed_as_json(&code, start) {
            // Bundlers write large constants as `JSON.parse('...')`.
            read_endpoints(&text, found, false);
        }
        for captures in GRAPHQL_TEXT.captures_iter(&text) {
            found
                .entry(format!("graphql {} {}", &captures[1], &captures[2]))
                .or_default();
        }
    }
    for captures in GRAPHQL_AST.captures_iter(js) {
        found
            .entry(format!("graphql {} {}", &captures[1], &captures[2]))
            .or_default();
    }
    for captures in GRAPHQL_RELAY.captures_iter(js) {
        found
            .entry(format!("graphql {} {}", &captures[2], &captures[1]))
            .or_default();
    }
}

/// Further scripts a script names: lazy-loaded chunks and build manifests.
/// They are guesses, so the caller ignores the ones that do not exist.
///
/// `hosts` are the hosts this page's own scripts come from. A script
/// elsewhere is someone else's and is left out.
pub fn chunks(js: &str, script: &Url, hosts: &BTreeSet<String>) -> BTreeSet<Url> {
    let code = js::read(js);
    let public = expression::public_path(&code).and_then(|p| join(script, &p));
    let mut found = BTreeSet::new();
    for index in 0..code.tokens.len() {
        if code.kind(index) == Some(Kind::Text)
            && names_a_file(&code, index)
            && let Some(url) = chunk_url(script, &code.value(index))
        {
            found.insert(url);
        }
    }
    for name in expression::webpack_chunks(&code) {
        let url = match &public {
            Some(public) => join(public, &name),
            None => chunk_url(script, &name),
        };
        found.extend(url);
    }
    let public = public.and_then(|p| p.host_str().map(str::to_string));
    found.retain(|url| {
        url != script
            && url.host_str().is_some_and(|host| {
                script.host_str() == Some(host)
                    || public.as_deref() == Some(host)
                    || hosts.contains(host)
            })
    });
    found
}

/// Whether a string is the name of a script that could be loaded.
fn names_a_file(code: &Code, index: usize) -> bool {
    // Most strings are something else, so the cheap test comes first.
    let raw = code.raw(index);
    if raw.len() > 300 || !raw.contains("js") {
        return false;
    }
    let text = code.value(index);
    let path = text.split('?').next().unwrap_or("");
    let file = path.rsplit('/').next().unwrap_or("");
    // `{"./af.js":42678,...}` numbers modules inside a bundle.
    let module = code.is(index + 1, ":") && code.kind(index + 2) == Some(Kind::Number);
    // "chart.js" is a library's name, "Settings-Aa1.js" and "2.9f3a.js" are files.
    let stem = file.trim_end_matches(".mjs").trim_end_matches(".js");
    let named = path.contains('/') || stem.contains(['.', '-', '_']);
    !module
        && named
        && !stem.is_empty()
        && !file.starts_with('.')
        && (path.ends_with(".js") || path.ends_with(".mjs"))
        && !text.starts_with("//")
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-~@:?=&%+".contains(c))
}

/// Where a chunk path leads. `static/js/2.chunk.js` named in
/// `/app/static/js/main.js` means `/app/static/js/2.chunk.js`, the way
/// webpack and Next.js mean it; `./x.js` is beside the script.
fn chunk_url(script: &Url, path: &str) -> Option<Url> {
    if path.starts_with("http://") || path.starts_with("https://") || path.starts_with(['/', '.']) {
        return join(script, path);
    }
    let first = path.split('/').next()?;
    let marker = format!("/{first}/");
    match script.path().find(&marker) {
        Some(at) => join(script, &format!("{}{path}", &script.path()[..=at])),
        None => join(script, path),
    }
}

/// One string as an endpoint, if it looks like one. Parts filled in at run
/// time are written `{}`.
pub fn endpoint(text: &str) -> Option<String> {
    let mut text = text.trim().to_string();
    while text.contains("{}{}") {
        text = text.replace("{}{}", "{}");
    }
    let mut text = text.as_str();
    // `${base}/users` is `/users` on a host only known at run time.
    text = text.strip_prefix("{}").unwrap_or(text);
    text = text.trim_end_matches(['?', '&']);
    // `/users${query}`: what is glued to a word is a query or nothing.
    if let Some(rest) = text.strip_suffix("{}")
        && rest.ends_with(|c: char| c.is_ascii_alphanumeric())
    {
        text = rest;
    }
    if text.len() > 300 {
        return None;
    }
    // What is left of code: a template part cut short, or a call.
    let braces = text.replace("{}", "");
    if braces.contains(['{', '}', '(', ')', '$', '<', '>', '"', '\'', '`', '\\']) {
        return None;
    }
    if ["http://", "https://", "ws://", "wss://"]
        .iter()
        .any(|scheme| text.starts_with(scheme))
    {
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
    let first = bare.split('/').nth(1).unwrap_or("");
    let last = bare.rsplit('/').next().unwrap_or("");
    let extension = last.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    path.len() >= 3
        && path.chars().all(allowed)
        && !FRAMEWORK_PATHS.contains(&first)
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

    /// Endpoints, each after the methods it is called with.
    fn found(js: &str) -> Vec<String> {
        endpoints(js)
            .into_iter()
            .map(|(endpoint, methods)| {
                let mut words: Vec<String> = methods.into_iter().collect();
                words.push(endpoint);
                words.join(" ")
            })
            .collect()
    }

    fn chunk_names(js: &str, script: &str, hosts: &[&str]) -> Vec<String> {
        let hosts = hosts.iter().map(|h| h.to_string()).collect();
        chunks(js, &url(script), &hosts)
            .into_iter()
            .map(String::from)
            .collect()
    }

    #[test]
    fn paths_and_api_urls_are_found() {
        let js = r#"fetch("/api/v2/users/"+id);a.get(`/api/orders/${o.id}/refund`);
            const u='https://api.example.net/v1/charge?mode=live';x="v1/accounts/me";
            y="\/internal\/flags";z=`${base}/teams/${t}`;s="wss://api.example.net/live";"#;
        assert_eq!(
            found(js),
            [
                "GET /api/orders/{}/refund",
                "/api/v2/users/{}",
                "/internal/flags",
                "/teams/{}",
                "/v1/accounts/me",
                "https://api.example.net/v1/charge?mode=live",
                "wss://api.example.net/live",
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
            w="https://x.com/someone";x="/"+a+"/"+b;y=`${a}/${b}`;n1="/_next/data/";n2="/_app";/* "/api/comment" */z=/"\/api\/regex"/;"#;
        assert_eq!(found(js), Vec::<String>::new());
    }

    #[test]
    fn one_quote_out_of_place_hides_nothing() {
        let js =
            "/*! don't */a.replace(/[\"'`]/g,'');fetch(\"/api/after\");// it's\nb('/api/last')";
        assert_eq!(found(js), ["/api/after", "/api/last"]);
    }

    #[test]
    fn graphql_operations_are_found_in_text_and_compiled_documents() {
        let js = r#"const Q=gql`mutation DeleteUser($id: ID!) { deleteUser(id: $id) }`;
            const D={kind:"Document",definitions:[{kind:"OperationDefinition",operation:"query",name:{kind:"Name",value:"AdminStats"}}]};
            const R={params:{id:"9f",metadata:{},name:"TeamQuery",operationKind:"query",text:null}};
            const F="fragment A on B {\n id\n}\nquery Second {\n x }";e="Bad query string (see log)";
            G=`query Filled(${a.join()}) { ${b} }`;"#;
        assert_eq!(
            found(js),
            [
                "graphql mutation DeleteUser",
                "graphql query AdminStats",
                "graphql query Filled",
                "graphql query Second",
                "graphql query TeamQuery",
            ]
        );
    }

    #[test]
    fn json_in_a_string_is_read() {
        let js =
            r#"e.exports=JSON.parse('{"api":"/api/from/json","n":"it\\"s"}');x='{"y":"/api/no"}'"#;
        assert_eq!(found(js), ["/api/from/json"]);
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
        assert_eq!(endpoint("/api/users{}").as_deref(), Some("/api/users"));
        assert_eq!(
            endpoint("/api/find?q={}").as_deref(),
            Some("/api/find?q={}")
        );
        assert_eq!(
            endpoint("https://api.example.net/saml/{}/acs").as_deref(),
            Some("https://api.example.net/saml/{}/acs")
        );
    }

    #[test]
    fn chunks_are_found_however_the_bundler_names_them() {
        let main = "https://app.example.com/app/static/js/main.3f9a.js";
        let js = r#"r.u=e=>"static/js/"+e+"."+{112:"0a4d1c",87:"ffe001"}[e]+".chunk.js";
            import("./Settings-Aa1.js");n="/_next/static/chunks/pages/admin-77.js";
            x="https://cdn.other.net/lib.js";y="main.3f9a.js";z="https://cdn.example.net/a/b.js?v=2";
            m={"./af.js":42678,"./ar.js":8627};l="chart.js";t=".js";"#;
        assert_eq!(
            chunk_names(js, main, &["cdn.example.net"]),
            [
                "https://app.example.com/_next/static/chunks/pages/admin-77.js",
                "https://app.example.com/app/static/js/112.0a4d1c.chunk.js",
                "https://app.example.com/app/static/js/87.ffe001.chunk.js",
                "https://app.example.com/app/static/js/Settings-Aa1.js",
                "https://cdn.example.net/a/b.js?v=2",
            ]
        );
        assert_eq!(
            chunk_names(
                r#"{"/admin":["static/chunks/pages/admin-1.js"]}"#,
                "https://x.example/_next/static/BUILD/_buildManifest.js",
                &[]
            ),
            ["https://x.example/_next/static/chunks/pages/admin-1.js"]
        );
    }

    #[test]
    fn webpack_chunks_come_from_its_public_path() {
        let js = r#"t.p="https://cdn.example.net/build/";t.u=e=>e+".9f.js";t.e(7).then(x)"#;
        assert_eq!(
            chunk_names(js, "https://app.example.com/js/main.js", &[]),
            ["https://cdn.example.net/build/7.9f.js"]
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
}
