//! What lookups in public sources have in common.

use std::{
    io::Read,
    time::{Duration, Instant},
};

use reqwest::{
    blocking::{Client, RequestBuilder},
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    app_log,
    web::{self, Hit},
};

pub const WIKIDATA: &str = "Wikidata";
pub const STREET_MAP: &str = "OpenStreetMap";
pub const UNREADABLE: &str = "It gave an answer Vidocq doesn't understand";

/// Somebody a public source connects to a phone number or address.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Owner {
    pub name: String,
    pub about: String,
    pub url: String,
    pub source: String,
}

/// Who the sources name, and which of them answered.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Listing {
    pub owners: Vec<Owner>,
    /// Sources that answered.
    pub asked: Vec<String>,
    /// Sources that did not, with the reason.
    pub failed: Vec<(String, String)>,
    /// Sources with more names than could be read, so a missing one means nothing.
    pub cut: Vec<String>,
    /// Sources that ever answered.
    pub known: Vec<String>,
    /// Pages of the web search, and how many people finders versions before 0.41 left out.
    pub web: Vec<Hit>,
    pub web_hidden: usize,
    /// What is different from the lookup before, or nothing on the first one.
    pub changes: Option<Vec<String>>,
}

impl Listing {
    pub fn answered(&self, source: &str) -> bool {
        self.asked.iter().any(|name| name == source)
    }

    /// Whether a search engine answered.
    pub fn searched(&self) -> bool {
        self.asked.iter().any(|name| web::is_engine(name))
    }

    /// Compares with the lookup before. What a source said earlier is kept when it
    /// gives no answer now, because silence doesn't mean a listing is gone.
    pub fn renew(&mut self, old: &Self) {
        if !self.searched() {
            self.web.clone_from(&old.web);
            self.web_hidden = old.web_hidden;
        } else if self.failed.iter().any(|(name, _)| web::is_engine(name)) {
            // The engine that gave no answer now may be the one that found a page before.
            web::merge(&mut self.web, old.web.clone());
        }
        if old.known.is_empty() {
            self.known.clone_from(&self.asked);
            return;
        }
        let mut changes = Vec::new();
        let same = |a: &Owner, b: &Owner| (&a.url, &a.source) == (&b.url, &b.source);
        let cut = |source: &String| self.cut.contains(source) || old.cut.contains(source);
        for owner in &self.owners {
            if !old.known.contains(&owner.source) || cut(&owner.source) {
                continue;
            }
            match old.owners.iter().find(|other| same(owner, other)) {
                None => changes.push(format!("New: {} on {}", owner.name, owner.source)),
                Some(other) if other.name != owner.name => changes.push(format!(
                    "Renamed on {}: {} is now {}",
                    owner.source, other.name, owner.name
                )),
                Some(_) => {}
            }
        }
        let mut kept = Vec::new();
        for owner in &old.owners {
            if !self.asked.contains(&owner.source) {
                kept.push(owner.clone());
            } else if !cut(&owner.source) && !self.owners.iter().any(|other| same(owner, other)) {
                changes.push(format!(
                    "Gone: {} is no longer on {}",
                    owner.name, owner.source
                ));
            }
        }
        self.owners.extend(kept);
        self.known.clone_from(&old.known);
        for source in &self.asked {
            if !self.known.contains(source) {
                self.known.push(source.clone());
            }
        }
        self.changes = Some(changes);
    }
}

pub fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(concat!(
            "Vidocq/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/allen1versonfr/vidocq)"
        ))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(30))
        .https_only(true)
        .redirect(Policy::none())
        .build()
        .map_err(|error| error.to_string())
}

pub fn fetch(request: RequestBuilder) -> Result<Value, String> {
    let host = request
        .try_clone()
        .and_then(|request| request.build().ok())
        .map(|request| request.url().host_str().unwrap_or_default().to_owned())
        .unwrap_or_default();
    let began = Instant::now();
    let answer = ask(request);
    app_log::note(format!(
        "Asked {host}: {}, {:.1} s",
        answer.as_ref().err().map_or("answered", String::as_str),
        began.elapsed().as_secs_f32()
    ));
    answer
}

fn ask(request: RequestBuilder) -> Result<Value, String> {
    let response = request.send().map_err(|error| {
        if error.is_timeout() {
            "It took too long to answer"
        } else {
            "Could not connect"
        }
    })?;
    match response.status().as_u16() {
        200 => {}
        429 | 503 | 504 => return Err("It is too busy right now".into()),
        code => return Err(format!("It answered with error {code}")),
    }
    let mut body = Vec::new();
    response
        .take(4 * 1024 * 1024)
        .read_to_end(&mut body)
        .map_err(|_| "The answer was cut off")?;
    serde_json::from_slice(&body).map_err(|_| UNREADABLE.into())
}

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub fn ask_wikidata(client: &Client, query: &str) -> Result<Value, String> {
    fetch(
        client
            .get("https://query.wikidata.org/sparql")
            .header("Accept", "application/sparql-results+json")
            .query(&[("query", query)]),
    )
}

/// The rows of a Wikidata answer.
pub fn bindings(answer: &Value) -> Result<&Vec<Value>, String> {
    answer["results"]["bindings"]
        .as_array()
        .ok_or_else(|| UNREADABLE.into())
}

/// The page people can read about a Wikidata item address.
pub fn wikidata_page(item: &str) -> String {
    let id = item.rsplit('/').next().unwrap_or_default();
    format!("https://www.wikidata.org/wiki/{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(id: &str, source: &str) -> Owner {
        Owner {
            name: format!("Fixture {id}"),
            url: id.into(),
            source: source.into(),
            ..Owner::default()
        }
    }

    fn listing(owners: Vec<Owner>, asked: &[&str]) -> Listing {
        Listing {
            owners,
            asked: asked.iter().map(ToString::to_string).collect(),
            ..Listing::default()
        }
    }

    #[test]
    fn looking_again_shows_changes_and_never_loses_answers_to_a_busy_source() {
        let both = [WIKIDATA, STREET_MAP];
        let mut first = listing(vec![owner("a", WIKIDATA), owner("b", STREET_MAP)], &both);
        first.web.push(Hit::default());
        first.asked.push("Bing".into());
        first.renew(&Listing::default());
        assert_eq!(first.changes, None);
        let mut second = listing(vec![owner("c", WIKIDATA)], &[WIKIDATA]);
        second.renew(&first);
        assert_eq!(
            second.changes.as_deref().unwrap(),
            [
                "New: Fixture c on Wikidata",
                "Gone: Fixture a is no longer on Wikidata"
            ]
        );
        assert_eq!(second.owners.len(), 2);
        // Without a web search, the pages found earlier stay.
        assert_eq!(second.web.len(), 1);
        let mut third = listing(vec![owner("c", WIKIDATA)], &both);
        third.renew(&second);
        assert_eq!(
            third.changes.unwrap(),
            ["Gone: Fixture b is no longer on OpenStreetMap"]
        );
    }

    #[test]
    fn a_list_that_was_cut_short_shows_no_changes() {
        let mut first = listing(vec![owner("a", WIKIDATA)], &[WIKIDATA]);
        first.renew(&Listing::default());
        let mut second = listing(vec![owner("b", WIKIDATA)], &[WIKIDATA]);
        second.cut.push(WIKIDATA.into());
        second.renew(&first);
        assert_eq!(second.changes, Some(Vec::new()));
    }
}
