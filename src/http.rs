//! Every request to the network goes through here: bounded in time and size,
//! no automatic redirects, and a few patient retries for busy servers.
//!
//! Names are checked where they are resolved: unless the watched page itself is
//! on this computer or a private network, no request may reach an address that
//! is not on the public internet, whatever name led to it.

use kindware_core::net::not_public;
use std::io::{self, Read};
use std::time::Duration;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

/// Big single-page apps ship bundles of 10 MB and more.
const MAX_BODY: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    /// Seconds, from a Retry-After header.
    pub retry_after: Option<u64>,
    /// Where a redirect points.
    pub location: Option<String>,
    pub content_type: Option<String>,
}

/// Lets tests answer in the network's place.
pub trait Web: Sync {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Reply, String>;
    fn post(&self, url: &str, content_type: &str, body: &str) -> Result<Reply, String>;
}

pub struct Https {
    agent: ureq::Agent,
}

/// Refuses a name that leads to an address off the public internet.
#[derive(Debug, Default)]
struct Guard {
    resolver: DefaultResolver,
}

impl Resolver for Guard {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let found = self.resolver.resolve(uri, config, timeout)?;
        // A proxy you set yourself may be anywhere; it then resolves the sites.
        let proxy = config.proxy().map(|p| p.host());
        if proxy.is_some() && uri.host() == proxy {
            return Ok(found);
        }
        // All or nothing: a name that answers with one private address among
        // public ones is not to be trusted.
        if found.iter().any(|a| not_public(a.ip()).is_some()) {
            return Err(ureq::Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "not a public address",
            )));
        }
        Ok(found)
    }
}

impl Https {
    /// For alerts: `http://` only reaches this computer, which the alert code
    /// checks, and any address may be used, since you chose it.
    pub fn for_alerts(timeout: Duration) -> Self {
        Self::build(timeout, None)
    }

    /// For a watched page. `private` lets the requests reach this computer and
    /// private networks: only when the page you chose is there itself.
    pub fn for_pages(timeout: Duration, private: bool) -> Self {
        Self::build(timeout, (!private).then(Guard::default))
    }

    fn build(timeout: Duration, guard: Option<Guard>) -> Self {
        let config = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_global(Some(timeout))
            .user_agent(concat!(
                "jsdelta/",
                env!("CARGO_PKG_VERSION"),
                " (+https://github.com/Brutus1066/jsdelta)"
            ))
            .build();
        let agent = match guard {
            Some(guard) => ureq::Agent::with_parts(config, DefaultConnector::default(), guard),
            None => config.into(),
        };
        Self { agent }
    }
}

/// Whether a page you chose is on this computer or a private network: its
/// address, or every address its name has, is not public. A name that cannot
/// be resolved is treated as public, so the guard stays on.
pub fn is_private_target(url: &url::Url) -> bool {
    use std::net::ToSocketAddrs;
    if crate::crawl::is_private(url) {
        return true;
    }
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match (host, port).to_socket_addrs() {
        Ok(found) => {
            let found: Vec<_> = found.collect();
            !found.is_empty() && found.iter().all(|a| not_public(a.ip()).is_some())
        }
        Err(_) => false,
    }
}

fn reply(response: ureq::http::Response<ureq::Body>) -> Result<Reply, String> {
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map(|seconds| seconds.ceil().clamp(0.0, 86400.0) as u64);
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let location = header("location");
    let content_type = header("content-type");
    let mut body = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_BODY + 1)
        .read_to_end(&mut body)
        .map_err(|e| format!("the answer was cut off: {e}"))?;
    // Half a script would look complete and hide the endpoints in the rest.
    if body.len() as u64 > MAX_BODY {
        return Err(format!(
            "the answer is larger than {} MB; not read",
            MAX_BODY / 1024 / 1024
        ));
    }
    Ok(Reply {
        status,
        body,
        retry_after,
        location,
        content_type,
    })
}

impl Web for Https {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Reply, String> {
        let mut request = self.agent.get(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        reply(request.call().map_err(connection_error)?)
    }

    fn post(&self, url: &str, content_type: &str, body: &str) -> Result<Reply, String> {
        let response = self
            .agent
            .post(url)
            .header("Content-Type", content_type)
            .send(body)
            .map_err(connection_error)?;
        reply(response)
    }
}

impl kindware_core::alert::Post for Https {
    fn post(
        &self,
        url: &str,
        content_type: &str,
        body: &str,
    ) -> Result<kindware_core::alert::Reply, String> {
        let reply = Web::post(self, url, content_type, body)?;
        Ok(kindware_core::alert::Reply {
            status: reply.status,
            retry_after: reply.retry_after,
        })
    }
}

/// Never includes the address, which may be a secret webhook.
fn connection_error(error: ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) => "it took too long to answer".into(),
        ureq::Error::Io(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            "its name leads into a private network; not followed".into()
        }
        ureq::Error::Io(e) => format!("could not connect ({})", e.kind()),
        ureq::Error::HostNotFound => "the host was not found; check the connection".into(),
        ureq::Error::RequireHttpsOnly(_) => "the address must start with https://".into(),
        _ => "could not connect".into(),
    }
}

const MAX_RETRY_AFTER: u64 = 30;
const MAX_WAIT: Duration = Duration::from_secs(60);

/// Asks again after each wait when the service is busy: no connection, a
/// gateway error, or a request to slow down. Only for reads.
pub fn get_patiently(
    web: &dyn Web,
    url: &str,
    headers: &[(&str, &str)],
    waits: &[Duration],
) -> Result<Reply, String> {
    let mut waits = waits.iter();
    loop {
        let result = web.get(url, headers);
        // A rate limit is worth waiting for only when it ends soon.
        let busy = match &result {
            Err(_) => Some(Duration::ZERO),
            Ok(reply) => match (reply.status, reply.retry_after) {
                (500 | 502..=504, after) => Some(Duration::from_secs(after.unwrap_or(0))),
                (429, Some(after)) if after <= MAX_RETRY_AFTER => Some(Duration::from_secs(after)),
                _ => None,
            },
        };
        match (busy, waits.next()) {
            (Some(asked), Some(wait)) => std::thread::sleep(asked.clamp(*wait, MAX_WAIT)),
            _ => return result,
        }
    }
}

#[cfg(test)]
pub mod fake {
    //! A network that answers from a list, for tests.

    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Fake {
        /// (start of the URL, answer), used in order; each is used once.
        pub answers: Mutex<Vec<(String, Result<Reply, String>)>>,
        pub asked: Mutex<Vec<String>>,
        pub posted: Mutex<Vec<(String, String)>>,
        /// Headers sent with each GET, as "name: value".
        pub headers: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl Fake {
        pub fn answer(&self, url_start: &str, status: u16, body: &str) {
            let reply = Reply {
                status,
                body: body.as_bytes().to_vec(),
                ..Reply::default()
            };
            self.answers
                .lock()
                .unwrap()
                .push((url_start.into(), Ok(reply)));
        }

        pub fn fail(&self, url_start: &str) {
            self.answers
                .lock()
                .unwrap()
                .push((url_start.into(), Err("could not connect".into())));
        }

        pub fn redirect(&self, url_start: &str, to: &str) {
            let reply = Reply {
                status: 302,
                location: Some(to.into()),
                ..Reply::default()
            };
            self.answers
                .lock()
                .unwrap()
                .push((url_start.into(), Ok(reply)));
        }

        fn take(&self, url: &str) -> Result<Reply, String> {
            let mut answers = self.answers.lock().unwrap();
            match answers.iter().position(|(start, _)| url.starts_with(start)) {
                Some(index) => answers.remove(index).1,
                None => Err(format!("no answer for {url}")),
            }
        }
    }

    impl kindware_core::alert::Post for Fake {
        fn post(
            &self,
            url: &str,
            content_type: &str,
            body: &str,
        ) -> Result<kindware_core::alert::Reply, String> {
            let reply = Web::post(self, url, content_type, body)?;
            Ok(kindware_core::alert::Reply {
                status: reply.status,
                retry_after: reply.retry_after,
            })
        }
    }

    impl Web for Fake {
        fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Reply, String> {
            self.asked.lock().unwrap().push(url.into());
            let sent = headers.iter().map(|(n, v)| format!("{n}: {v}")).collect();
            self.headers.lock().unwrap().push((url.into(), sent));
            self.take(url)
        }

        fn post(&self, url: &str, _: &str, body: &str) -> Result<Reply, String> {
            self.posted.lock().unwrap().push((url.into(), body.into()));
            self.take(url)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::*;

    /// A server on this computer that answers every request with 200.
    fn local_server() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                use std::io::Write;
                let mut stream = stream;
                let mut buf = [0; 4096];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                );
            }
        });
        port
    }

    #[test]
    fn a_name_that_leads_to_this_computer_is_refused() {
        let port = local_server();
        let url = format!("http://localhost:{port}/x.js");
        let guarded = Https::for_pages(Duration::from_secs(10), false);
        let err = Web::get(&guarded, &url, &[]).unwrap_err();
        assert!(err.contains("private network"), "{err}");
        // When the watched page is here itself, it may be read.
        let open = Https::for_pages(Duration::from_secs(10), true);
        assert_eq!(Web::get(&open, &url, &[]).unwrap().status, 200);
        let alerts = Https::for_alerts(Duration::from_secs(10));
        assert_eq!(Web::get(&alerts, &url, &[]).unwrap().status, 200);
    }

    #[test]
    fn private_targets_are_recognised_without_guessing() {
        let page = |s: &str| url::Url::parse(s).unwrap();
        assert!(is_private_target(&page("http://localhost:8080/")));
        assert!(is_private_target(&page("http://10.1.2.3/")));
        assert!(is_private_target(&page("http://[::1]/")));
        assert!(!is_private_target(&page("https://1.1.1.1/")));
        assert!(!is_private_target(&page(
            "https://name-that-does-not-exist.invalid/"
        )));
    }

    #[test]
    fn busy_services_are_asked_again_but_not_forever() {
        let web = Fake::default();
        web.answer("https://slow.example/", 502, "");
        web.fail("https://slow.example/");
        web.answer("https://slow.example/", 200, "[]");
        let waits = [Duration::ZERO; 2];
        let reply = get_patiently(&web, "https://slow.example/?q=x", &[], &waits).unwrap();
        assert_eq!(reply.status, 200);

        web.answer("https://slow.example/", 502, "");
        web.answer("https://slow.example/", 503, "");
        web.answer("https://slow.example/", 504, "");
        let reply = get_patiently(&web, "https://slow.example/?q=x", &[], &waits).unwrap();
        assert_eq!(reply.status, 504);

        web.answer("https://slow.example/", 404, "");
        let reply = get_patiently(&web, "https://slow.example/?q=x", &[], &waits).unwrap();
        assert_eq!(reply.status, 404, "a plain refusal is not retried");
        web.answer("https://slow.example/", 429, "");
        let reply = get_patiently(&web, "https://slow.example/?q=x", &[], &waits).unwrap();
        assert_eq!(reply.status, 429, "an hourly limit is not waited for");
        assert_eq!(web.asked.lock().unwrap().len(), 8);
    }
}
