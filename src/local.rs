//! Reading a build on this computer instead of a page: a folder, one script,
//! or what `jsdelta scan --json` wrote earlier.

use crate::crawl::{Crawl, Found};
use crate::extract;
use crate::html;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use url::Url;

const SCRIPTS: &[&str] = &["js", "mjs", "cjs"];
const PAGES: &[&str] = &["html", "htm"];

fn extension(path: &Path) -> String {
    path.extension()
        .map_or(String::new(), |e| e.to_string_lossy().to_ascii_lowercase())
}

/// Reads every script and page at `path`. A file that cannot be read makes
/// the look incomplete, as a script does that a server does not send.
pub fn read(path: &Path) -> Result<Crawl, String> {
    let shown = |p: &Path| p.display().to_string().replace('\\', "/");
    let mut crawl = Crawl::default();
    if path.is_file() && extension(path) == "json" {
        return saved(path);
    }
    let mut files = Vec::new();
    if path.is_dir() {
        list(path, &mut files, &mut crawl.missed);
        files.sort();
    } else {
        files.push(path.to_path_buf());
    }
    for file in files {
        let name = shown(file.strip_prefix(path).unwrap_or(&file));
        let name = if name.is_empty() { shown(&file) } else { name };
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(why) => {
                crawl.missed.push(format!("{name}: {why}"));
                continue;
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        crawl.scripts += 1;
        if PAGES.contains(&extension(&file).as_str()) {
            let here = Url::parse("http://localhost/").expect("a valid address");
            for code in html::page(&text, &here).inline {
                crawl.add(extract::endpoints(&code), &name);
            }
        } else {
            crawl.add(extract::endpoints(&text), &name);
        }
    }
    if crawl.scripts == 0 && crawl.missed.is_empty() {
        return Err(format!("{} holds no .js or .html files", shown(path)));
    }
    Ok(crawl)
}

/// The scripts and pages below a folder. Links are not followed, so a loop
/// of folders cannot trap it, and installed packages are not the build.
fn list(folder: &Path, files: &mut Vec<PathBuf>, missed: &mut Vec<String>) {
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(why) => {
                missed.push(format!("{}: {why}", folder.display()));
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && entry.file_name() != "node_modules" {
                folders.push(path);
            } else if kind.is_file() {
                let extension = extension(&path);
                if SCRIPTS.contains(&extension.as_str()) || PAGES.contains(&extension.as_str()) {
                    files.push(path);
                }
            }
        }
    }
}

/// What `scan --json` wrote.
fn saved(path: &Path) -> Result<Crawl, String> {
    let not_ours = || format!("{} was not written by jsdelta scan --json", path.display());
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    // PowerShell's `>` may write a byte order mark first.
    let text = text.trim_start_matches('\u{feff}');
    let list: Vec<serde_json::Value> = serde_json::from_str(text).map_err(|_| not_ours())?;
    let mut crawl = Crawl::default();
    let mut files = BTreeSet::new();
    for row in list {
        let endpoint = row["endpoint"].as_str().ok_or_else(not_ours)?;
        let file = row["file"].as_str().ok_or_else(not_ours)?;
        let methods = row["methods"].as_array().into_iter().flatten();
        let methods = methods.filter_map(|m| m.as_str().map(str::to_string));
        files.insert(file.to_string());
        crawl.found.insert(
            endpoint.to_string(),
            Found {
                file: file.to_string(),
                methods: methods.collect(),
            },
        );
    }
    crawl.scripts = files.len();
    Ok(crawl)
}

/// The endpoints in `after` that `before` does not have.
pub fn added(before: &Crawl, after: &Crawl) -> Vec<(String, Found)> {
    after
        .found
        .iter()
        .filter(|(endpoint, _)| !before.found.contains_key(*endpoint))
        .map(|(endpoint, found)| (endpoint.clone(), found.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_read_without_its_packages() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        assert!(read(dir.path()).unwrap_err().contains("no .js"));
        write("assets/a.js", r#"x.post("/api/a")"#);
        write(
            "index.html",
            r#"<a href="/api/link"><script>y("/api/b")</script>"#,
        );
        write("node_modules/p/i.js", r#"y("/api/no")"#);
        write("notes.txt", r#"y("/api/no")"#);
        let crawl = read(dir.path()).unwrap();
        let found: Vec<&str> = crawl.found.keys().map(String::as_str).collect();
        assert_eq!(found, ["/api/a", "/api/b"]);
        assert_eq!(crawl.found["/api/a"].file, "assets/a.js");
        assert_eq!(crawl.scripts, 2);
        let one = read(&dir.path().join("assets/a.js")).unwrap();
        assert_eq!(one.found.len(), 1);
        let new = added(&one, &crawl);
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].0, "/api/b");
    }

    #[test]
    fn a_saved_scan_is_read_and_other_json_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("before.json");
        std::fs::write(
            &path,
            "\u{feff}[{\"endpoint\":\"/api/a\",\"file\":\"a.js\",\"methods\":[\"PUT\"]}]",
        )
        .unwrap();
        let crawl = read(&path).unwrap();
        assert!(crawl.found["/api/a"].methods.contains("PUT"));
        std::fs::write(&path, r#"[{"name":"x"}]"#).unwrap();
        assert!(read(&path).unwrap_err().contains("scan --json"));
    }
}
