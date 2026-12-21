//! The whole program against a small web server on this computer: what it
//! prints, what it remembers and the exit codes a cron job relies on.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Pages = Arc<Mutex<HashMap<String, (u16, String)>>>;

struct Server {
    port: u16,
    pages: Pages,
    posted: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let pages: Pages = Arc::default();
        let posted: Arc<Mutex<Vec<String>>> = Arc::default();
        let (p, q) = (pages.clone(), posted.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(n) = lower.strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap_or(0);
                    }
                }
                let path = first.split(' ').nth(1).unwrap_or("/").to_string();
                let (status, body) = if first.starts_with("POST") {
                    let mut body = vec![0; length];
                    let _ = reader.read_exact(&mut body);
                    q.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&body).into());
                    (204, String::new())
                } else {
                    p.lock()
                        .unwrap()
                        .get(&path)
                        .cloned()
                        .unwrap_or((404, String::new()))
                };
                let kind = if path.ends_with(".js") {
                    "application/javascript"
                } else {
                    "text/html"
                };
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Server {
            port,
            pages,
            posted,
        }
    }

    fn set(&self, path: &str, status: u16, body: &str) {
        self.pages
            .lock()
            .unwrap()
            .insert(path.into(), (status, body.into()));
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

fn jsdelta(db: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_jsdelta"))
        .arg("--db")
        .arg(db)
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).into(),
        String::from_utf8_lossy(&out.stderr).into(),
    )
}

const PAGE: &str = r#"<script src="/main.1.js"></script>"#;

#[test]
fn watching_a_page_from_first_look_to_alert() {
    let server = Server::start();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("j.db");
    let page = server.url("/");
    server.set("/", 200, PAGE);
    server.set("/main.1.js", 200, r#"fetch("/api/users")"#);

    let (code, out, _) = jsdelta(&db, &["add", &page]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("first look: 1 endpoint"), "{out}");
    let hook = server.url("/hook");
    assert_eq!(jsdelta(&db, &["notify", "add", "webhook", &hook]).0, 0);

    // Nothing new.
    let (code, out, _) = jsdelta(&db, &["run"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("nothing new"), "{out}");

    // A deploy renames the bundle and adds an endpoint.
    server.set("/", 200, r#"<script src="/main.2.js"></script>"#);
    server.set(
        "/main.2.js",
        200,
        r#"fetch("/api/users");fetch("/api/admin/impersonate")"#,
    );
    let (code, out, _) = jsdelta(&db, &["run"]);
    assert_eq!(code, 3, "new endpoints: {out}");
    assert!(out.contains("! /api/admin/impersonate"), "{out}");
    assert!(out.contains("Sent 1 endpoint to webhook #1"), "{out}");
    let posted = server.posted.lock().unwrap().clone();
    assert_eq!(posted.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&posted[0]).unwrap();
    assert_eq!(body["new"][0]["endpoint"], "/api/admin/impersonate");

    // Told once.
    let (code, _, _) = jsdelta(&db, &["run"]);
    assert_eq!(code, 0);

    // A script of the page fails: the run says so and exits 2.
    server.set("/main.2.js", 500, "");
    let (code, out, _) = jsdelta(&db, &["run", "--json"]);
    assert_eq!(code, 2, "{out}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["targets"][0]["state"], "partial");

    // The page itself fails.
    server.set("/", 503, "");
    let (code, out, _) = jsdelta(&db, &["run"]);
    assert_eq!(code, 2);
    assert!(out.contains("NOT CHECKED"), "{out}");

    let (_, out, _) = jsdelta(&db, &["seen", "--since", "1d", "--json"]);
    let seen: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(seen.as_array().unwrap().len(), 1);
}

#[test]
fn an_alert_that_is_not_delivered_is_exit_2_and_stays_queued() {
    let server = Server::start();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("j.db");
    let page = server.url("/");
    server.set("/", 200, PAGE);
    server.set("/main.1.js", 200, r#"fetch("/api/a")"#);
    jsdelta(&db, &["add", &page]);
    // Nothing listens on port 9 of this computer.
    let (code, _, _) = jsdelta(&db, &["notify", "add", "webhook", "http://127.0.0.1:9/x"]);
    assert_eq!(code, 0);
    server.set("/main.1.js", 200, r#"fetch("/api/a");fetch("/api/b")"#);
    let (code, out, _) = jsdelta(&db, &["run"]);
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("not delivered") && out.contains("1 waiting"),
        "{out}"
    );
    assert!(
        !out.contains("127.0.0.1:9"),
        "the address is a secret: {out}"
    );
}

#[test]
fn scan_reports_what_it_could_not_read_even_into_a_file() {
    let server = Server::start();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("j.db");
    let page = server.url("/");
    server.set(
        "/",
        200,
        r#"<script src="/a.js"></script><script src="/gone.js"></script>"#,
    );
    server.set("/a.js", 200, r#"x("/api/v1/me")"#);
    let (code, out, err) = jsdelta(&db, &["scan", &page, "--json"]);
    assert_eq!(code, 2, "incomplete");
    let list: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(list[0]["endpoint"], "/api/v1/me");
    assert!(
        err.contains("note: could not read /gone.js: HTTP 404"),
        "{err}"
    );

    server.set("/", 200, r#"<script src="/a.js"></script>"#);
    let (code, out, _) = jsdelta(&db, &["scan", &page]);
    assert_eq!(code, 0);
    assert!(out.contains("/api/v1/me"), "{out}");
}

#[test]
fn errors_are_exit_2() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("j.db");
    let (code, _, err) = jsdelta(&db, &["notify", "add", "webhook", "http://example.com/"]);
    assert_eq!(code, 2);
    assert!(err.contains("https://"), "{err}");
    assert_eq!(jsdelta(&db, &["scan", "http://127.0.0.1:9/"]).0, 2);
    assert_eq!(jsdelta(&db, &["seen", "--since", "soon"]).0, 2);
}
