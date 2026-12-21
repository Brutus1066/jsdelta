//! What jsdelta remembers, in one SQLite file: the pages, every endpoint
//! ever read from them, where to send news, and what has not been sent yet.
//! Endpoints are never forgotten, so a script that fails to load for a day
//! cannot make its endpoints "new" again the next.

use rusqlite::{Connection, params};
use std::fs::File;
use std::path::{Path, PathBuf};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS targets (
    url TEXT PRIMARY KEY,
    added TEXT NOT NULL,
    baseline TEXT,
    last_check TEXT,
    last_problem TEXT,
    scripts INTEGER NOT NULL DEFAULT 0,
    headers TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE IF NOT EXISTS endpoints (
    target TEXT NOT NULL REFERENCES targets(url) ON DELETE CASCADE,
    endpoint TEXT NOT NULL,
    first_seen TEXT NOT NULL,
    file TEXT NOT NULL,
    news INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (target, endpoint)
);
CREATE TABLE IF NOT EXISTS channels (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    extra TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS pending (
    channel INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    PRIMARY KEY (channel, target, endpoint),
    FOREIGN KEY (target, endpoint) REFERENCES endpoints(target, endpoint) ON DELETE CASCADE
);
";
const VERSION: i64 = 1;

pub struct Store {
    db: Connection,
    path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetRow {
    pub url: String,
    pub added: String,
    /// When the first complete look was taken. Until then nothing is news.
    pub baseline: Option<String>,
    pub last_check: Option<String>,
    pub last_problem: Option<String>,
    pub scripts: i64,
    /// Secret values; only the names are ever shown.
    pub headers: Vec<(String, String)>,
    pub endpoints: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointRow {
    pub target: String,
    pub endpoint: String,
    pub first_seen: String,
    pub file: String,
}

/// Where alerts go: a webhook address or token (secret, never printed in
/// full), and such as a Telegram chat id or an ntfy server.
pub use kindware_core::alert::Channel;

/// Held for as long as a run lasts, so that two cannot overlap.
pub struct RunLock(#[allow(dead_code)] File);

impl Store {
    pub fn default_path() -> Result<PathBuf, String> {
        if let Some(path) = std::env::var_os("JSDELTA_DB").filter(|p| !p.is_empty()) {
            return Ok(PathBuf::from(path));
        }
        let dirs = directories::ProjectDirs::from("dev", "kindware", "jsdelta")
            .ok_or("could not find your home folder; set JSDELTA_DB to a file path")?;
        Ok(dirs.data_dir().join("jsdelta.db"))
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            private_dir(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        }
        // Made private before SQLite opens it, so there is no moment when
        // others could read it.
        private_file(path).map_err(|e| format!("could not create {}: {e}", path.display()))?;
        let db = Connection::open(path)
            .map_err(|e| format!("could not open {}: {e}", path.display()))?;
        let not_ours =
            |e: rusqlite::Error| format!("{} is not a jsdelta file: {e}", path.display());
        db.busy_timeout(std::time::Duration::from_secs(10))
            .and_then(|()| db.execute_batch("PRAGMA foreign_keys = ON;"))
            .map_err(not_ours)?;
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(not_ours)?;
        if version > VERSION {
            return Err(format!(
                "{} was written by a newer jsdelta; update this one",
                path.display()
            ));
        }
        db.execute_batch(SCHEMA).map_err(not_ours)?;
        db.execute_batch(&format!("PRAGMA user_version = {VERSION};"))
            .map_err(not_ours)?;
        Ok(Self {
            db,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Fails at once if another run holds it.
    pub fn lock(&self) -> Result<RunLock, String> {
        let path = self.path.with_extension("lock");
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| format!("could not create {}: {e}", path.display()))?;
        file.try_lock()
            .map_err(|_| "another jsdelta run is still going; wait for it to finish".to_string())?;
        Ok(RunLock(file))
    }

    /// Whether it was new. Headers of a page already watched are replaced.
    pub fn add_target(
        &self,
        url: &str,
        headers: &[(String, String)],
        now: &str,
    ) -> Result<bool, String> {
        let json = serde_json::to_string(headers).map_err(|e| e.to_string())?;
        let changed = self
            .db
            .execute(
                "INSERT OR IGNORE INTO targets (url, added, headers) VALUES (?1, ?2, ?3)",
                params![url, now, json],
            )
            .map_err(sql)?;
        if changed == 0 && !headers.is_empty() {
            self.db
                .execute(
                    "UPDATE targets SET headers = ?2 WHERE url = ?1",
                    params![url, json],
                )
                .map_err(sql)?;
        }
        Ok(changed == 1)
    }

    pub fn remove_target(&self, url: &str) -> Result<bool, String> {
        let changed = self
            .db
            .execute("DELETE FROM targets WHERE url = ?1", [url])
            .map_err(sql)?;
        Ok(changed == 1)
    }

    pub fn targets(&self) -> Result<Vec<TargetRow>, String> {
        let mut statement = self
            .db
            .prepare(
                "SELECT t.url, t.added, t.baseline, t.last_check, t.last_problem, t.scripts,
                        t.headers, (SELECT COUNT(*) FROM endpoints e WHERE e.target = t.url)
                 FROM targets t ORDER BY t.url",
            )
            .map_err(sql)?;
        let rows = statement
            .query_map([], |row| {
                let headers: String = row.get(6)?;
                // Dropping them would send requests without a header a
                // programme asked for, so a damaged list is an error.
                let headers = serde_json::from_str(&headers).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        6,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
                Ok(TargetRow {
                    url: row.get(0)?,
                    added: row.get(1)?,
                    baseline: row.get(2)?,
                    last_check: row.get(3)?,
                    last_problem: row.get(4)?,
                    scripts: row.get(5)?,
                    headers,
                    endpoints: row.get(7)?,
                })
            })
            .map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(sql)
    }

    /// Records what a look found. Returns the endpoints never seen before;
    /// when `news` is set they are also queued for every channel.
    pub fn record(
        &mut self,
        target: &str,
        found: &[(String, String)],
        now: &str,
        news: bool,
    ) -> Result<Vec<EndpointRow>, String> {
        let tx = self.db.transaction().map_err(sql)?;
        let mut new = Vec::new();
        {
            let mut insert = tx
                .prepare(
                    "INSERT OR IGNORE INTO endpoints (target, endpoint, first_seen, file, news)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(sql)?;
            let mut queue = tx
                .prepare(
                    "INSERT OR IGNORE INTO pending (channel, target, endpoint)
                     SELECT id, ?1, ?2 FROM channels",
                )
                .map_err(sql)?;
            for (endpoint, file) in found {
                if insert
                    .execute(params![target, endpoint, now, file, news])
                    .map_err(sql)?
                    == 1
                {
                    if news {
                        queue.execute(params![target, endpoint]).map_err(sql)?;
                    }
                    new.push(EndpointRow {
                        target: target.into(),
                        endpoint: endpoint.clone(),
                        first_seen: now.into(),
                        file: file.clone(),
                    });
                }
            }
        }
        tx.commit().map_err(sql)?;
        Ok(new)
    }

    /// How a look went. `baseline` marks the first complete one.
    pub fn checked(
        &self,
        target: &str,
        now: &str,
        problem: Option<&str>,
        scripts: Option<usize>,
        baseline: bool,
    ) -> Result<(), String> {
        self.db
            .execute(
                "UPDATE targets SET last_check = ?2, last_problem = ?3,
                    scripts = COALESCE(?4, scripts),
                    baseline = CASE WHEN ?5 AND baseline IS NULL THEN ?2 ELSE baseline END
                 WHERE url = ?1",
                params![target, now, problem, scripts.map(|n| n as i64), baseline],
            )
            .map_err(sql)?;
        Ok(())
    }

    /// Endpoints recorded since a time, newest first. The first look's are
    /// left out: they were there before you started watching.
    pub fn seen(&self, target: Option<&str>, since: &str) -> Result<Vec<EndpointRow>, String> {
        let mut statement = self
            .db
            .prepare(
                "SELECT e.target, e.endpoint, e.first_seen, e.file
                 FROM endpoints e
                 WHERE e.news = 1 AND e.first_seen >= ?1 AND (?2 IS NULL OR e.target = ?2)
                 ORDER BY e.first_seen DESC, e.target, e.endpoint",
            )
            .map_err(sql)?;
        let rows = statement
            .query_map(params![since, target], endpoint_row)
            .map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(sql)
    }

    pub fn add_channel(&self, kind: &str, target: &str, extra: &str) -> Result<i64, String> {
        self.db
            .execute(
                "INSERT INTO channels (kind, target, extra) VALUES (?1, ?2, ?3)",
                params![kind, target, extra],
            )
            .map_err(sql)?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn remove_channel(&self, id: i64) -> Result<bool, String> {
        let changed = self
            .db
            .execute("DELETE FROM channels WHERE id = ?1", [id])
            .map_err(sql)?;
        Ok(changed == 1)
    }

    pub fn channels(&self) -> Result<Vec<Channel>, String> {
        let mut statement = self
            .db
            .prepare("SELECT id, kind, target, extra FROM channels ORDER BY id")
            .map_err(sql)?;
        let rows = statement
            .query_map([], |row| {
                Ok(Channel {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    target: row.get(2)?,
                    extra: row.get(3)?,
                })
            })
            .map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(sql)
    }

    /// What this channel has not been told yet, oldest first.
    pub fn pending(&self, channel: i64) -> Result<Vec<EndpointRow>, String> {
        let mut statement = self
            .db
            .prepare(
                "SELECT e.target, e.endpoint, e.first_seen, e.file
                 FROM pending p JOIN endpoints e ON e.target = p.target AND e.endpoint = p.endpoint
                 WHERE p.channel = ?1 ORDER BY e.first_seen, e.target, e.endpoint",
            )
            .map_err(sql)?;
        let rows = statement.query_map([channel], endpoint_row).map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(sql)
    }

    pub fn mark_sent(&mut self, channel: i64, rows: &[EndpointRow]) -> Result<(), String> {
        let tx = self.db.transaction().map_err(sql)?;
        {
            let mut delete = tx
                .prepare("DELETE FROM pending WHERE channel = ?1 AND target = ?2 AND endpoint = ?3")
                .map_err(sql)?;
            for row in rows {
                delete
                    .execute(params![channel, row.target, row.endpoint])
                    .map_err(sql)?;
            }
        }
        tx.commit().map_err(sql)
    }
}

fn endpoint_row(row: &rusqlite::Row) -> rusqlite::Result<EndpointRow> {
    Ok(EndpointRow {
        target: row.get(0)?,
        endpoint: row.get(1)?,
        first_seen: row.get(2)?,
        file: row.get(3)?,
    })
}

fn sql(error: rusqlite::Error) -> String {
    format!("the jsdelta file could not be read or written: {error}")
}

/// Webhook addresses and header values are secrets, so only the owner may
/// read the folder jsdelta creates and the file. An existing folder is left
/// as it is.
#[cfg(unix)]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if dir.is_dir() {
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(unix)]
fn private_file(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

/// On Windows the default file is in the user's own AppData, which others
/// cannot read; the README warns about `--db` in a shared folder.
#[cfg(not(unix))]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(not(unix))]
fn private_file(_: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(list: &[&str]) -> Vec<(String, String)> {
        list.iter()
            .map(|e| (e.to_string(), "f.js".into()))
            .collect()
    }

    #[test]
    fn endpoints_are_news_once_and_never_on_the_first_look() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("s.db")).unwrap();
        let t = "https://app.example.com/";
        assert!(store.add_target(t, &[], "2026-01-01T00:00:00Z").unwrap());
        assert!(!store.add_target(t, &[], "2026-01-01T00:00:00Z").unwrap());
        let hook = store.add_channel("webhook", "https://x", "").unwrap();

        let first = store
            .record(t, &found(&["/a", "/b"]), "2026-01-01T01:00:00Z", false)
            .unwrap();
        assert_eq!(first.len(), 2);
        store
            .checked(t, "2026-01-01T01:00:00Z", None, Some(3), true)
            .unwrap();
        assert!(store.pending(hook).unwrap().is_empty());

        let new = store
            .record(t, &found(&["/a", "/c"]), "2026-01-02T00:00:00Z", true)
            .unwrap();
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].endpoint, "/c");
        assert_eq!(store.pending(hook).unwrap().len(), 1);
        // "/b" is gone from the scripts but stays remembered.
        let again = store
            .record(t, &found(&["/b", "/c"]), "2026-01-03T00:00:00Z", true)
            .unwrap();
        assert!(again.is_empty());
        let seen = store.seen(None, "2026-01-01T00:00:00Z").unwrap();
        assert_eq!(seen.len(), 1, "the first look is not news");

        let pending = store.pending(hook).unwrap();
        store.mark_sent(hook, &pending).unwrap();
        assert!(store.pending(hook).unwrap().is_empty());
        let row = &store.targets().unwrap()[0];
        assert_eq!((row.endpoints, row.scripts), (3, 3));
        assert!(store.remove_target(t).unwrap());
        assert!(store.targets().unwrap().is_empty());
    }

    #[test]
    fn a_damaged_header_list_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("s.db")).unwrap();
        store.add_target("https://a.example/", &[], "now").unwrap();
        store
            .db
            .execute("UPDATE targets SET headers = 'not json'", [])
            .unwrap();
        assert!(store.targets().is_err());
    }

    #[test]
    fn headers_are_kept_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("s.db")).unwrap();
        let t = "https://app.example.com/";
        let h = vec![("X-Bug-Bounty".to_string(), "me".to_string())];
        store.add_target(t, &h, "now").unwrap();
        assert_eq!(store.targets().unwrap()[0].headers, h);
        let h2 = vec![("Cookie".to_string(), "s=1".to_string())];
        store.add_target(t, &h2, "now").unwrap();
        assert_eq!(store.targets().unwrap()[0].headers, h2);
    }
}
