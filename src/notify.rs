//! Telling you. An endpoint leaves the queue only once the service has
//! accepted the message that holds it, so a failed delivery is tried again
//! next run.
//! Addresses and tokens are secrets: they are never printed, and errors never
//! contain them.

use crate::http::Web;
use crate::store::{Channel, EndpointRow, Store};
use serde_json::{Value, json};
use std::time::Duration;

/// Bytes of text in one message; Discord's limit, 2000, is the lowest.
const MESSAGE: usize = 1800;
/// Messages to one channel in one run; the rest wait for the next.
const MAX_MESSAGES: usize = 10;
const MAX_WAIT: u64 = 60;
const TRIES: usize = 3;
const PAUSE: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 1 });

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Discord,
    Slack,
    Telegram,
    Ntfy,
    Webhook,
}

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Telegram => "telegram",
            Self::Ntfy => "ntfy",
            Self::Webhook => "webhook",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        [
            Self::Discord,
            Self::Slack,
            Self::Telegram,
            Self::Ntfy,
            Self::Webhook,
        ]
        .into_iter()
        .find(|kind| kind.id() == id)
    }
}

/// HTTPS only, except to this computer.
pub fn is_safe_address(url: &str) -> bool {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        return !rest.is_empty() && !rest.starts_with('/');
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    // `user@evil.example` would hide the real host behind a harmless name.
    if host.contains('@') || host.contains('\\') {
        return false;
    }
    let host = host.split(':').next().unwrap_or("");
    host == "127.0.0.1" || host == "localhost"
}

fn is_word(text: &str, extra: &str) -> bool {
    !text.is_empty()
        && text.len() <= 200
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// Checks what was typed and gives the (target, extra) pair to store.
pub fn validate(kind: Kind, first: &str, second: &str) -> Result<(String, String), String> {
    let (first, second) = (first.trim(), second.trim());
    match kind {
        Kind::Discord | Kind::Slack => {
            if !first.starts_with("https://") || !is_safe_address(first) {
                return Err("give the webhook address; it starts with https://".into());
            }
        }
        Kind::Webhook => {
            if !is_safe_address(first) {
                return Err("the address must start with https://".into());
            }
        }
        Kind::Telegram => {
            let (id, secret) = first.split_once(':').unwrap_or(("", ""));
            if !is_word(id, "") || !is_word(secret, "_-") {
                return Err(
                    "that is not a bot token; @BotFather gives one such as 123456:ABC".into(),
                );
            }
            let chat = second.strip_prefix(['-', '@']).unwrap_or(second);
            if !is_word(chat, "_") {
                return Err("give the chat id (a number) or the @name of the channel".into());
            }
        }
        Kind::Ntfy => {
            if !is_word(first, "_-") {
                return Err("an ntfy topic has only letters, digits, - and _".into());
            }
            if !is_safe_address(second) {
                return Err("the ntfy server must start with https://".into());
            }
            return Ok((first.into(), second.trim_end_matches('/').into()));
        }
    }
    Ok((first.into(), second.into()))
}

/// Enough to tell two apart, not enough to use.
pub fn redact(channel: &Channel) -> String {
    let count = channel.target.chars().count();
    let tail: String = channel
        .target
        .chars()
        .skip(count.saturating_sub(4))
        .collect();
    match Kind::from_id(&channel.kind) {
        Some(Kind::Ntfy) => format!("topic ...{tail} on {}", host(&channel.extra)),
        Some(Kind::Telegram) => format!("chat {}, token ...{tail}", channel.extra),
        Some(Kind::Webhook) => format!("{} ...{tail}", host(&channel.target)),
        _ => format!("...{tail}"),
    }
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    host.rsplit('@').next().unwrap_or("")
}

struct Request {
    url: String,
    content_type: &'static str,
    body: String,
}

/// The request that carries `text`. Nothing may ping anyone, and no service
/// may open the endpoints to preview them, which would call the very
/// endpoints being reported.
fn request(channel: &Channel, text: &str, data: Value) -> Result<Request, String> {
    let kind = Kind::from_id(&channel.kind).ok_or("unknown kind of channel; remove it")?;
    // Edited by hand, the file must still not send anything unencrypted.
    validate(kind, &channel.target, &channel.extra)?;
    let json = "application/json";
    // Backticks are taken out of the text, so it cannot leave the code block.
    let block = format!("```\n{}\n```", text.replace('`', "'"));
    let to = |url: String, content_type, body: String| Request {
        url,
        content_type,
        body,
    };
    let target = channel.target.clone();
    Ok(match kind {
        Kind::Discord => to(
            target,
            json,
            // Flag 4 shows no link previews.
            json!({ "content": block, "flags": 4, "allowed_mentions": { "parse": [] } })
                .to_string(),
        ),
        Kind::Slack => to(
            target,
            json,
            json!({ "text": block, "unfurl_links": false, "unfurl_media": false }).to_string(),
        ),
        Kind::Telegram => to(
            format!("https://api.telegram.org/bot{target}/sendMessage"),
            json,
            json!({
                "chat_id": channel.extra,
                "text": text,
                "link_preview_options": { "is_disabled": true },
            })
            .to_string(),
        ),
        Kind::Ntfy => to(
            format!("{}/{target}", channel.extra),
            "text/plain; charset=utf-8",
            text.to_string(),
        ),
        Kind::Webhook => {
            let mut body = json!({ "text": text, "new": [] });
            if let (Some(body), Value::Object(data)) = (body.as_object_mut(), data) {
                body.extend(data);
            }
            to(target, json, body.to_string())
        }
    })
}

/// Waits when asked to slow down.
fn deliver(web: &dyn Web, request: &Request) -> Result<(), String> {
    if !is_safe_address(&request.url) {
        return Err("the address must start with https://".into());
    }
    let mut tries = 0;
    loop {
        tries += 1;
        let reply = web.post(&request.url, request.content_type, &request.body)?;
        match reply.status {
            200..=299 => return Ok(()),
            429 if tries < TRIES => {
                let wait = reply.retry_after.unwrap_or(5).min(MAX_WAIT);
                let wait = if cfg!(test) { 0 } else { wait };
                std::thread::sleep(Duration::from_secs(wait));
            }
            429 => return Err("it asks to slow down".into()),
            status => return Err(format!("it answered HTTP {status}")),
        }
    }
}

fn data(rows: &[EndpointRow]) -> Value {
    let list: Vec<_> = rows
        .iter()
        .map(|r| {
            json!({
                "target": r.target,
                "endpoint": r.endpoint,
                "file": r.file,
                "first_seen": r.first_seen,
            })
        })
        .collect();
    json!({ "new": list })
}

fn line(row: &EndpointRow) -> String {
    let mark = if crate::extract::is_interesting(&row.endpoint) {
        "!"
    } else {
        " "
    };
    format!(" {mark} {}", row.endpoint)
}

/// Messages of at most `MESSAGE` bytes, each with the endpoints it holds.
fn messages(rows: &[EndpointRow]) -> Vec<(String, Vec<EndpointRow>)> {
    let mut sorted: Vec<&EndpointRow> = rows.iter().collect();
    sorted.sort_by(|a, b| (&a.target, &a.endpoint).cmp(&(&b.target, &b.endpoint)));
    let plural = if rows.len() == 1 { "" } else { "s" };
    let title = format!("jsdelta: {} new endpoint{plural}", rows.len());
    let mut all: Vec<(String, Vec<EndpointRow>)> = Vec::new();
    let mut target = "";
    for row in sorted {
        let mut entry = line(row);
        // One endpoint longer than a message is shortened, never dropped.
        if entry.len() > MESSAGE / 2 {
            let cut = (0..=MESSAGE / 2)
                .rev()
                .find(|&i| entry.is_char_boundary(i))
                .unwrap_or(0);
            entry.truncate(cut);
            entry.push_str("...");
        }
        let header = if row.target == target {
            String::new()
        } else {
            format!("\n{}", row.target)
        };
        match all.last_mut() {
            Some((text, held)) if text.len() + header.len() + entry.len() < MESSAGE => {
                text.push_str(&header);
                text.push('\n');
                text.push_str(&entry);
                held.push(row.clone());
            }
            _ => {
                let text = format!("{title}\n{}\n{entry}", row.target);
                all.push((text, vec![row.clone()]));
            }
        }
        target = &row.target;
    }
    all
}

#[derive(Debug, PartialEq, Eq)]
pub struct Delivery {
    pub id: i64,
    pub kind: String,
    pub sent: usize,
    /// Still waiting for a later run.
    pub left: usize,
    pub problem: Option<String>,
}

/// Sends each channel what it has not had.
pub fn send_pending(store: &mut Store, web: &dyn Web) -> Result<Vec<Delivery>, String> {
    let mut all = Vec::new();
    for channel in store.channels()? {
        let rows = store.pending(channel.id)?;
        if rows.is_empty() {
            continue;
        }
        let mut delivery = Delivery {
            id: channel.id,
            kind: channel.kind.clone(),
            sent: 0,
            left: rows.len(),
            problem: None,
        };
        let batches = messages(&rows).into_iter().take(MAX_MESSAGES);
        for (index, (text, held)) in batches.enumerate() {
            if index > 0 {
                std::thread::sleep(PAUSE);
            }
            let result = request(&channel, &text, data(&held)).and_then(|r| deliver(web, &r));
            if let Err(why) = result {
                delivery.problem = Some(why);
                break;
            }
            store.mark_sent(channel.id, &held)?;
            delivery.sent += held.len();
            delivery.left -= held.len();
        }
        all.push(delivery);
    }
    Ok(all)
}

pub fn send_test(web: &dyn Web, channel: &Channel) -> Result<(), String> {
    let text = "jsdelta: test message. Alerts for new endpoints will arrive here.";
    deliver(web, &request(channel, text, json!({}))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::fake::Fake;

    const HOOK: &str = "https://hook.example/x";

    fn channel(kind: &str, target: &str, extra: &str) -> Channel {
        Channel {
            id: 1,
            kind: kind.into(),
            target: target.into(),
            extra: extra.into(),
        }
    }

    #[test]
    fn addresses_stay_encrypted_unless_local() {
        for good in [HOOK, "http://127.0.0.1:8080/x", "http://localhost/x"] {
            assert!(is_safe_address(good), "{good}");
        }
        for bad in [
            "http://example.com/",
            "http://127.0.0.1.example.com/",
            "http://localhost:80@example.com/",
            "https://",
            "https://a.example/ x",
            "ftp://localhost/",
        ] {
            assert!(!is_safe_address(bad), "{bad}");
        }
    }

    #[test]
    fn nothing_pings_previews_or_shows_the_secret() {
        let c = channel(
            "discord",
            "https://discord.com/api/webhooks/1/SECRETTOKEN",
            "",
        );
        let body = request(&c, "/api/`x`", json!({})).unwrap().body;
        assert!(
            body.contains(r#""parse":[]"#) && body.contains(r#""flags":4"#),
            "{body}"
        );
        assert!(!body.contains("`x`"), "{body}");
        assert!(!redact(&c).contains("SECRET"));
        let c = channel("telegram", "1234:SECRETabcd", "-5");
        assert!(!redact(&c).contains("SECRET"));
        assert!(validate(Kind::Telegram, "12:Ab/../x", "1").is_err());
    }

    #[test]
    fn long_lists_are_split_and_never_cut() {
        let rows: Vec<_> = (0..300)
            .map(|n| EndpointRow {
                target: "https://app.example.com/".into(),
                endpoint: format!("/api/v2/resource-{n:03}/items"),
                first_seen: "t".into(),
                file: "f".into(),
            })
            .collect();
        let all = messages(&rows);
        assert!(all.len() > 1);
        assert!(all.iter().all(|(text, _)| text.len() <= MESSAGE));
        assert_eq!(all.iter().map(|(_, held)| held.len()).sum::<usize>(), 300);
    }

    #[test]
    fn endpoints_stay_queued_until_a_message_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("s.db")).unwrap();
        let t = "https://app.example.com/";
        store.add_target(t, &[], "t0").unwrap();
        let id = store.add_channel("webhook", HOOK, "").unwrap();
        let found = vec![("/api/admin".to_string(), "f.js".to_string())];
        store.record(t, &found, "t1", true).unwrap();

        let web = Fake::default();
        web.answer("https://hook.example/", 500, "");
        let out = send_pending(&mut store, &web).unwrap();
        assert_eq!((out[0].sent, out[0].left), (0, 1));
        assert!(!out[0].problem.as_ref().unwrap().contains("hook.example"));

        web.answer("https://hook.example/", 204, "");
        let out = send_pending(&mut store, &web).unwrap();
        assert_eq!((out[0].sent, out[0].left), (1, 0));
        let posted = web.posted.lock().unwrap();
        let body: Value = serde_json::from_str(&posted[0].1).unwrap();
        assert_eq!(body["new"][0]["endpoint"], "/api/admin");
        assert!(body["text"].as_str().unwrap().contains("! /api/admin"));
        drop(posted);
        assert!(send_pending(&mut store, &web).unwrap().is_empty());
        assert!(store.pending(id).unwrap().is_empty());
    }
}
