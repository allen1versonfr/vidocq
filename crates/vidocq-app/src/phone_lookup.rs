//! Asks public sources who lists a phone number.

use std::{sync::mpsc, thread, time::Duration};

use reqwest::{
    blocking::{Client, RequestBuilder},
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{clock, phone::Facts};

/// Somebody a public source connects to the number.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Owner {
    pub name: String,
    pub about: String,
    pub url: String,
    pub source: String,
}

/// Unwanted-call complaints made to the US government.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Complaints {
    pub count: u64,
    pub kinds: Vec<String>,
    pub latest: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    pub facts: Facts,
    pub owners: Vec<Owner>,
    pub complaints: Option<Complaints>,
    /// Sources that answered.
    pub asked: Vec<String>,
    /// Sources that did not, with the reason.
    pub failed: Vec<(String, String)>,
    pub checked_at: String,
    /// Sources that ever answered about this number.
    pub known: Vec<String>,
    /// What is different from the lookup before, or nothing on the first one.
    pub changes: Option<Vec<String>>,
}

impl Report {
    /// Compares with the lookup before. What a source said earlier is kept when it
    /// gives no answer now, because silence doesn't mean a listing is gone.
    pub fn renew(mut self, old: &Self) -> Self {
        if old.known.is_empty() {
            self.known.clone_from(&self.asked);
            return self;
        }
        let mut changes = Vec::new();
        let same = |a: &Owner, b: &Owner| (&a.url, &a.source) == (&b.url, &b.source);
        for owner in &self.owners {
            if !old.known.contains(&owner.source) {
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
        for owner in &old.owners {
            if !self.asked.contains(&owner.source) {
                self.owners.push(owner.clone());
            } else if !self.owners.iter().any(|other| same(owner, other)) {
                changes.push(format!(
                    "Gone: {} is no longer on {}",
                    owner.name, owner.source
                ));
            }
        }
        match (&self.complaints, &old.complaints) {
            (Some(now), Some(before)) if now.count > before.count => {
                changes.push(format!("{} new spam complaints", now.count - before.count))
            }
            (None, Some(before)) => self.complaints = Some(before.clone()),
            _ => {}
        }
        self.known = old.known.clone();
        for source in &self.asked {
            if !self.known.contains(source) {
                self.known.push(source.clone());
            }
        }
        self.changes = Some(changes);
        self
    }
}

#[derive(Default)]
struct Found {
    owners: Vec<Owner>,
    complaints: Option<Complaints>,
}

type Source = (&'static str, fn(&Client, &Facts) -> Result<Found, String>);

const WIKIDATA: &str = "Wikidata";
const STREET_MAP: &str = "OpenStreetMap";
const FCC: &str = "FCC complaints";
const SOURCES: [Source; 3] = [
    (WIKIDATA, wikidata),
    (STREET_MAP, street_map),
    (FCC, complaints),
];

/// The complaint list only covers calls to people in the United States.
fn applies(source: &str, facts: &Facts) -> bool {
    source != FCC || (facts.number.starts_with("+1") && facts.number.len() == 12)
}

fn client() -> Result<Client, String> {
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

fn fetch(request: RequestBuilder) -> Result<Value, String> {
    use std::io::Read;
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
    serde_json::from_slice(&body).map_err(|_| "It gave an answer Vidocq doesn't understand".into())
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn wikidata(client: &Client, facts: &Facts) -> Result<Found, String> {
    // Spellings hold only digits and punctuation, so they need no escaping.
    let spellings: Vec<_> = facts
        .spellings()
        .iter()
        .filter(|text| text.starts_with('+'))
        .map(|text| format!("\"{text}\""))
        .collect();
    let query = format!(
        "SELECT DISTINCT ?item ?itemLabel ?itemDescription WHERE {{ VALUES ?phone {{ {} }} \
         ?item wdt:P1329 ?phone. SERVICE wikibase:label {{ bd:serviceParam wikibase:language \
         \"en,mul,es,fr,de,pt,it,nl,pl,ru,ja,zh,ar\". }} }} LIMIT 20",
        spellings.join(" ")
    );
    let answer = fetch(
        client
            .get("https://query.wikidata.org/sparql")
            .header("Accept", "application/sparql-results+json")
            .query(&[("query", query)]),
    )?;
    read_wikidata(&answer)
}

fn read_wikidata(answer: &Value) -> Result<Found, String> {
    let rows = answer["results"]["bindings"]
        .as_array()
        .ok_or("It gave an answer Vidocq doesn't understand")?;
    let owners = rows
        .iter()
        .filter_map(|row| {
            let id = text(&row["item"], "value").rsplit('/').next()?;
            Some(Owner {
                name: text(&row["itemLabel"], "value").to_owned(),
                about: text(&row["itemDescription"], "value").to_owned(),
                url: format!("https://www.wikidata.org/wiki/{id}"),
                source: WIKIDATA.into(),
            })
        })
        .filter(|owner| !owner.name.is_empty())
        .collect();
    Ok(Found {
        owners,
        complaints: None,
    })
}

fn street_map(client: &Client, facts: &Facts) -> Result<Found, String> {
    let mut query = String::from("[out:json][timeout:20];(");
    for key in ["phone", "contact:phone", "mobile", "contact:mobile"] {
        for spelling in facts.spellings() {
            query += &format!("nwr[\"{key}\"=\"{spelling}\"];");
        }
    }
    query += ");out tags 20;";
    let mut result = Err(String::new());
    // The second server is run by volunteers for when the main one is full.
    for server in ["overpass-api.de", "overpass.private.coffee"] {
        result = fetch(
            client
                .post(format!("https://{server}/api/interpreter"))
                .form(&[("data", &query)]),
        )
        .and_then(|answer| read_street_map(&answer));
        if result.is_ok() {
            break;
        }
    }
    result
}

fn read_street_map(answer: &Value) -> Result<Found, String> {
    let places = answer["elements"]
        .as_array()
        .ok_or("It gave an answer Vidocq doesn't understand")?;
    // A cut-off search is reported in a remark next to an empty list.
    if places.is_empty() && !text(answer, "remark").is_empty() {
        return Err("It is too busy right now".into());
    }
    let mut owners: Vec<Owner> = Vec::new();
    for place in places {
        let tags = &place["tags"];
        let Some(name) = ["name:en", "name", "brand", "operator"]
            .into_iter()
            .map(|key| text(tags, key))
            .find(|name| !name.is_empty())
        else {
            continue;
        };
        let what = [
            "amenity",
            "shop",
            "office",
            "tourism",
            "leisure",
            "craft",
            "healthcare",
            "building",
        ]
        .into_iter()
        .map(|key| text(tags, key))
        .find(|kind| !kind.is_empty() && *kind != "yes")
        .unwrap_or_default()
        .replace('_', " ");
        let street = format!(
            "{} {}",
            text(tags, "addr:housenumber"),
            text(tags, "addr:street")
        );
        let about: Vec<_> = [&what, street.trim(), text(tags, "addr:city")]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();
        let owner = Owner {
            name: name.to_owned(),
            about: about.join(", "),
            url: format!(
                "https://www.openstreetmap.org/{}/{}",
                text(place, "type"),
                place["id"]
            ),
            source: STREET_MAP.into(),
        };
        // One business is often drawn as both a building and a point.
        if !owners
            .iter()
            .any(|other| (&other.name, &other.about) == (&owner.name, &owner.about))
        {
            owners.push(owner);
        }
    }
    Ok(Found {
        owners,
        complaints: None,
    })
}

fn complaints(client: &Client, facts: &Facts) -> Result<Found, String> {
    let digits = &facts.number[2..];
    let number = format!("{}-{}-{}", &digits[..3], &digits[3..6], &digits[6..]);
    let answer = fetch(
        client
            .get("https://opendata.fcc.gov/resource/vakf-fz8e.json")
            .query(&[
                (
                    "$select",
                    "type_of_call_or_messge as kind,count(id) as total,max(issue_date) as latest",
                ),
                (
                    "$where",
                    &format!(
                        "caller_id_number='{number}' OR advertiser_business_phone_number='{number}'"
                    ),
                ),
                ("$group", "type_of_call_or_messge"),
                ("$order", "total desc"),
            ]),
    )?;
    read_complaints(&answer)
}

fn read_complaints(answer: &Value) -> Result<Found, String> {
    let rows = answer
        .as_array()
        .ok_or("It gave an answer Vidocq doesn't understand")?;
    let mut sum = Complaints::default();
    for row in rows {
        sum.count += text(row, "total").parse::<u64>().unwrap_or_default();
        let kind = text(row, "kind");
        if !kind.is_empty() && !kind.eq_ignore_ascii_case("none") {
            sum.kinds.push(kind.to_owned());
        }
        let latest = text(row, "latest").get(..10).unwrap_or_default();
        if latest > sum.latest.as_str() {
            sum.latest = latest.to_owned();
        }
    }
    Ok(Found {
        owners: Vec::new(),
        complaints: Some(sum),
    })
}

/// Asks every source at the same time. Each step sends the report so far; the
/// channel closes when all have answered.
pub fn start(facts: Facts, repaint: impl Fn() + Send + 'static) -> mpsc::Receiver<Report> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut report = Report {
            checked_at: clock::now(),
            ..Report::default()
        };
        let (answers, incoming) = mpsc::channel();
        for (name, ask) in SOURCES {
            if !applies(name, &facts) {
                continue;
            }
            let (answers, facts) = (answers.clone(), facts.clone());
            thread::spawn(move || {
                let found = client().and_then(|client| ask(&client, &facts));
                let _ = answers.send((name, found));
            });
        }
        drop(answers);
        report.facts = facts;
        for (name, found) in incoming {
            match found {
                Ok(found) => {
                    report.asked.push(name.into());
                    report.owners.extend(found.owners);
                    report.complaints = report.complaints.or(found.complaints);
                }
                Err(reason) => report.failed.push((name.into(), reason)),
            }
            if sender.send(report.clone()).is_err() {
                return;
            }
            repaint();
        }
        drop(sender);
        repaint();
    });
    receiver
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone;
    use serde_json::json;

    #[test]
    fn reads_names_from_public_sources() {
        let found = read_wikidata(&json!({"results":{"bindings":[
            {"item":{"value":"http://www.wikidata.org/entity/Q1"},
             "itemLabel":{"value":"Fictional Library"},"itemDescription":{"value":"made-up library"}},
            {"item":{"value":"http://www.wikidata.org/entity/Q2"}}]}}))
        .unwrap();
        assert_eq!(found.owners.len(), 1);
        assert_eq!(found.owners[0].url, "https://www.wikidata.org/wiki/Q1");

        let shop = json!({"name":"Fixture Bakery","shop":"bakery","addr:housenumber":"1",
            "addr:street":"Example Road","addr:city":"Sampletown"});
        let found = read_street_map(&json!({"elements":[
            {"type":"node","id":5,"tags":shop},{"type":"way","id":6,"tags":shop},
            {"type":"node","id":7,"tags":{"phone":"1"}}]}))
        .unwrap();
        assert_eq!(found.owners.len(), 1);
        assert_eq!(found.owners[0].about, "bakery, 1 Example Road, Sampletown");
        assert_eq!(found.owners[0].url, "https://www.openstreetmap.org/node/5");
    }

    #[test]
    fn a_failed_search_is_not_an_empty_answer() {
        let cut_off = json!({"elements":[],"remark":"runtime error: Query timed out"});
        assert!(read_street_map(&cut_off).is_err());
        assert!(
            read_street_map(&json!({"elements":[]}))
                .unwrap()
                .owners
                .is_empty()
        );
        assert!(read_wikidata(&json!({"error":"no"})).is_err());
        assert!(read_complaints(&json!({"message":"no"})).is_err());
    }

    #[test]
    fn looking_again_shows_changes_and_never_loses_answers_to_a_busy_source() {
        let owner = |id: &str, source: &str| Owner {
            name: format!("Fixture {id}"),
            url: id.into(),
            source: source.into(),
            ..Owner::default()
        };
        let report = |owners: Vec<Owner>, asked: &[&str]| Report {
            owners,
            asked: asked.iter().map(ToString::to_string).collect(),
            ..Report::default()
        };
        let both = [WIKIDATA, STREET_MAP];
        let first = report(vec![owner("a", WIKIDATA), owner("b", STREET_MAP)], &both)
            .renew(&Report::default());
        assert_eq!(first.changes, None);
        let second = report(vec![owner("c", WIKIDATA)], &[WIKIDATA]).renew(&first);
        assert_eq!(
            second.changes.as_deref().unwrap(),
            [
                "New: Fixture c on Wikidata",
                "Gone: Fixture a is no longer on Wikidata"
            ]
        );
        assert_eq!(second.owners.len(), 2);
        let third = report(vec![owner("c", WIKIDATA)], &both).renew(&second);
        assert_eq!(
            third.changes.unwrap(),
            ["Gone: Fixture b is no longer on OpenStreetMap"]
        );
    }

    #[test]
    fn complaints_are_added_up_and_only_asked_for_american_numbers() {
        let sum = read_complaints(&json!([
            {"kind":"Prerecorded Voice","total":"3","latest":"2021-08-12T00:00:00.000"},
            {"kind":"Live Voice","total":"2","latest":"2022-01-02T00:00:00.000"}]))
        .unwrap()
        .complaints
        .unwrap();
        assert_eq!((sum.count, sum.latest.as_str()), (5, "2022-01-02"));
        let american = phone::facts("+1 202 555 0100", "US").unwrap();
        let british = phone::facts("+44 20 7946 0958", "US").unwrap();
        assert!(applies(FCC, &american) && !applies(FCC, &british));
        assert!(applies(WIKIDATA, &british));
    }

    #[test]
    #[ignore = "asks the real public sources about public institutions"]
    fn live_sources_know_public_institutions() {
        let mut sources = Vec::new();
        for number in ["+1 202 707 5000", "+1 212 535 7710", "+44 20 7323 8000"] {
            let report = start(phone::facts(number, "US").unwrap(), || {})
                .iter()
                .last()
                .unwrap();
            println!(
                "{:?}\n{:?}\n{:?}",
                report.owners, report.asked, report.failed
            );
            sources.extend(report.owners.into_iter().map(|owner| owner.source));
        }
        assert!(sources.iter().any(|source| source == WIKIDATA));
        assert!(sources.iter().any(|source| source == STREET_MAP));
    }
}
