//! A made-up site and one deploy, without the network and without touching
//! your own file.

use crate::check::{Outcome, apply};
use crate::crawl::{Settings, crawl};
use crate::http::{Reply, Web};
use crate::store::{Given, Store};
use url::Url;

const PAGE: &str = "https://app.example.com/";

/// Path and what the server answers.
type Site = &'static [(&'static str, &'static str)];

const MONDAY: Site = &[
    ("/", r#"<script src="/static/js/main.7c1f.js"></script>"#),
    (
        "/static/js/main.7c1f.js",
        r#"/*! it's minified */fetch("/api/session");a.get("/api/teams/"+t.id+"/members");
           a.post("/api/login",f);fetch(`/api/reports/${r}/pdf`);
           n.u=e=>"static/js/"+({9:"settings"}[e]||e)+"."+{9:"51aa"}[e]+".js""#,
    ),
    ("/static/js/settings.51aa.js", r#"a.put("/api/profile",p)"#),
];

/// Every file has another name, and there is more in them.
const TUESDAY: Site = &[
    ("/", r#"<script src="/static/js/main.e90b.js"></script>"#),
    (
        "/static/js/main.e90b.js",
        r#"fetch("/api/session");a.get("/api/teams/"+t.id+"/members");a.post("/api/login",f);
           n.u=e=>"static/js/"+({9:"settings",14:"staff"}[e]||e)+"."+{9:"d2c4",14:"03be"}[e]+".js""#,
    ),
    ("/static/js/settings.d2c4.js", r#"a.put("/api/profile",p)"#),
    (
        "/static/js/staff.03be.js",
        r#"a.post("/api/admin/users/".concat(u.id,"/impersonate"));
           const Q=gql`mutation DeleteTeam($id: ID!) { deleteTeam(id: $id) }`;
           fetch("https://internal-api.example.net/v2/export",{method:"POST"})"#,
    ),
];

struct MadeUp(Site);

impl Web for MadeUp {
    fn get(&self, url: &str, _: &[(&str, &str)]) -> Result<Reply, String> {
        let path = url.strip_prefix(PAGE.trim_end_matches('/')).unwrap_or(url);
        let found = self.0.iter().find(|(name, _)| *name == path);
        Ok(Reply {
            status: if found.is_some() { 200 } else { 404 },
            body: found.map_or(Vec::new(), |(_, body)| body.as_bytes().to_vec()),
            ..Reply::default()
        })
    }

    fn post(&self, _: &str, _: &str, _: &str) -> Result<Reply, String> {
        Err("the demo sends nothing".into())
    }
}

/// The look before the deploy and the one after it.
pub fn looks(now: &str) -> Result<[Outcome; 2], String> {
    let mut store = Store::in_memory()?;
    store.add_target(PAGE, &Given::default(), now)?;
    let page = Url::parse(PAGE).map_err(|e| e.to_string())?;
    let mut look = |site: Site| {
        let row = store.targets()?.remove(0);
        let result = crawl(&MadeUp(site), &page, &Settings::default());
        apply(&mut store, &row, result, now)
    };
    Ok([look(MONDAY)?, look(TUESDAY)?])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::Look;

    #[test]
    fn the_demo_shows_a_first_look_and_news() {
        let [first, second] = looks("2026-01-01T00:00:00Z").unwrap();
        assert_eq!(first.look, Look::First(5));
        assert_eq!(second.changes.new.len(), 3);
        assert_eq!(second.changes.gone[0].endpoint, "/api/reports/{}/pdf");
    }
}
