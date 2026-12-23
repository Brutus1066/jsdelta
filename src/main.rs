use clap::{Args, Parser, Subcommand};
use jsdelta::check::{self, Look, Outcome, State};
use jsdelta::crawl::{self, Crawl, Settings};
use jsdelta::http::{self, Https};
use jsdelta::notify::{self, Delivery, Kind};
use jsdelta::store::{Given, Store, TargetRow};
use jsdelta::{demo, local, report};
use kindware_core::{alert, exit};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use url::Url;

/// Watch a website's JavaScript and get told once about each new API
/// endpoint, even when its bundles are renamed on every deploy.
#[derive(Parser)]
#[command(
    version,
    after_help = "Examples:
  jsdelta demo
  jsdelta scan https://app.example.com
  jsdelta add https://app.example.com
  jsdelta add https://app.example.com --header \"X-Bug-Bounty: yourname\"
  jsdelta notify add discord -        (then paste the address)
  jsdelta run
  jsdelta watch --every 6h
  jsdelta diff old-build new-build

Exit codes: 0 nothing new, 3 new endpoints, 2 a page or script could not be
read or an alert was not delivered."
)]
struct Cli {
    /// The file jsdelta keeps everything in [env: JSDELTA_DB]
    #[arg(long, global = true, value_name = "FILE")]
    db: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Watch pages; takes a first look now, so that only later endpoints are news
    Add {
        #[arg(required_unless_present = "from", value_parser = target)]
        pages: Vec<Url>,
        /// Also the pages in this file, one on each line; - reads them from
        /// standard input
        #[arg(long, value_name = "FILE")]
        from: Option<PathBuf>,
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
    /// Look at every watched page once, show what changed and send alerts
    Run {
        /// Only these watched pages
        #[arg(value_parser = target)]
        pages: Vec<Url>,
        #[arg(long)]
        json: bool,
    },
    /// Run again and again, for systems without cron
    Watch {
        /// Time between runs, such as 6h or 1d; at least 1h
        #[arg(long, default_value = "6h", value_parser = every)]
        every: Duration,
    },
    /// Where alerts for new endpoints are sent
    #[command(subcommand)]
    Notify(Notify),
    /// New endpoints since a time, newest first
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
    /// Everything known about a watched page, without asking it
    Show {
        #[arg(value_parser = target)]
        page: Url,
        /// Only endpoints that are no longer in its scripts
        #[arg(long)]
        gone: bool,
        #[arg(long)]
        json: bool,
    },
    /// Every endpoint a page's scripts mention now, without watching it
    Scan {
        /// A page, or a folder or script on this computer
        #[arg(value_name = "PAGE|PATH", value_parser = source)]
        from: Source,
        #[command(flatten)]
        options: Options,
        /// Show the script each endpoint was read from
        #[arg(long)]
        files: bool,
        /// Only the endpoints, one on each line, for other programs
        #[arg(long, conflicts_with_all = ["files", "json"])]
        plain: bool,
        #[arg(long, conflicts_with = "files")]
        json: bool,
    },
    /// Compare two builds: folders, scripts, pages, or files of scan --json
    Diff {
        #[arg(value_parser = source)]
        before: Source,
        #[arg(value_parser = source)]
        after: Source,
        #[command(flatten)]
        options: Options,
        #[arg(long)]
        json: bool,
    },
    /// A made-up site before and after a deploy; needs no network
    Demo,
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
    /// Scripts asked for on one page at most [default: 1000]
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100_000))]
    max_scripts: Option<u32>,
}

impl Options {
    fn settings(&self) -> Settings {
        Settings {
            headers: self.headers.clone(),
            third_party: self.third_party,
            max_scripts: self.max_scripts.map_or(crawl::MAX_SCRIPTS, |n| n as usize),
        }
    }

    fn given(&self) -> Given {
        Given {
            headers: (!self.headers.is_empty()).then(|| self.headers.clone()),
            third_party: self.third_party,
            max_scripts: self.max_scripts.map(|n| n as usize),
        }
    }
}

/// Where scripts are read from.
#[derive(Clone, Debug)]
enum Source {
    Page(Url),
    Files(PathBuf),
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

/// A path on this computer if there is one, else a page.
fn source(text: &str) -> Result<Source, String> {
    let path = Path::new(text);
    if !text.contains("://") && path.exists() {
        return Ok(Source::Files(path.to_path_buf()));
    }
    // A mistyped path would otherwise be asked for as a host name.
    if text.contains('\\') || text.starts_with(['.', '/', '~']) {
        return Err("there is no such file or folder".into());
    }
    target(text).map(Source::Page)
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
        .any(|o| o.state != State::Checked || o.look == Look::Waiting)
        || sent.iter().any(|d| d.problem.is_some());
    let changed = outcomes.iter().any(Outcome::has_news);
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
    let Some(command) = cli.command else {
        let rows = open()?.targets()?;
        let more = if rows.is_empty() {
            "See how it works: jsdelta demo\nLook once:        jsdelta scan https://app.example.com\n"
        } else {
            "Look for news:    jsdelta run\n"
        };
        return done(format!(
            "{}\n{more}All commands:     jsdelta --help\n",
            report::targets_text(&rows)
        ));
    };
    match command {
        Command::Add {
            mut pages,
            from,
            options,
        } => {
            if let Some(from) = from {
                pages.extend(page_list(&from)?);
            }
            add(&mut open()?, &pages, &options)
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
        Command::Run { pages, json } => run_once(&mut open()?, &pages, json),
        Command::Watch { every } => loop {
            // Opened each round, so other commands work in between.
            let round = open().and_then(|mut store| run_once(&mut store, &[], false));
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
            let store = open()?;
            if let Some(page) = &page {
                watched(&store, std::slice::from_ref(page))?;
            }
            let rows = store.seen(page.as_ref().map(Url::as_str), &since)?;
            done(if json {
                report::rows_as_json(&rows)
            } else {
                report::seen_text(&rows)
            })
        }
        Command::Show { page, gone, json } => {
            let store = open()?;
            watched(&store, std::slice::from_ref(&page))?;
            let mut rows = store.endpoints(page.as_str())?;
            rows.retain(|r| !gone || r.gone.is_some());
            done(if json {
                report::rows_as_json(&rows)
            } else {
                report::show_text(&rows)
            })
        }
        Command::Scan {
            from,
            options,
            files,
            plain,
            json,
        } => {
            let crawl = read(&from, &options)?;
            let target = match &from {
                Source::Page(page) => page.as_str(),
                Source::Files(_) => "",
            };
            let text = if json {
                report::scan_json(&crawl)
            } else if plain {
                report::scan_plain(&crawl)
            } else {
                report::scan_text(&crawl, target, files)
            };
            progress(&format!(
                "{} in {}",
                plural(crawl.found.len(), "endpoint"),
                plural(crawl.scripts, "script")
            ));
            Ok((text, exit::summary(false, !crawl.complete(), false)))
        }
        Command::Diff {
            before,
            after,
            options,
            json,
        } => {
            let before = read(&before, &options)?;
            let after = read(&after, &options)?;
            let new = local::added(&before, &after);
            let gone = local::added(&after, &before);
            let text = if json {
                report::diff_json(&new, &gone)
            } else {
                report::diff_text(&new, &gone)
            };
            let complete = before.complete() && after.complete();
            Ok((text, exit::summary(false, !complete, !new.is_empty())))
        }
        Command::Demo => {
            let looks = demo::looks(&now())?;
            done(format!(
                "A made-up site. Nothing is sent anywhere, and your own file is not touched.\n\n\
                 $ jsdelta add https://app.example.com\n{}\n\
                 The next day every file has a new name.\n\n\
                 $ jsdelta run\n{}",
                report::run_text(&looks[..1]),
                report::run_text(&looks[1..])
            ))
        }
    }
}

/// The pages listed in a file. Empty lines and those starting with `#` are
/// left out.
fn page_list(from: &Path) -> Result<Vec<Url>, String> {
    let text = if from == Path::new("-") {
        std::io::read_to_string(std::io::stdin())
    } else {
        std::fs::read_to_string(from)
    };
    let text = text.map_err(|e| format!("could not read {}: {e}", from.display()))?;
    let mut pages = Vec::new();
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if !line.is_empty() && !line.starts_with('#') {
            let page = target(line).map_err(|e| format!("line {}: {e}", index + 1))?;
            pages.push(page);
        }
    }
    if pages.is_empty() {
        return Err(format!("{} lists no pages", from.display()));
    }
    Ok(pages)
}

fn add(store: &mut Store, pages: &[Url], options: &Options) -> Result<(String, ExitCode), String> {
    let _lock = store.lock()?;
    let given = options.given();
    let changes = given.headers.is_some() || given.third_party || given.max_scripts.is_some();
    let mut out = String::new();
    for page in pages {
        if !store.add_target(page.as_str(), &given, &now())? {
            let what = if changes {
                "was already watched; its settings are changed"
            } else {
                "is already watched"
            };
            out.push_str(&format!("{page} {what}.\n"));
        }
    }
    let mut rows = store.targets()?;
    rows.retain(|r| r.baseline.is_none() && pages.iter().any(|p| p.as_str() == r.url));
    if rows.is_empty() {
        return done(out);
    }
    progress(&format!(
        "Taking a first look at {}...",
        plural(rows.len(), "page")
    ));
    let outcomes = look(store, &rows)?;
    out.push_str(&report::run_text(&outcomes));
    Ok(judged(out, &outcomes, &[]))
}

/// The rows of these pages, or of all when none is named.
fn watched(store: &Store, pages: &[Url]) -> Result<Vec<TargetRow>, String> {
    let mut rows = store.targets()?;
    if let Some(page) = pages
        .iter()
        .find(|p| !rows.iter().any(|r| r.url == p.as_str()))
    {
        return Err(format!("{page} is not watched; jsdelta list shows what is"));
    }
    rows.retain(|r| pages.is_empty() || pages.iter().any(|p| p.as_str() == r.url));
    Ok(rows)
}

/// A client for one watched page: it may reach a private network only when
/// that page is there itself.
fn client(page: &Url) -> Https {
    Https::for_pages(Duration::from_secs(60), http::is_private_target(page))
}

fn look(store: &mut Store, rows: &[TargetRow]) -> Result<Vec<Outcome>, String> {
    let mut outcomes = Vec::new();
    for row in rows {
        let url = Url::parse(&row.url).map_err(|e| e.to_string())?;
        let result = crawl::crawl(&client(&url), &url, &row.settings);
        outcomes.push(check::apply(store, row, result, &now())?);
    }
    Ok(outcomes)
}

fn run_once(store: &mut Store, pages: &[Url], json: bool) -> Result<(String, ExitCode), String> {
    let _lock = store.lock()?;
    let rows = watched(store, pages)?;
    if !rows.is_empty() {
        progress(&format!("Looking at {}...", plural(rows.len(), "page")));
    }
    let outcomes = look(store, &rows)?;
    let web = Https::for_alerts(Duration::from_secs(30));
    let sent = notify::send_pending(store, &web)?;
    let text = if json {
        report::run_json(&outcomes, &sent, &now())
    } else {
        report::run_text(&outcomes) + &report::deliveries_text(&sent)
    };
    Ok(judged(text, &outcomes, &sent))
}

/// Reads a page or files once. What is missing is said even when the output
/// goes to a file: the list is not complete.
fn read(from: &Source, options: &Options) -> Result<Crawl, String> {
    let crawl = match from {
        Source::Page(page) => {
            progress(&format!("Reading {page} and its scripts..."));
            crawl::crawl(&client(page), page, &options.settings())?
        }
        Source::Files(path) => local::read(path)?,
    };
    if let Some(problem) = crawl.problem() {
        note(&problem);
    }
    Ok(crawl)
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
