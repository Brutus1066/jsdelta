//! Turning one look at a page into what is remembered and what is news.

use crate::crawl::Crawl;
use crate::store::{Changes, Store, TargetRow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The page and every script it loads were read.
    Checked,
    /// The page was read, some of its scripts were not.
    Partial,
    NotChecked,
}

/// What a look means for the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// New endpoints are news.
    Normal,
    /// The first complete one: how many endpoints exist.
    First(i64),
    /// The first with a jsdelta that reads scripts better: what is new may
    /// have been there all along.
    Relearned,
    /// No complete look yet, so nothing is news.
    Waiting,
}

#[derive(Debug)]
pub struct Outcome {
    pub target: String,
    pub state: State,
    pub look: Look,
    pub problem: Option<String>,
    pub scripts: usize,
    /// Empty until news can be told. `new` is not news after `Relearned`.
    pub changes: Changes,
}

impl Outcome {
    pub fn has_news(&self) -> bool {
        self.look == Look::Normal && !self.changes.new.is_empty()
    }
}

pub fn apply(
    store: &mut Store,
    row: &TargetRow,
    result: Result<Crawl, String>,
    now: &str,
) -> Result<Outcome, String> {
    // Until one complete look is recorded, a script that failed would make
    // all its endpoints look new later.
    let news = row.baseline.is_some() && row.same_reader;
    let mut outcome = Outcome {
        target: row.url.clone(),
        state: State::NotChecked,
        look: if news { Look::Normal } else { Look::Waiting },
        problem: None,
        scripts: 0,
        changes: Changes::default(),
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
    let changes = store.record(&row.url, &crawl.found, now, news, complete)?;
    if !news {
        store.forget_renamed(&row.url, &changes.gone, &crawl.found)?;
    }
    outcome.problem = crawl.problem();
    outcome.scripts = crawl.scripts;
    let problem = outcome.problem.as_deref();
    store.checked(&row.url, now, problem, Some(crawl.scripts), complete)?;
    outcome.state = if complete {
        State::Checked
    } else {
        State::Partial
    };
    if news {
        outcome.changes = changes;
    } else if complete && row.baseline.is_some() {
        outcome.look = Look::Relearned;
        outcome.changes.new = changes.new;
    } else if complete {
        outcome.look = Look::First(crawl.found.len() as i64);
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crawl::Found;
    use crate::store::Given;

    fn crawl(endpoints: &[&str], missed: &[&str]) -> Crawl {
        Crawl {
            found: endpoints
                .iter()
                .map(|e| (e.to_string(), Found::default()))
                .collect(),
            scripts: 1,
            missed: missed.iter().map(|m| m.to_string()).collect(),
            ..Crawl::default()
        }
    }

    #[test]
    fn nothing_is_news_until_a_complete_look() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("s.db")).unwrap();
        store
            .add_target("https://app.example.com/", &Given::default(), "t0")
            .unwrap();
        let mut look = |result: Result<Crawl, String>, now: &str| {
            let row = store.targets().unwrap().remove(0);
            let out = apply(&mut store, &row, result, now).unwrap();
            (out, store.targets().unwrap().remove(0))
        };

        let (out, _) = look(Ok(crawl(&["/a"], &["/x.js: HTTP 500"])), "t1");
        assert_eq!((out.state, out.look), (State::Partial, Look::Waiting));
        assert!(out.changes.new.is_empty());

        let (out, _) = look(Ok(crawl(&["/a", "/b"], &[])), "t2");
        assert_eq!((out.state, out.look), (State::Checked, Look::First(2)));
        assert!(!out.has_news());

        let (out, row) = look(Err("the page answered HTTP 503".into()), "t3");
        assert_eq!(out.state, State::NotChecked);
        assert_eq!(
            row.last_problem.as_deref(),
            Some("the page answered HTTP 503")
        );

        // After the first complete look, even a partial one brings news, but
        // it cannot tell what is gone.
        let (out, _) = look(Ok(crawl(&["/c"], &["/y.js: HTTP 500"])), "t4");
        assert_eq!(out.state, State::Partial);
        assert!(out.has_news() && out.changes.gone.is_empty());

        let (out, row) = look(Ok(crawl(&["/a", "/c"], &[])), "t5");
        assert!(!out.has_news());
        assert_eq!(out.changes.gone[0].endpoint, "/b");
        assert_eq!(row.endpoints, 2);
    }

    #[test]
    fn what_a_better_reader_finds_is_not_news() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("s.db")).unwrap();
        let t = "https://app.example.com/";
        store.add_target(t, &Given::default(), "t0").unwrap();
        store.add_channel("webhook", "https://x", "").unwrap();
        let row = |store: &Store| store.targets().unwrap().remove(0);
        let r = row(&store);
        apply(&mut store, &r, Ok(crawl(&["/a"], &[])), "t1").unwrap();

        // Reading other people's scripts too is another way of reading.
        let more = Given {
            third_party: true,
            ..Given::default()
        };
        store.add_target(t, &more, "t2").unwrap();
        let r = row(&store);
        let half = Ok(crawl(&["/a"], &["/x.js: HTTP 500"]));
        let out = apply(&mut store, &r, half, "t2").unwrap();
        assert_eq!(out.look, Look::Waiting);
        let r = row(&store);
        let out = apply(&mut store, &r, Ok(crawl(&["/a", "/b"], &[])), "t3").unwrap();
        assert_eq!(out.look, Look::Relearned);
        assert_eq!(out.changes.new.len(), 1);
        assert!(!out.has_news() && store.pending(1).unwrap().is_empty());

        let r = row(&store);
        let next = Ok(crawl(&["/a", "/b", "/c"], &[]));
        assert!(apply(&mut store, &r, next, "t4").unwrap().has_news());
    }
}
