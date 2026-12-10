//! What is printed, as text for people or JSON for scripts.

use crate::check::{Outcome, State};
use crate::crawl::short;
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

/// One endpoint: `!` marks the ones worth reading first.
pub fn endpoint_line(out: &mut String, endpoint: &str, file: Option<(&str, &str)>) {
    let mark = if is_interesting(endpoint) {
        let s = style(AnsiColor::Yellow);
        format!("{s}!{s:#}")
    } else {
        " ".into()
    };
    let _ = write!(out, "  {mark} {}", clean(endpoint));
    if let Some((file, target)) = file {
        let dim = Style::new().fg_color(Some(AnsiColor::BrightBlack.into()));
        let file = Url::parse(target).map_or(file.to_string(), |t| short(file, &t));
        let _ = write!(out, "  {dim}in {}{dim:#}", clean(&file));
    }
    out.push('\n');
}

pub fn run_text(outcomes: &[Outcome]) -> String {
    let mut out = String::new();
    for o in outcomes {
        let target = clean(&o.target);
        let scripts = plural(o.scripts, "script");
        match o.state {
            State::NotChecked => {
                let s = style(AnsiColor::Yellow);
                let why = clean(o.problem.as_deref().unwrap_or("it failed"));
                let _ = writeln!(out, "{target}  {s}NOT CHECKED{s:#}: {why}");
                continue;
            }
            _ if o.first_look.is_some() => {
                let count = plural(o.first_look.unwrap_or(0) as usize, "endpoint");
                let _ = writeln!(
                    out,
                    "{target}  first look: {count} in {scripts}. News starts from now."
                );
            }
            _ if o.waiting => {
                let _ = writeln!(
                    out,
                    "{target}  first look not finished; the next run tries again ({scripts} read)"
                );
            }
            _ if o.new.is_empty() => {
                let _ = writeln!(out, "{target}  nothing new ({scripts})");
            }
            _ => {
                let g = style(AnsiColor::Green);
                let count = plural(o.new.len(), "new endpoint");
                let _ = writeln!(out, "{target}  {g}{count}{g:#} ({scripts})");
                let mut rows: Vec<&EndpointRow> = o.new.iter().collect();
                rows.sort_by_key(|r| (!is_interesting(&r.endpoint), r.endpoint.clone()));
                for row in rows {
                    endpoint_line(&mut out, &row.endpoint, Some((&row.file, &o.target)));
                }
            }
        }
        if o.state == State::Partial
            && let Some(why) = &o.problem
        {
            let s = style(AnsiColor::Yellow);
            let _ = writeln!(out, "  {s}incomplete{s:#}: {}", clean(why));
        }
        if o.capped {
            let _ = writeln!(
                out,
                "  only the first {} scripts were read",
                crate::crawl::MAX_FILES
            );
        }
    }
    if outcomes.is_empty() {
        out.push_str("No pages are watched. Add one: jsdelta add https://app.example.com\n");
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
                "file": r.file,
                "first_seen": r.first_seen,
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
            json!({
                "target": o.target,
                "state": state,
                "problem": o.problem,
                "scripts": o.scripts,
                "first_look": o.first_look,
                "waiting_for_first_look": o.waiting,
                "new": rows_json(&o.new),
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
        return "No pages are watched. Add one: jsdelta add https://app.example.com\n".into();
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
        if !row.headers.is_empty() {
            let names: Vec<String> = row.headers.iter().map(|(n, _)| clean(n)).collect();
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
            let names: Vec<&str> = r.headers.iter().map(|(n, _)| n.as_str()).collect();
            json!({
                "target": r.url,
                "added": r.added,
                "first_look": r.baseline,
                "last_check": r.last_check,
                "last_problem": r.last_problem,
                "scripts": r.scripts,
                "endpoints": r.endpoints,
                "headers": names,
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
        endpoint_line(&mut out, &row.endpoint, Some((&row.file, &row.target)));
    }
    out
}

pub fn seen_json(rows: &[EndpointRow]) -> String {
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
    let is_hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{061c}' | '\u{feff}')
    };
    text.chars()
        .map(|c| if is_hidden(c) { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_from_outside_cannot_steer_the_terminal() {
        assert_eq!(clean("a\x1b[31m\u{202e}b"), "a [31m b");
    }
}
