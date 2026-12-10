//! Turning one look at a page into what is remembered and what is news.

use crate::crawl::Crawl;
use crate::store::{EndpointRow, Store, TargetRow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The page and every script it names were read.
    Checked,
    /// The page was read, some of its scripts were not.
    Partial,
    NotChecked,
}

#[derive(Debug)]
pub struct Outcome {
    pub target: String,
    pub state: State,
    pub problem: Option<String>,
    pub scripts: usize,
    /// News: endpoints never seen before, after the first look.
    pub new: Vec<EndpointRow>,
    /// Set when this was the first complete look: how many endpoints exist.
    pub first_look: Option<i64>,
    /// No complete look yet, so nothing is news.
    pub waiting: bool,
    pub capped: bool,
}

pub fn apply(
    store: &mut Store,
    row: &TargetRow,
    result: Result<Crawl, String>,
    now: &str,
) -> Result<Outcome, String> {
    let mut outcome = Outcome {
        target: row.url.clone(),
        state: State::NotChecked,
        problem: None,
        scripts: 0,
        new: Vec::new(),
        first_look: None,
        waiting: row.baseline.is_none(),
        capped: false,
    };
    let crawl = match result {
        Ok(crawl) => crawl,
        Err(why) => {
            store.checked(&row.url, now, Some(&why), None, false)?;
            outcome.problem = Some(why);
            return Ok(outcome);
        }
    };
    let complete = crawl.complete();
    let found: Vec<(String, String)> = crawl.found.into_iter().collect();
    // Until one complete look is recorded, a script that failed would make
    // all its endpoints look new later.
    let news = row.baseline.is_some();
    let new = store.record(&row.url, &found, now, news)?;
    let problem = (!complete).then(|| format!("could not read {}", crawl.missed.join(", ")));
    store.checked(
        &row.url,
        now,
        problem.as_deref(),
        Some(crawl.scripts),
        complete,
    )?;
    outcome.state = if complete {
        State::Checked
    } else {
        State::Partial
    };
    outcome.problem = problem;
    outcome.scripts = crawl.scripts;
    outcome.capped = crawl.capped;
    if news {
        outcome.new = new;
    } else if complete {
        outcome.first_look = Some(row.endpoints + new.len() as i64);
        outcome.waiting = false;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn crawl(endpoints: &[&str], missed: &[&str]) -> Crawl {
        Crawl {
            found: endpoints
                .iter()
                .map(|e| (e.to_string(), "https://app.example.com/main.js".to_string()))
                .collect::<BTreeMap<_, _>>(),
            scripts: 1,
            missed: missed.iter().map(|m| m.to_string()).collect(),
            capped: false,
        }
    }

    fn row(store: &Store) -> TargetRow {
        store.targets().unwrap().remove(0)
    }

    #[test]
    fn nothing_is_news_until_a_complete_look() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("s.db")).unwrap();
        store
            .add_target("https://app.example.com/", &[], "t0")
            .unwrap();

        let r = row(&store);

        let out = apply(
            &mut store,
            &r,
            Ok(crawl(&["/a"], &["/x.js: HTTP 500"])),
            "t1",
        )
        .unwrap();
        assert_eq!(out.state, State::Partial);
        assert!(out.waiting && out.new.is_empty() && out.first_look.is_none());

        let r = row(&store);

        let out = apply(&mut store, &r, Ok(crawl(&["/a", "/b"], &[])), "t2").unwrap();
        assert_eq!(out.first_look, Some(2));
        assert!(out.new.is_empty() && !out.waiting);

        let r = row(&store);

        let out = apply(
            &mut store,
            &r,
            Err("the page answered HTTP 503".into()),
            "t3",
        )
        .unwrap();
        assert_eq!(out.state, State::NotChecked);
        assert_eq!(
            row(&store).last_problem.as_deref(),
            Some("the page answered HTTP 503")
        );

        // After the first complete look, even a partial one brings news.
        let r = row(&store);

        let out = apply(
            &mut store,
            &r,
            Ok(crawl(&["/c"], &["/y.js: HTTP 404"])),
            "t4",
        )
        .unwrap();
        assert_eq!(out.state, State::Partial);
        assert_eq!(out.new.len(), 1);
    }
}
