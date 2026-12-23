//! What is printed, as text for people or JSON for scripts.

use crate::check::{Look, Outcome, State};
use crate::crawl::{Crawl, Found, short};
use crate::extract::is_interesting;
use crate::notify::{self, Delivery};
use crate::store::{Channel, EndpointRow, TargetRow};
use anstyle::{AnsiColor, Style};
use serde_json::{Value, json};
use std::fmt::Write;
use url::Url;

fn style(colour: AnsiColor) -> Style {
    Style::new().fg_color(Some(colour.into())).bold()
}

fn plural(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn dim() -> Style {
    Style::new().fg_color(Some(AnsiColor::BrightBlack.into()))
}

/// One endpoint, how it is called and where it was read. `mark` says what
/// is with it; a space lets `!` mark the ones worth reading first.
fn line(out: &mut String, mark: char, row: &EndpointRow, file: Option<&str>) {
    let (mark, colour) = match mark {
        ' ' if is_interesting(&row.endpoint) => ('!', AnsiColor::Yellow),
        '-' => ('-', AnsiColor::Red),
        '+' => ('+', AnsiColor::Green),
        other => (other, AnsiColor::Cyan),
    };
    let s = style(colour);
    let _ = write!(out, "  {s}{mark}{s:#} {}", clean(&row.endpoint));
    if !row.methods.is_empty() {
        let c = Style::new().fg_color(Some(AnsiColor::Cyan.into()));
        let _ = write!(out, "  {c}{}{c:#}", clean(&row.methods.join(" ")));
    }
    if let Some(file) = file {
        let dim = dim();
        let _ = write!(out, "  {dim}in {}{dim:#}", clean(file));
    }
    out.push('\n');
}

/// The file an endpoint was read from, as short as the page allows.
fn file_of(row: &EndpointRow) -> String {
    Url::parse(&row.target).map_or(row.file.clone(), |t| short(&row.file, &t))
}

/// The ones worth reading first come first.
fn sorted(rows: &[EndpointRow]) -> Vec<&EndpointRow> {
    let mut rows: Vec<&EndpointRow> = rows.iter().collect();
    rows.sort_by_key(|r| (!is_interesting(&r.endpoint), r.endpoint.clone()));
    rows
}

/// More than this many gone endpoints are counted, not listed.
const GONE_LISTED: usize = 20;

pub fn run_text(outcomes: &[Outcome]) -> String {
    let mut out = String::new();
    for o in outcomes {
        let target = clean(&o.target);
        let scripts = plural(o.scripts, "script");
        let (new, gone, back) = (&o.changes.new, &o.changes.gone, &o.changes.back);
        if o.state == State::NotChecked {
            let s = style(AnsiColor::Yellow);
            let why = clean(o.problem.as_deref().unwrap_or("it failed"));
            let _ = writeln!(out, "{target}  {s}NOT CHECKED{s:#}: {why}");
            continue;
        }
        match o.look {
            Look::First(count) => {
                let count = plural(count as usize, "endpoint");
                let _ = writeln!(
                    out,
                    "{target}  first look: {count} in {scripts}. News starts from now."
                );
            }
            Look::Waiting => {
                let _ = writeln!(
                    out,
                    "{target}  not read completely yet, so nothing counts as news; \
                     the next run tries again ({scripts} read)"
                );
            }
            Look::Relearned if new.is_empty() => {
                let _ = writeln!(out, "{target}  nothing new ({scripts})");
            }
            Look::Relearned => {
                let count = plural(new.len(), "endpoint");
                let _ = writeln!(
                    out,
                    "{target}  {count} not known before, because jsdelta now reads more. \
                     They may be old, so no alert is sent. News starts from now ({scripts})."
                );
            }
            Look::Normal => {
                let mut said = if new.is_empty() {
                    "nothing new".to_string()
                } else {
                    let g = style(AnsiColor::Green);
                    format!("{g}{}{g:#}", plural(new.len(), "new endpoint"))
                };
                for (rows, word) in [(gone, "gone"), (back, "back")] {
                    if !rows.is_empty() {
                        let _ = write!(said, ", {} {word}", rows.len());
                    }
                }
                let _ = writeln!(out, "{target}  {said} ({scripts})");
            }
        }
        for row in sorted(new) {
            line(&mut out, ' ', row, Some(&file_of(row)));
        }
        for row in back {
            line(&mut out, '~', row, Some(&file_of(row)));
        }
        for row in gone.iter().take(GONE_LISTED) {
            line(&mut out, '-', row, None);
        }
        if gone.len() > GONE_LISTED {
            let more = gone.len() - GONE_LISTED;
            let _ = writeln!(out, "  and {more} more gone: jsdelta show {target} --gone");
        }
        if let Some(why) = &o.problem {
            let s = style(AnsiColor::Yellow);
            let _ = writeln!(out, "  {s}incomplete{s:#}: {}", clean(why));
        }
    }
    if outcomes.is_empty() {
        out.push_str(NOTHING_WATCHED);
    }
    out
}

/// kindware looks for the start of this line.
const NOTHING_WATCHED: &str =
    "No pages are watched. Add one: jsdelta add https://app.example.com\n";

/// What is in the scripts now, without a page's history.
fn rows_of(crawl: &Crawl, target: &str) -> Vec<EndpointRow> {
    crawl
        .found
        .iter()
        .map(|(endpoint, found)| found_row(endpoint, found, target))
        .collect()
}

fn found_row(endpoint: &str, found: &Found, target: &str) -> EndpointRow {
    EndpointRow {
        target: target.into(),
        endpoint: endpoint.into(),
        file: found.file.clone(),
        methods: found.methods.iter().cloned().collect(),
        ..EndpointRow::default()
    }
}

pub fn scan_text(crawl: &Crawl, target: &str, files: bool) -> String {
    let mut out = String::new();
    for row in sorted(&rows_of(crawl, target)) {
        let file = files.then(|| file_of(row));
        line(&mut out, ' ', row, file.as_deref());
    }
    out
}

/// Only the endpoints, one on each line, for other programs.
pub fn scan_plain(crawl: &Crawl) -> String {
    let lines = crawl.found.keys().map(|e| clean(e) + "\n");
    lines.collect()
}

pub fn scan_json(crawl: &Crawl) -> String {
    let list: Vec<Value> = crawl
        .found
        .iter()
        .map(|(endpoint, found)| {
            json!({
                "endpoint": endpoint,
                "methods": found.methods,
                "file": found.file,
                "interesting": is_interesting(endpoint),
            })
        })
        .collect();
    format!("{:#}\n", Value::Array(list))
}

type Rows = [(String, Found)];

pub fn diff_text(new: &Rows, gone: &Rows) -> String {
    if new.is_empty() && gone.is_empty() {
        return "Both mention the same endpoints.\n".into();
    }
    let mut out = format!(
        "{}, {} gone\n",
        plural(new.len(), "new endpoint"),
        gone.len()
    );
    for (mark, rows) in [('+', new), ('-', gone)] {
        let rows: Vec<EndpointRow> = rows.iter().map(|(e, f)| found_row(e, f, "")).collect();
        for row in sorted(&rows) {
            line(&mut out, mark, row, Some(&row.file));
        }
    }
    out
}

pub fn diff_json(new: &Rows, gone: &Rows) -> String {
    let list = |rows: &Rows| -> Vec<Value> {
        rows.iter()
            .map(|(endpoint, found)| {
                json!({
                    "endpoint": endpoint,
                    "methods": found.methods,
                    "file": found.file,
                    "interesting": is_interesting(endpoint),
                })
            })
            .collect()
    };
    format!("{:#}\n", json!({ "new": list(new), "gone": list(gone) }))
}

/// Everything known about one page.
pub fn show_text(rows: &[EndpointRow]) -> String {
    if rows.is_empty() {
        return "Nothing to show.\n".into();
    }
    let mut out = String::new();
    let dim = dim();
    for row in sorted(rows) {
        line(
            &mut out,
            if row.gone.is_some() { '-' } else { ' ' },
            row,
            None,
        );
        out.pop();
        let first = short_time(&row.first_seen);
        let _ = write!(out, "  {dim}first seen {first}");
        if let Some(gone) = &row.gone {
            let _ = write!(out, ", gone {}", short_time(gone));
        }
        let _ = writeln!(out, "{dim:#}");
    }
    out
}

pub fn deliveries_text(deliveries: &[Delivery]) -> String {
    let mut out = String::new();
    for d in deliveries {
        if d.sent > 0 {
            let _ = writeln!(
                out,
                "Sent {} to {} #{}.",
                plural(d.sent, "endpoint"),
                d.kind,
                d.id
            );
        }
        if let Some(why) = &d.problem {
            let s = style(AnsiColor::Yellow);
            let _ = writeln!(
                out,
                "{s}{} #{} not delivered{s:#}: {}. {} waiting for the next run.",
                d.kind,
                d.id,
                clean(why),
                d.left
            );
        }
    }
    out
}

fn rows_json(rows: &[EndpointRow]) -> Vec<Value> {
    rows.iter()
        .map(|r| {
            json!({
                "target": r.target,
                "endpoint": r.endpoint,
                "methods": r.methods,
                "file": r.file,
                "first_seen": r.first_seen,
                "gone": r.gone,
                "interesting": is_interesting(&r.endpoint),
            })
        })
        .collect()
}

pub fn run_json(outcomes: &[Outcome], sent: &[Delivery], now: &str) -> String {
    let targets: Vec<Value> = outcomes
        .iter()
        .map(|o| {
            let state = match o.state {
                State::Checked => "checked",
                State::Partial => "partial",
                State::NotChecked => "not_checked",
            };
            let first_look = match o.look {
                Look::First(count) => Some(count),
                _ => None,
            };
            let (new, learned) = match o.look {
                Look::Relearned => (&[][..], &o.changes.new[..]),
                _ => (&o.changes.new[..], &[][..]),
            };
            json!({
                "target": o.target,
                "state": state,
                "problem": o.problem,
                "scripts": o.scripts,
                "first_look": first_look,
                "waiting_for_first_look": o.look == Look::Waiting,
                "new": rows_json(new),
                "learned": rows_json(learned),
                "gone": rows_json(&o.changes.gone),
                "back": rows_json(&o.changes.back),
            })
        })
        .collect();
    let alerts: Vec<Value> = sent
        .iter()
        .map(|d| json!({ "channel": d.id, "kind": d.kind, "sent": d.sent, "left": d.left, "problem": d.problem }))
        .collect();
    format!(
        "{:#}\n",
        json!({ "time": now, "targets": targets, "alerts": alerts })
    )
}

pub fn targets_text(rows: &[TargetRow]) -> String {
    if rows.is_empty() {
        return NOTHING_WATCHED.into();
    }
    let mut out = String::new();
    for row in rows {
        let last = row
            .last_check
            .as_deref()
            .map_or("never checked".to_string(), |t| {
                format!("checked {}", short_time(t))
            });
        let _ = write!(
            out,
            "{}  {} from {}, {last}",
            clean(&row.url),
            plural(row.endpoints as usize, "endpoint"),
            plural(row.scripts as usize, "script"),
        );
        if row.settings.third_party {
            out.push_str(", third-party scripts too");
        }
        if !row.settings.headers.is_empty() {
            let names: Vec<String> = row.settings.headers.iter().map(|(n, _)| clean(n)).collect();
            let _ = write!(out, ", sends {}", names.join(", "));
        }
        out.push('\n');
        if let Some(problem) = &row.last_problem {
            let s = style(AnsiColor::Yellow);
            let _ = writeln!(out, "  {s}last problem{s:#}: {}", clean(problem));
        }
        if row.baseline.is_none() {
            out.push_str("  the first look is not finished yet\n");
        }
    }
    out
}

pub fn targets_json(rows: &[TargetRow]) -> String {
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            let names: Vec<&str> = r.settings.headers.iter().map(|(n, _)| n.as_str()).collect();
            json!({
                "target": r.url,
                "added": r.added,
                "first_look": r.baseline,
                "last_check": r.last_check,
                "last_problem": r.last_problem,
                "scripts": r.scripts,
                "endpoints": r.endpoints,
                "headers": names,
                "third_party": r.settings.third_party,
                "max_scripts": r.settings.max_scripts,
            })
        })
        .collect();
    format!("{:#}\n", Value::Array(list))
}

pub fn seen_text(rows: &[EndpointRow]) -> String {
    if rows.is_empty() {
        return "Nothing new in that time.\n".into();
    }
    let mut out = String::new();
    let mut last: Option<(String, String)> = None;
    for row in rows {
        let key = (row.target.clone(), short_time(&row.first_seen));
        if last.as_ref() != Some(&key) {
            let _ = writeln!(out, "{}  {}", clean(&key.0), key.1);
            last = Some(key);
        }
        line(&mut out, ' ', row, Some(&file_of(row)));
    }
    out
}

pub fn rows_as_json(rows: &[EndpointRow]) -> String {
    format!("{:#}\n", Value::Array(rows_json(rows)))
}

pub fn channels_text(channels: &[Channel]) -> String {
    if channels.is_empty() {
        return "No alerts are set up. Add one: jsdelta notify add discord -\n".into();
    }
    channels
        .iter()
        .map(|c| {
            let secret = clean(&notify::redact(c));
            format!("{:>3}  {:<9} {secret}\n", c.id, clean(&c.kind))
        })
        .collect()
}

fn short_time(time: &str) -> String {
    time.get(..16).unwrap_or(time).replace('T', " ")
}

/// Text from outside must not move the cursor, change colours or reverse
/// the text around it.
pub fn clean(text: &str) -> String {
    kindware_core::text::plain(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_from_outside_cannot_steer_the_terminal() {
        assert_eq!(clean("a\x1b[31m\u{202e}b"), "a [31m b");
    }
}
