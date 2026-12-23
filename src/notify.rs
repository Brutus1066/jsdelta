//! Telling you. An endpoint leaves the queue only once the service has
//! accepted the message that holds it, so a failed delivery is tried again
//! next run.
//!
//! Checking addresses, hiding secrets, building each service's message and
//! retrying are shared with the other Kindware tools (`kindware_core::alert`).

use crate::store::{EndpointRow, Store};
use kindware_core::alert::{self, Channel, Line, Post};
use serde_json::{Map, Value, json};
use std::time::Duration;

pub use kindware_core::alert::{Kind, redact, validate};

/// Between two messages to one channel, so as not to be limited.
const PAUSE: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 1 });

fn sleep(wait: Duration) {
    if !cfg!(test) {
        std::thread::sleep(wait);
    }
}

fn data(rows: &[EndpointRow]) -> Map<String, Value> {
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "target": r.target,
                "endpoint": r.endpoint,
                "file": r.file,
                "first_seen": r.first_seen,
                "methods": r.methods,
            })
        })
        .collect();
    let mut data = Map::new();
    data.insert("new".into(), Value::Array(list));
    data
}

/// Messages, each with the endpoints it holds, grouped by page.
fn messages(rows: &[EndpointRow]) -> Vec<(String, Vec<EndpointRow>)> {
    let mut sorted: Vec<&EndpointRow> = rows.iter().collect();
    sorted.sort_by(|a, b| (&a.target, &a.endpoint).cmp(&(&b.target, &b.endpoint)));
    let lines: Vec<Line<EndpointRow>> = sorted
        .into_iter()
        .map(|row| {
            let mark = if crate::extract::is_interesting(&row.endpoint) {
                "!"
            } else {
                " "
            };
            let mut text = format!(" {mark} {}", row.endpoint);
            if !row.methods.is_empty() {
                text.push_str(&format!("  {}", row.methods.join(" ")));
            }
            Line {
                group: row.target.clone(),
                text: kindware_core::text::plain(&text),
                item: row.clone(),
            }
        })
        .collect();
    let plural = if rows.len() == 1 { "" } else { "s" };
    alert::messages(
        &format!("jsdelta: {} new endpoint{plural}", rows.len()),
        &lines,
    )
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
pub fn send_pending(store: &mut Store, post: &dyn Post) -> Result<Vec<Delivery>, String> {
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
        let batches = messages(&rows).into_iter().take(alert::MAX_MESSAGES);
        for (index, (text, held)) in batches.enumerate() {
            if index > 0 {
                std::thread::sleep(PAUSE);
            }
            let result = alert::request(&channel, &text, data(&held))
                .and_then(|r| alert::deliver(post, &r, sleep));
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

pub fn send_test(post: &dyn Post, channel: &Channel) -> Result<(), String> {
    let text = "jsdelta: test message. Alerts for new endpoints will arrive here.";
    alert::deliver(post, &alert::request(channel, text, data(&[]))?, sleep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crawl::Found;
    use crate::http::fake::Fake;
    use crate::store::Given;

    const HOOK: &str = "https://hook.example/x";

    fn row(n: usize) -> EndpointRow {
        EndpointRow {
            target: "https://app.example.com/".into(),
            endpoint: format!("/api/v2/resource-{n:03}/items"),
            first_seen: "t".into(),
            file: "f".into(),
            ..EndpointRow::default()
        }
    }

    #[test]
    fn long_lists_are_split_and_never_cut() {
        let rows: Vec<_> = (0..300).map(row).collect();
        let all = messages(&rows);
        assert!(all.len() > 1);
        assert!(all.iter().all(|(text, _)| text.len() <= alert::MESSAGE));
        assert_eq!(all.iter().map(|(_, held)| held.len()).sum::<usize>(), 300);
        assert!(
            all[0]
                .0
                .starts_with("jsdelta: 300 new endpoints\nhttps://app.example.com/\n")
        );
    }

    #[test]
    fn hidden_characters_never_reach_a_message() {
        let mut r = row(1);
        r.endpoint = "/api/\u{202e}nimda".into();
        assert!(!messages(&[r])[0].0.contains('\u{202e}'));
    }

    #[test]
    fn endpoints_stay_queued_until_a_message_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("s.db")).unwrap();
        let t = "https://app.example.com/";
        store.add_target(t, &Given::default(), "t0").unwrap();
        let id = store.add_channel("webhook", HOOK, "").unwrap();
        let at = Found {
            file: "f.js".into(),
            methods: ["POST".to_string()].into(),
        };
        let found = [("/api/admin".to_string(), at)].into();
        store.record(t, &found, "t1", true, true).unwrap();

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
        assert!(
            body["text"]
                .as_str()
                .unwrap()
                .contains("! /api/admin  POST")
        );
        drop(posted);
        assert!(send_pending(&mut store, &web).unwrap().is_empty());
        assert!(store.pending(id).unwrap().is_empty());
    }

    #[test]
    fn a_test_message_has_the_same_shape() {
        let web = Fake::default();
        web.answer("https://hook.example/", 200, "");
        let c = Channel {
            id: 1,
            kind: "webhook".into(),
            target: HOOK.into(),
            extra: String::new(),
        };
        send_test(&web, &c).unwrap();
        let body: Value = serde_json::from_str(&web.posted.lock().unwrap()[0].1).unwrap();
        assert_eq!(body["new"], json!([]));
    }
}
