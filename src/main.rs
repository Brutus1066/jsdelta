use clap::{Args, Parser, Subcommand};
use jsdelta::check::{self, Outcome, State};
use jsdelta::crawl::{self, Settings};
use jsdelta::http::{self, Https};
use jsdelta::notify::{self, Delivery, Kind};
use jsdelta::report;
use jsdelta::store::{Store, TargetRow};
use kindware_core::{alert, exit};
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
use url::Url;

/// Watch a website's JavaScript and get told once about each new API
/// endpoint, even when its bundles are renamed on every deploy.
#[derive(Parser)]
#[command(
    version,
    after_help = "Examples:
  jsdelta scan https://app.example.com
  jsdelta add https://app.example.com
  jsdelta add https://app.example.com --header \"X-Bug-Bounty: yourname\"
  jsdelta notify add discord -        (then paste the address)
  jsdelta run
  jsdelta watch --every 6h
  jsdelta seen --since 7d

Exit codes: 0 nothing new, 3 new endpoints, 2 a page or script could not be
read or an alert was not delivered."
)]
struct Cli {
    /// The file jsdelta keeps everything in [env: JSDELTA_DB]
    #[arg(long, global = true, value_name = "FILE")]
    db: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Watch pages; takes a first look now, so that only later endpoints are news
    Add {
        #[arg(required = true, value_parser = target)]
        pages: Vec<Url>,
        #[command(flatten)]
        options: Options,
    },
    /// Stop watching pages and forget their endpoints
    Remove {
        #[arg(required = true, value_parser = target)]
        pages: Vec<Url>,
    },
    /// The watched pages, and how their last look went
    List {
        #[arg(long)]
        json: bool,
    },
    /// Look at every watched page once, show what is new and send alerts
    Run {
        #[arg(long)]
        third_party: bool,
        #[arg(long)]
        json: bool,
    },
    /// Run again and again, for systems without cron
    Watch {
        /// Time between runs, such as 6h or 1d; at least 1h
        #[arg(long, default_value = "6h", value_parser = every)]
        every: Duration,
        /// Also read analytics, ads and chat widget scripts
        #[arg(long)]
        third_party: bool,
    },
    /// Where alerts for new endpoints are sent
    #[command(subcommand)]
    Notify(Notify),
    /// Endpoints found since a time, newest first
    Seen {
        /// Only this page
        #[arg(value_parser = target)]
        page: Option<Url>,
        /// Such as 7d, 24h, or a day like 2026-12-01
        #[arg(long, default_value = "7d")]
        since: String,
        #[arg(long)]
        json: bool,
    },
    /// Every endpoint a page's scripts mention now, without watching it
    Scan {
        #[arg(value_parser = target)]
        page: Url,
        #[command(flatten)]
        options: Options,
        /// Show the script each endpoint was read from
        #[arg(long)]
        files: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args, Clone)]
struct Options {
    /// Sent with every request to the page's own host, such as a header
    /// a bug bounty programme asks for (may be repeated)
    #[arg(long = "header", short = 'H', value_name = "NAME: VALUE", value_parser = header)]
    headers: Vec<(String, String)>,
    /// Also read analytics, ads and chat widget scripts
    #[arg(long)]
    third_party: bool,
}

#[derive(Subcommand)]
enum Notify {
    /// Add a place; give - as a secret to type or pipe it instead
    #[command(subcommand)]
    Add(Add),
    /// The places set up, with secrets hidden
    List,
    /// Remove one by its number
    Remove { id: i64 },
    /// Send a test message to every place
    Test,
}

#[derive(Subcommand)]
enum Add {
    /// A Discord channel webhook address
    Discord { address: String },
    /// A Slack incoming webhook address
    Slack { address: String },
    /// A Telegram bot token and a chat id
    Telegram {
        token: String,
        #[arg(allow_hyphen_values = true)]
        chat: String,
    },
    /// An ntfy topic
    Ntfy {
        topic: String,
        #[arg(long, default_value = "https://ntfy.sh")]
        server: String,
    },
    /// Any address; gets a JSON body with the text and the endpoints
    Webhook { address: String },
}

/// A page to watch. `example.com` means `https://example.com/`.
fn target(text: &str) -> Result<Url, String> {
    let text = text.trim();
    let full = if text.contains("://") {
        text.to_string()
    } else {
        format!("https://{text}")
    };
    let mut url = Url::parse(&full).map_err(|e| format!("not a web address: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("give a web page, such as https://app.example.com".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("put a login in --header, not in the address".into());
    }
    url.set_fragment(None);
    Ok(url)
}

fn header(text: &str) -> Result<(String, String), String> {
    let (name, value) = text
        .split_once(':')
        .ok_or("write a header as \"Name: value\"")?;
    let name = name.trim();
    let value = value.trim();
    let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    if name.is_empty() || !name.chars().all(token) {
        return Err(format!("\"{name}\" is not a header name"));
    }
    if value.chars().any(|c| c.is_control()) {
        return Err("a header value cannot hold line breaks".into());
    }
    Ok((name.to_string(), value.to_string()))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok((text, code)) => {
            let mut out = anstream::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            code
        }
        Err(text) => {
            let _ = writeln!(anstream::stderr(), "error: {}", report::clean(&text));
            exit::could_not_run()
        }
    }
}

/// Output, and the exit code: something could not be read or delivered (2),
/// else something new (3), else nothing (0).
fn judged(text: String, outcomes: &[Outcome], sent: &[Delivery]) -> (String, ExitCode) {
    let unchecked = outcomes
        .iter()
        .any(|o| o.state != State::Checked || o.waiting)
        || sent.iter().any(|d| d.problem.is_some());
    let changed = outcomes.iter().any(|o| !o.new.is_empty());
    (text, exit::summary(false, unchecked, changed))
}

fn done(text: String) -> Result<(String, ExitCode), String> {
    Ok((text, ExitCode::SUCCESS))
}

fn run(cli: Cli) -> Result<(String, ExitCode), String> {
    let open = || {
        let path = match &cli.db {
            Some(path) => path.clone(),
            None => Store::default_path()?,
        };
        Store::open(&path)
    };
    match cli.command {
        Command::Add { pages, options } => {
            let mut store = open()?;
            let _lock = store.lock()?;
            let mut out = String::new();
            for page in &pages {
                if !store.add_target(page.as_str(), &options.headers, &now())? {
                    out.push_str(&format!("{page} is already watched.\n"));
                }
            }
            let wanted: Vec<String> = pages.iter().map(Url::to_string).collect();
            let rows: Vec<TargetRow> = store
                .targets()?
                .into_iter()
                .filter(|r| wanted.contains(&r.url) && r.baseline.is_none())
                .collect();
            if !rows.is_empty() {
                progress(&format!(
                    "Taking a first look at {}...",
                    plural(rows.len(), "page")
                ));
                let outcomes = look(&mut store, &rows, options.third_party)?;
                out.push_str(&report::run_text(&outcomes));
                return Ok(judged(out, &outcomes, &[]));
            }
            done(out)
        }
        Command::Remove { pages } => {
            let store = open()?;
            let _lock = store.lock()?;
            let mut out = String::new();
            for page in &pages {
                let text = if store.remove_target(page.as_str())? {
                    "no longer watched"
                } else {
                    "was not watched"
                };
                out.push_str(&format!("{page} {text}.\n"));
            }
            done(out)
        }
        Command::List { json } => {
            let rows = open()?.targets()?;
            done(if json {
                report::targets_json(&rows)
            } else {
                report::targets_text(&rows)
            })
        }
        Command::Run { third_party, json } => run_once(&mut open()?, third_party, json),
        Command::Watch { every, third_party } => loop {
            // Opened each round, so other commands work in between.
            let round = open().and_then(|mut store| run_once(&mut store, third_party, false));
            let mut out = anstream::stdout().lock();
            let _ = match round {
                Ok((text, _)) => write!(out, "--- {}\n{text}", now()),
                Err(why) => writeln!(out, "--- {}\nerror: {}", now(), report::clean(&why)),
            };
            let _ = out.flush();
            drop(out);
            std::thread::sleep(every);
        },
        Command::Notify(command) => notify_command(&open()?, command),
        Command::Seen { page, since, json } => {
            let since = since_time(&since)?;
            let page = page.map(|p| p.to_string());
            let rows = open()?.seen(page.as_deref(), &since)?;
            done(if json {
                report::seen_json(&rows)
            } else {
                report::seen_text(&rows)
            })
        }
        Command::Scan {
            page,
            options,
            files,
            json,
        } => scan(&page, &options, files, json),
    }
}

fn settings(headers: &[(String, String)], third_party: bool) -> Settings {
    Settings {
        headers: headers.to_vec(),
        third_party,
    }
}

/// A client for one watched page: it may reach a private network only when
/// that page is there itself.
fn client(page: &Url) -> Https {
    Https::for_pages(Duration::from_secs(60), http::is_private_target(page))
}

fn look(store: &mut Store, rows: &[TargetRow], third_party: bool) -> Result<Vec<Outcome>, String> {
    let mut outcomes = Vec::new();
    for row in rows {
        let url = Url::parse(&row.url).map_err(|e| e.to_string())?;
        let result = crawl::crawl(&client(&url), &url, &settings(&row.headers, third_party));
        outcomes.push(check::apply(store, row, result, &now())?);
    }
    Ok(outcomes)
}

fn run_once(
    store: &mut Store,
    third_party: bool,
    json: bool,
) -> Result<(String, ExitCode), String> {
    let _lock = store.lock()?;
    let rows = store.targets()?;
    if !rows.is_empty() {
        progress(&format!("Looking at {}...", plural(rows.len(), "page")));
    }
    let outcomes = look(store, &rows, third_party)?;
    let web = Https::for_alerts(Duration::from_secs(30));
    let sent = notify::send_pending(store, &web)?;
    let text = if json {
        report::run_json(&outcomes, &sent, &now())
    } else {
        report::run_text(&outcomes) + &report::deliveries_text(&sent)
    };
    Ok(judged(text, &outcomes, &sent))
}

fn scan(
    page: &Url,
    options: &Options,
    files: bool,
    json: bool,
) -> Result<(String, ExitCode), String> {
    progress(&format!("Reading {page} and its scripts..."));
    let settings = settings(&options.headers, options.third_party);
    let crawl = crawl::crawl(&client(page), page, &settings)?;
    // Said even when the output goes to a file: the list is not complete.
    for missed in &crawl.missed {
        note(&format!("could not read {missed}"));
    }
    let code = if crawl.complete() {
        ExitCode::SUCCESS
    } else {
        exit::could_not_run()
    };
    if json {
        let list: Vec<serde_json::Value> = crawl
            .found
            .iter()
            .map(|(endpoint, file)| {
                serde_json::json!({
                    "endpoint": endpoint,
                    "file": file,
                    "interesting": jsdelta::extract::is_interesting(endpoint),
                })
            })
            .collect();
        return Ok((format!("{:#}\n", serde_json::Value::Array(list)), code));
    }
    let mut out = String::new();
    let mut rows: Vec<(&String, &String)> = crawl.found.iter().collect();
    rows.sort_by_key(|(e, _)| (!jsdelta::extract::is_interesting(e), (*e).clone()));
    let target = page.to_string();
    for (endpoint, file) in rows {
        let file = files.then_some((file.as_str(), target.as_str()));
        report::endpoint_line(&mut out, endpoint, file);
    }
    progress(&format!(
        "{} in {}",
        plural(crawl.found.len(), "endpoint"),
        plural(crawl.scripts, "script")
    ));
    if crawl.capped {
        note(&format!(
            "only the first {} scripts were read",
            crawl::MAX_FILES
        ));
    }
    Ok((out, code))
}

fn notify_command(store: &Store, command: Notify) -> Result<(String, ExitCode), String> {
    match command {
        Notify::Add(add) => {
            let (kind, first, second) = match add {
                Add::Discord { address } => (Kind::Discord, secret(address)?, String::new()),
                Add::Slack { address } => (Kind::Slack, secret(address)?, String::new()),
                Add::Webhook { address } => (Kind::Webhook, secret(address)?, String::new()),
                Add::Telegram { token, chat } => (Kind::Telegram, secret(token)?, chat),
                Add::Ntfy { topic, server } => (Kind::Ntfy, secret(topic)?, server),
            };
            let (target, extra) = notify::validate(kind, &first, &second)?;
            let id = store.add_channel(kind.id(), &target, &extra)?;
            done(format!(
                "Added {} #{id}. Endpoints found from now on are sent there. Try it: jsdelta notify test\n",
                kind.id()
            ))
        }
        Notify::List => done(report::channels_text(&store.channels()?)),
        Notify::Remove { id } => done(if store.remove_channel(id)? {
            format!("Removed #{id}.\n")
        } else {
            format!("There is no #{id}.\n")
        }),
        Notify::Test => {
            let channels = store.channels()?;
            if channels.is_empty() {
                return done(report::channels_text(&channels));
            }
            let web = Https::for_alerts(Duration::from_secs(30));
            let mut out = String::new();
            let mut failed = Vec::new();
            for c in &channels {
                match notify::send_test(&web, c) {
                    Ok(()) => out.push_str(&format!("{} #{}: sent\n", c.kind, c.id)),
                    Err(why) => failed.push(format!("{} #{}: {why}", c.kind, c.id)),
                }
            }
            if failed.is_empty() {
                done(out)
            } else {
                Err(failed.join("; "))
            }
        }
    }
}

/// `-` reads the value from standard input, which keeps it out of the shell
/// history.
fn secret(value: String) -> Result<String, String> {
    alert::secret(value)
}

fn every(text: &str) -> Result<Duration, String> {
    parse_hours(text.trim())
        .map(|hours| Duration::from_secs(hours.unsigned_abs() * 3600))
        .ok_or_else(|| "give a time of at least 1h, such as 6h or 1d".into())
}

fn now() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// `7d`, `24h` or `2026-12-01`, as the RFC 3339 time it starts at.
fn since_time(text: &str) -> Result<String, String> {
    let text = text.trim();
    if let Ok(day) = text.parse::<jiff::civil::Date>() {
        return Ok(format!("{day}T00:00:00Z"));
    }
    let hours = parse_hours(text)
        .ok_or_else(|| format!("{text} is not a time; give such as 7d, 24h or 2026-12-01"))?;
    let then = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(hours);
    Ok(then.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
}

fn parse_hours(text: &str) -> Option<i64> {
    let (number, unit) = text.split_at(text.len().checked_sub(1)?);
    let number: i64 = number.parse().ok().filter(|n| (1..=36500).contains(n))?;
    match unit {
        "h" => Some(number),
        "d" => Some(number * 24),
        "w" => Some(number * 24 * 7),
        _ => None,
    }
}

fn plural(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

/// Progress goes to the terminal only, never into output meant for scripts.
fn progress(text: &str) {
    if std::io::stderr().is_terminal() {
        eprintln!("{}", report::clean(text));
    }
}

/// Something the reader must know, such as a script that could not be read:
/// always on standard error, so a cron mail or a log keeps it too.
fn note(text: &str) {
    eprintln!("note: {}", report::clean(text));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_and_headers_people_type() {
        assert_eq!(
            target("app.example.com").unwrap().as_str(),
            "https://app.example.com/"
        );
        assert_eq!(
            target("http://x.example/a#top").unwrap().as_str(),
            "http://x.example/a"
        );
        assert!(target("ftp://x.example/").is_err());
        assert!(target("https://me:pw@x.example/").is_err());
        assert_eq!(
            header("X-Bug-Bounty:  me ").unwrap(),
            ("X-Bug-Bounty".into(), "me".into())
        );
        assert!(header("Bad Name: x").is_err());
        assert!(header("X: a\r\nHost: evil").is_err());
        assert!(header("novalue").is_err());
        assert_eq!(parse_hours("7d"), Some(168));
        assert_eq!(parse_hours("0d"), None);
        assert_eq!(since_time("2026-12-01").unwrap(), "2026-12-01T00:00:00Z");
    }
}
