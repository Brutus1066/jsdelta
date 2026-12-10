//! Every request to the network goes through here: bounded in time and size,
//! no automatic redirects, and a few patient retries for busy servers.

use std::io::Read;
use std::time::Duration;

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

impl Https {
    /// `plain` allows `http://`: for the sites you watch, which you chose, and
    /// for a webhook on this computer. Alerts are checked separately.
    pub fn new(timeout: Duration, plain: bool) -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(!plain)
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
        Self {
            agent: config.into(),
        }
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
        .take(MAX_BODY)
        .read_to_end(&mut body)
        .map_err(|e| format!("the answer was cut off: {e}"))?;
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

/// Never includes the address, which may be a secret webhook.
fn connection_error(error: ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) => "it took too long to answer".into(),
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
