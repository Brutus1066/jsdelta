//! What jsdelta remembers, in one SQLite file: the pages, every endpoint
//! ever read from them, where to send news, and what has not been sent yet.
//! Endpoints are never forgotten, so a script that fails to load for a day
//! cannot make its endpoints "new" again the next.

use crate::crawl::{Found, Settings};
use crate::extract::READER;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, HashSet};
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
    headers TEXT NOT NULL DEFAULT '[]',
    third_party INTEGER NOT NULL DEFAULT 0,
    max_scripts INTEGER NOT NULL DEFAULT 1000,
    reader INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS endpoints (
    target TEXT NOT NULL REFERENCES targets(url) ON DELETE CASCADE,
    endpoint TEXT NOT NULL,
    first_seen TEXT NOT NULL,
    file TEXT NOT NULL,
    news INTEGER NOT NULL DEFAULT 0,
    methods TEXT NOT NULL DEFAULT '',
    gone TEXT,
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
/// From the first layout, of 0.1 and 0.2, to this one.
const FROM_1: &str = "
ALTER TABLE targets ADD COLUMN third_party INTEGER NOT NULL DEFAULT 0;
ALTER TABLE targets ADD COLUMN max_scripts INTEGER NOT NULL DEFAULT 1000;
ALTER TABLE targets ADD COLUMN reader INTEGER NOT NULL DEFAULT 1;
ALTER TABLE endpoints ADD COLUMN methods TEXT NOT NULL DEFAULT '';
ALTER TABLE endpoints ADD COLUMN gone TEXT;
";
const VERSION: i64 = 2;

pub struct Store {
    db: Connection,
    path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct TargetRow {
    pub url: String,
    pub added: String,
    /// When the first complete look was taken. Until then nothing is news.
    pub baseline: Option<String>,
    pub last_check: Option<String>,
    pub last_problem: Option<String>,
    pub scripts: i64,
    /// Header values are secret; only the names are ever shown.
    pub settings: Settings,
    /// The last complete look was taken by a jsdelta that read scripts as
    /// this one does.
    pub same_reader: bool,
    /// Endpoints in the scripts as of the last look.
    pub endpoints: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EndpointRow {
    pub target: String,
    pub endpoint: String,
    pub first_seen: String,
    pub file: String,
    /// HTTP methods it is called with, as far as the code says.
    pub methods: Vec<String>,
    /// Since when it is no longer in the scripts.
    pub gone: Option<String>,
}

/// What one look changed.
#[derive(Debug, Default)]
pub struct Changes {
    /// Never seen before.
    pub new: Vec<EndpointRow>,
    /// In the scripts until now.
    pub gone: Vec<EndpointRow>,
    /// Gone before, and in the scripts again.
    pub back: Vec<EndpointRow>,
}

/// Where alerts go: a webhook address or token (secret, never printed in
/// full), and such as a Telegram chat id or an ntfy server.
pub use kindware_core::alert::Channel;

/// The settings given for a page; what is left out stays as it was.
#[derive(Clone, Debug, Default)]
pub struct Given {
    pub headers: Option<Vec<(String, String)>>,
    pub third_party: bool,
    pub max_scripts: Option<usize>,
}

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
        Self::prepare(db, path)
    }

    /// One that is forgotten when the program ends.
    pub fn in_memory() -> Result<Self, String> {
        Self::prepare(Connection::open_in_memory().map_err(sql)?, Path::new(""))
    }

    fn prepare(db: Connection, path: &Path) -> Result<Self, String> {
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
        // All or nothing, so that a crash cannot leave a file between two layouts.
        let change = if version == 1 { FROM_1 } else { SCHEMA };
        if version < VERSION {
            db.execute_batch(&format!(
                "BEGIN IMMEDIATE; {change} PRAGMA user_version = {VERSION}; COMMIT;"
            ))
            .map_err(not_ours)?;
        }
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

    /// Whether it was new. For a page already watched, the settings given
    /// replace the old ones.
    pub fn add_target(&self, url: &str, given: &Given, now: &str) -> Result<bool, String> {
        let headers = given
            .headers
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| e.to_string())?;
        let added = self
            .db
            .execute(
                "INSERT OR IGNORE INTO targets (url, added) VALUES (?1, ?2)",
                params![url, now],
            )
            .map_err(sql)?
            == 1;
        // Reading more scripts brings endpoints that are not new on the site,
        // so the next look only learns them, as after an update of jsdelta.
        self.db
            .execute(
                "UPDATE targets SET headers = COALESCE(?2, headers),
                    max_scripts = COALESCE(?3, max_scripts),
                    reader = CASE WHEN ?4 AND NOT third_party THEN 0 ELSE reader END,
                    third_party = third_party OR ?4
                 WHERE url = ?1",
                params![
                    url,
                    headers,
                    given.max_scripts.map(|n| n as i64),
                    given.third_party
                ],
            )
            .map_err(sql)?;
        Ok(added)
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
                        t.headers, t.third_party, t.max_scripts, t.reader,
                        (SELECT COUNT(*) FROM endpoints e WHERE e.target = t.url AND e.gone IS NULL)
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
                    settings: Settings {
                        headers,
                        third_party: row.get(7)?,
                        max_scripts: row.get::<_, i64>(8)? as usize,
                    },
                    same_reader: row.get::<_, i64>(9)? == READER,
                    endpoints: row.get(10)?,
                })
            })
            .map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(sql)
    }

    /// Records what a look found. New endpoints are queued for every channel
    /// when `news` is set. Only a `complete` look can say that one is gone.
    pub fn record(
        &mut self,
        target: &str,
        found: &BTreeMap<String, Found>,
        now: &str,
        news: bool,
        complete: bool,
    ) -> Result<Changes, String> {
        let mut changes = Changes::default();
        let tx = self.db.transaction().map_err(sql)?;
        {
            let mut known = tx
                .prepare("SELECT gone FROM endpoints WHERE target = ?1 AND endpoint = ?2")
                .map_err(sql)?;
            let mut insert = tx
                .prepare(
                    "INSERT INTO endpoints (target, endpoint, first_seen, file, news, methods)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(sql)?;
            let mut update = tx
                .prepare(
                    "UPDATE endpoints SET gone = NULL, methods = ?3
                     WHERE target = ?1 AND endpoint = ?2",
                )
                .map_err(sql)?;
            let mut queue = tx
                .prepare(
                    "INSERT OR IGNORE INTO pending (channel, target, endpoint)
                     SELECT id, ?1, ?2 FROM channels",
                )
                .map_err(sql)?;
            for (endpoint, at) in found {
                let methods: Vec<String> = at.methods.iter().cloned().collect();
                let joined = methods.join(" ");
                let row = EndpointRow {
                    target: target.into(),
                    endpoint: endpoint.clone(),
                    first_seen: now.into(),
                    file: at.file.clone(),
                    methods,
                    gone: None,
                };
                let was: Option<Option<String>> = known
                    .query_row(params![target, endpoint], |row| row.get(0))
                    .optional()
                    .map_err(sql)?;
                match was {
                    None => {
                        insert
                            .execute(params![target, endpoint, now, at.file, news, joined])
                            .map_err(sql)?;
                        if news {
                            queue.execute(params![target, endpoint]).map_err(sql)?;
                        }
                        changes.new.push(row);
                    }
                    Some(gone) => {
                        update
                            .execute(params![target, endpoint, joined])
                            .map_err(sql)?;
                        if gone.is_some() {
                            changes.back.push(row);
                        }
                    }
                }
            }
            if complete {
                let mut mark = tx
                    .prepare("UPDATE endpoints SET gone = ?3 WHERE target = ?1 AND endpoint = ?2")
                    .map_err(sql)?;
                let mut statement = tx
                    .prepare(&format!(
                        "SELECT {COLUMNS} FROM endpoints e
                         WHERE e.target = ?1 AND e.gone IS NULL ORDER BY e.endpoint"
                    ))
                    .map_err(sql)?;
                let rows = statement.query_map([target], endpoint_row).map_err(sql)?;
                for row in rows {
                    let row = row.map_err(sql)?;
                    if !found.contains_key(&row.endpoint) {
                        mark.execute(params![target, row.endpoint, now])
                            .map_err(sql)?;
                        changes.gone.push(row);
                    }
                }
            }
        }
        tx.commit().map_err(sql)?;
        Ok(changes)
    }

    /// Forgets endpoints a former jsdelta wrote in another way, such as
    /// `/users/` for what is now `/users/{}`: they are not gone from the site.
    pub fn forget_renamed(
        &self,
        target: &str,
        gone: &[EndpointRow],
        found: &BTreeMap<String, Found>,
    ) -> Result<(), String> {
        let shorter: HashSet<&str> = found
            .keys()
            .flat_map(|e| e.match_indices("{}").map(|(at, _)| &e[..at]))
            .collect();
        for row in gone {
            if shorter.contains(row.endpoint.as_str()) {
                self.db
                    .execute(
                        "DELETE FROM endpoints WHERE target = ?1 AND endpoint = ?2",
                        params![target, row.endpoint],
                    )
                    .map_err(sql)?;
            }
        }
        Ok(())
    }

    /// How a look went. From the first `complete` one on, others bring news.
    pub fn checked(
        &self,
        target: &str,
        now: &str,
        problem: Option<&str>,
        scripts: Option<usize>,
        complete: bool,
    ) -> Result<(), String> {
        self.db
            .execute(
                "UPDATE targets SET last_check = ?2, last_problem = ?3,
                    scripts = COALESCE(?4, scripts),
                    baseline = CASE WHEN ?5 AND baseline IS NULL THEN ?2 ELSE baseline END,
                    reader = CASE WHEN ?5 THEN ?6 ELSE reader END
                 WHERE url = ?1",
                params![
                    target,
                    now,
                    problem,
                    scripts.map(|n| n as i64),
                    complete,
                    READER
                ],
            )
            .map_err(sql)?;
        Ok(())
    }

    /// Endpoints recorded since a time, newest first. The first look's are
    /// left out: they were there before you started watching.
    pub fn seen(&self, target: Option<&str>, since: &str) -> Result<Vec<EndpointRow>, String> {
        let mut statement = self
            .db
            .prepare(&format!(
                "SELECT {COLUMNS}
                 FROM endpoints e
                 WHERE e.news = 1 AND e.first_seen >= ?1 AND (?2 IS NULL OR e.target = ?2)
                 ORDER BY e.first_seen DESC, e.target, e.endpoint"
            ))
            .map_err(sql)?;
        let rows = statement
            .query_map(params![since, target], endpoint_row)
            .map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(sql)
    }

    /// Everything known about a page, by name.
    pub fn endpoints(&self, target: &str) -> Result<Vec<EndpointRow>, String> {
        let mut statement = self
            .db
            .prepare(&format!(
                "SELECT {COLUMNS} FROM endpoints e WHERE e.target = ?1 ORDER BY e.endpoint"
            ))
            .map_err(sql)?;
        let rows = statement.query_map([target], endpoint_row).map_err(sql)?;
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
            .prepare(&format!(
                "SELECT {COLUMNS}
                 FROM pending p JOIN endpoints e ON e.target = p.target AND e.endpoint = p.endpoint
                 WHERE p.channel = ?1 ORDER BY e.first_seen, e.target, e.endpoint"
            ))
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

/// What `endpoint_row` reads.
const COLUMNS: &str = "e.target, e.endpoint, e.first_seen, e.file, e.methods, e.gone";

fn endpoint_row(row: &rusqlite::Row) -> rusqlite::Result<EndpointRow> {
    let methods: String = row.get(4)?;
    Ok(EndpointRow {
        target: row.get(0)?,
        endpoint: row.get(1)?,
        first_seen: row.get(2)?,
        file: row.get(3)?,
        methods: methods.split_whitespace().map(str::to_string).collect(),
        gone: row.get(5)?,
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

    const T: &str = "https://app.example.com/";

    fn found(list: &[&str]) -> BTreeMap<String, Found> {
        let at = Found {
            file: "f.js".into(),
            ..Found::default()
        };
        list.iter().map(|e| (e.to_string(), at.clone())).collect()
    }

    fn names(rows: &[EndpointRow]) -> Vec<&str> {
        rows.iter().map(|r| r.endpoint.as_str()).collect()
    }

    fn with_headers(name: &str, value: &str) -> Given {
        Given {
            headers: Some(vec![(name.into(), value.into())]),
            ..Given::default()
        }
    }

    #[test]
    fn endpoints_are_news_once_and_never_on_the_first_look() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("s.db")).unwrap();
        let none = Given::default();
        assert!(store.add_target(T, &none, "2026-01-01T00:00:00Z").unwrap());
        assert!(!store.add_target(T, &none, "2026-01-01T00:00:00Z").unwrap());
        let hook = store.add_channel("webhook", "https://x", "").unwrap();

        let first = store
            .record(
                T,
                &found(&["/a", "/b"]),
                "2026-01-01T01:00:00Z",
                false,
                true,
            )
            .unwrap();
        assert_eq!(first.new.len(), 2);
        store
            .checked(T, "2026-01-01T01:00:00Z", None, Some(3), true)
            .unwrap();
        assert!(store.pending(hook).unwrap().is_empty());

        let look = store
            .record(T, &found(&["/a", "/c"]), "2026-01-02T00:00:00Z", true, true)
            .unwrap();
        assert_eq!(names(&look.new), ["/c"]);
        assert_eq!(names(&look.gone), ["/b"]);
        assert_eq!(store.pending(hook).unwrap().len(), 1);
        assert_eq!(store.targets().unwrap()[0].endpoints, 2);
        // "/b" was gone but stays remembered, so it is not new.
        let look = store
            .record(T, &found(&["/b", "/c"]), "2026-01-03T00:00:00Z", true, true)
            .unwrap();
        assert!(look.new.is_empty());
        assert_eq!(
            (names(&look.back), names(&look.gone)),
            (vec!["/b"], vec!["/a"])
        );
        // Told once that it is gone.
        let look = store
            .record(T, &found(&["/b", "/c"]), "2026-01-04T00:00:00Z", true, true)
            .unwrap();
        assert!(look.gone.is_empty() && look.back.is_empty());
        let seen = store.seen(None, "2026-01-01T00:00:00Z").unwrap();
        assert_eq!(names(&seen), ["/c"], "the first look is not news");

        let pending = store.pending(hook).unwrap();
        store.mark_sent(hook, &pending).unwrap();
        assert!(store.pending(hook).unwrap().is_empty());
        let all = store.endpoints(T).unwrap();
        assert_eq!(names(&all), ["/a", "/b", "/c"]);
        assert_eq!(all[0].gone.as_deref(), Some("2026-01-03T00:00:00Z"));
        assert!(store.remove_target(T).unwrap());
        assert!(store.targets().unwrap().is_empty());
        assert!(store.endpoints(T).unwrap().is_empty());
    }

    #[test]
    fn an_incomplete_look_calls_nothing_gone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("s.db")).unwrap();
        store.add_target(T, &Given::default(), "t0").unwrap();
        store.record(T, &found(&["/a"]), "t1", true, true).unwrap();
        let look = store.record(T, &found(&[]), "t2", true, false).unwrap();
        assert!(look.gone.is_empty());
        assert!(store.endpoints(T).unwrap()[0].gone.is_none());
    }

    #[test]
    fn a_damaged_header_list_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("s.db")).unwrap();
        store.add_target(T, &Given::default(), "now").unwrap();
        store
            .db
            .execute("UPDATE targets SET headers = 'not json'", [])
            .unwrap();
        assert!(store.targets().is_err());
    }

    #[test]
    fn settings_are_kept_and_replaced_only_when_given() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("s.db")).unwrap();
        let settings = || store.targets().unwrap().remove(0).settings;
        store
            .add_target(T, &with_headers("X-Bug-Bounty", "me"), "now")
            .unwrap();
        assert_eq!(settings().headers, [("X-Bug-Bounty".into(), "me".into())]);
        store
            .add_target(T, &with_headers("Cookie", "s=1"), "now")
            .unwrap();
        let more = Given {
            third_party: true,
            max_scripts: Some(5),
            ..Given::default()
        };
        store.add_target(T, &more, "now").unwrap();
        store.add_target(T, &Given::default(), "now").unwrap();
        let settings = settings();
        assert_eq!(settings.headers, [("Cookie".into(), "s=1".into())]);
        assert!(settings.third_party);
        assert_eq!(settings.max_scripts, 5);
    }

    #[test]
    fn a_file_of_version_0_2_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.db");
        // What 0.2.0 wrote, letter for letter.
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "CREATE TABLE targets (url TEXT PRIMARY KEY, added TEXT NOT NULL, baseline TEXT,
                last_check TEXT, last_problem TEXT, scripts INTEGER NOT NULL DEFAULT 0,
                headers TEXT NOT NULL DEFAULT '[]');
             CREATE TABLE endpoints (target TEXT NOT NULL REFERENCES targets(url) ON DELETE CASCADE,
                endpoint TEXT NOT NULL, first_seen TEXT NOT NULL, file TEXT NOT NULL,
                news INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (target, endpoint));
             CREATE TABLE channels (id INTEGER PRIMARY KEY, kind TEXT NOT NULL,
                target TEXT NOT NULL, extra TEXT NOT NULL DEFAULT '');
             CREATE TABLE pending (channel INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
                target TEXT NOT NULL, endpoint TEXT NOT NULL, PRIMARY KEY (channel, target, endpoint),
                FOREIGN KEY (target, endpoint) REFERENCES endpoints(target, endpoint) ON DELETE CASCADE);
             INSERT INTO targets VALUES ('https://app.example.com/', 't0', 't1', 't1', NULL, 2,
                '[[\"X-A\",\"b\"]]');
             INSERT INTO endpoints VALUES ('https://app.example.com/', '/api/users/', 't1', 'f.js', 0);
             INSERT INTO endpoints VALUES ('https://app.example.com/', '/api/old', 't1', 'f.js', 1);
             INSERT INTO channels VALUES (1, 'webhook', 'https://x', '');
             INSERT INTO pending VALUES (1, 'https://app.example.com/', '/api/old');
             PRAGMA user_version = 1;",
        )
        .unwrap();
        drop(old);
        for _ in 0..2 {
            let store = Store::open(&path).unwrap();
            let row = store.targets().unwrap().remove(0);
            assert_eq!(row.settings.headers, [("X-A".into(), "b".into())]);
            assert_eq!((row.settings.max_scripts, row.endpoints), (1000, 2));
            assert!(!row.same_reader);
            assert_eq!(names(&store.pending(1).unwrap()), ["/api/old"]);
        }
        let mut store = Store::open(&path).unwrap();
        let now = found(&["/api/users/{}"]);
        let look = store.record(T, &now, "t2", false, true).unwrap();
        store.forget_renamed(T, &look.gone, &now).unwrap();
        assert_eq!(
            names(&store.endpoints(T).unwrap()),
            ["/api/old", "/api/users/{}"]
        );
    }

    #[test]
    fn a_file_of_a_newer_jsdelta_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA user_version = 3;")
            .unwrap();
        assert!(Store::open(&path).err().unwrap().contains("newer jsdelta"));
    }
}
