//! Finds an address on the map and asks public sources who is there.

use std::{collections::BTreeSet, sync::LazyLock, thread, time::Duration};

use regex::Regex;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    clock,
    sources::{
        self, Listing, Owner, STREET_MAP, UNREADABLE, WIKIDATA, ask_wikidata, bindings, fetch, text,
    },
};

pub const COMPANIES: &str = "GLEIF company register";
const COMPANY_LIMIT: u64 = 200;

/// One place on the map.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    /// The whole address in one line. Saved addresses are told apart by it.
    pub address: String,
    pub number: String,
    pub road: String,
    pub area: String,
    pub city: String,
    pub county: String,
    pub region: String,
    /// Such as US-NY.
    pub region_code: String,
    pub postcode: String,
    pub country: String,
    pub country_code: String,
    pub kind: String,
    pub built: String,
    pub phone: String,
    pub website: String,
    pub position: String,
    pub url: String,
    /// Wikidata items that the map connects to this place.
    pub items: Vec<String>,
    /// Businesses and organizations drawn at this address.
    pub names: Vec<Owner>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    pub place: Place,
    #[serde(flatten)]
    pub listing: Listing,
    pub checked_at: String,
}

impl Report {
    /// When the map gave no answer, only the address itself is known.
    pub fn unreachable(address: &str, reason: String) -> Self {
        Self {
            place: Place {
                address: address.into(),
                ..Place::default()
            },
            listing: Listing {
                failed: vec![(STREET_MAP.into(), reason)],
                ..Listing::default()
            },
            checked_at: clock::now(),
        }
    }

    pub fn renew(mut self, old: &Self) -> Self {
        self.listing.renew(&old.listing);
        if !self.listing.answered(STREET_MAP) && !old.place.address.is_empty() {
            self.place = old.place.clone();
        }
        self
    }
}

static UNIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[,\s]+)(?:(?:apartment|apt|suite|ste|unit|flat|floor|room)\b\.?\s*#?\s*|#\s*)(?:\d[\w-]*|[a-z])\b",
    )
    .unwrap()
});

/// Splits "10 Example St, Apt 4, Town" into the building and "Apt 4". Maps only know buildings.
pub fn split_unit(input: &str) -> (String, Option<String>) {
    let line = input.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(found) = UNIT.find(&line) else {
        return (line, None);
    };
    let unit = found
        .as_str()
        .trim_matches(|c: char| c == ',' || c.is_whitespace())
        .to_owned();
    let rest = format!("{}{}", &line[..found.start()], &line[found.end()..]);
    let rest = rest.trim_matches(|c: char| c == ',' || c.is_whitespace());
    (rest.to_owned(), Some(unit))
}

/// Words of an address in one spelling: "350 Fifth Ave." and "350 5th Avenue" are the same.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace('ß', "ss")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let same = match word {
                "st" => "street",
                "ave" | "av" => "avenue",
                "rd" => "road",
                "blvd" => "boulevard",
                "dr" => "drive",
                "ln" => "lane",
                "ct" => "court",
                "pl" => "place",
                "sq" => "square",
                "pkwy" => "parkway",
                "hwy" => "highway",
                "n" => "north",
                "s" => "south",
                "e" => "east",
                "w" => "west",
                _ => ORDINALS
                    .iter()
                    .find(|(name, _)| *name == word)
                    .map_or(word, |(_, short)| short),
            };
            match same.strip_suffix("str") {
                Some(stem) if stem.is_empty() || stem.len() > 2 => format!("{stem}strasse"),
                _ => same.to_owned(),
            }
        })
        .collect()
}

const ORDINALS: [(&str, &str); 12] = [
    ("first", "1st"),
    ("second", "2nd"),
    ("third", "3rd"),
    ("fourth", "4th"),
    ("fifth", "5th"),
    ("sixth", "6th"),
    ("seventh", "7th"),
    ("eighth", "8th"),
    ("ninth", "9th"),
    ("tenth", "10th"),
    ("eleventh", "11th"),
    ("twelfth", "12th"),
];

impl Place {
    /// Whether a text contains this street and house number, in either order.
    pub fn mentioned_in(&self, text: &str) -> bool {
        if self.number.is_empty() || self.road.is_empty() {
            return false;
        }
        let text = words(text);
        let (number, road) = (words(&self.number), words(&self.road));
        [
            [number.clone(), road.clone()].concat(),
            [road, number].concat(),
        ]
        .iter()
        .any(|wanted| text.windows(wanted.len()).any(|part| part == wanted))
    }

    /// An address that the map doesn't know.
    pub fn typed(input: &str) -> Self {
        let (address, _) = split_unit(input);
        let street = address.split(',').next().unwrap_or_default().trim();
        let is_number = |word: &str| word.starts_with(|c: char| c.is_ascii_digit());
        let (number, road) = match (street.split_once(' '), street.rsplit_once(' ')) {
            (Some((first, rest)), _) if is_number(first) => (first, rest),
            (_, Some((rest, last))) if is_number(last) => (last, rest),
            _ => ("", street),
        };
        Self {
            number: number.into(),
            road: road.into(),
            address,
            ..Self::default()
        }
    }

    fn line(&self) -> String {
        let street = match self.country_code.as_str() {
            _ if self.number.is_empty() => self.road.clone(),
            // Countries that write the house number last.
            "de" | "at" | "ch" | "nl" | "be" | "dk" | "se" | "no" | "fi" | "pl" | "cz" | "it"
            | "es" | "pt" | "br" | "mx" | "ar" | "gr" | "ro" | "hu" | "sk" | "si" | "hr" => {
                format!("{} {}", self.road, self.number)
            }
            _ => format!("{} {}", self.number, self.road),
        };
        let region = if self.country_code == "us" {
            format!("{} {}", self.region, self.postcode)
        } else {
            self.postcode.clone()
        };
        [street.trim(), &self.city, region.trim(), &self.country]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn first<'a>(value: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .map(|key| text(value, key))
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}

/// Turns the map's answer into places. Everything at one address becomes one place.
fn read_places(answer: &Value) -> Result<Vec<Place>, String> {
    let results = answer.as_array().ok_or(UNREADABLE)?;
    let numbered = results
        .iter()
        .any(|result| !text(&result["address"], "house_number").is_empty());
    let mut places: Vec<Place> = Vec::new();
    for result in results {
        let (address, tags) = (&result["address"], &result["extratags"]);
        // Next to the building itself, whole streets and towns are only noise.
        if numbered && text(address, "house_number").is_empty() {
            continue;
        }
        let category = text(result, "category");
        // Antennas on a roof are not who is there.
        if category == "man_made" && !places.is_empty() {
            continue;
        }
        let kind = match (text(result, "type"), text(tags, "building")) {
            ("yes" | "house", building) if !matches!(building, "" | "yes") => building,
            ("yes" | "house", _) if category != "building" && category != "place" => category,
            ("yes" | "house", _) => "building",
            _ if category == "highway" => "street",
            (kind, _) => kind,
        }
        .replace('_', " ");
        let url = format!(
            "https://www.openstreetmap.org/{}/{}",
            text(result, "osm_type"),
            result["osm_id"]
        );
        let mut place = Place {
            number: text(address, "house_number").into(),
            road: first(
                address,
                &["road", "pedestrian", "square", "footway", "place"],
            )
            .into(),
            area: first(address, &["neighbourhood", "quarter", "suburb"]).into(),
            city: first(
                address,
                &["city", "town", "village", "hamlet", "municipality"],
            )
            .into(),
            county: text(address, "county").into(),
            region: text(address, "state").into(),
            region_code: text(address, "ISO3166-2-lvl4").into(),
            postcode: text(address, "postcode").into(),
            country: text(address, "country").into(),
            country_code: text(address, "country_code").into(),
            position: format!("{}, {}", text(result, "lat"), text(result, "lon")),
            url: url.clone(),
            kind: kind.clone(),
            built: text(tags, "start_date").into(),
            phone: first(tags, &["phone", "contact:phone"]).into(),
            website: first(tags, &["website", "contact:website"]).into(),
            ..Place::default()
        };
        place.address = place.line();
        let name = text(result, "name");
        if place.road.is_empty() && !name.is_empty() {
            place.address = format!("{name}, {}", place.address);
        }
        if !matches!(category, "highway" | "place" | "boundary" | "man_made") && !name.is_empty() {
            let mut about = kind;
            for (key, words) in [("operator", "run by"), ("owner", "owned by")] {
                let who = text(tags, key);
                if !who.is_empty() && who != name {
                    about += &format!(", {words} {who}");
                }
            }
            place.names.push(Owner {
                name: name.into(),
                about,
                url,
                source: STREET_MAP.into(),
            });
        }
        let item = text(tags, "wikidata");
        if is_item(item) {
            place.items.push(item.into());
        }
        let same = |other: &&mut Place| {
            (&other.number, &other.road, &other.city, &other.region)
                == (&place.number, &place.road, &place.city, &place.region)
                && (!place.road.is_empty() || other.address == place.address)
        };
        match places.iter_mut().find(same) {
            Some(known) => {
                known.names.extend(place.names);
                known.items.extend(place.items);
                for (known, new) in [
                    (&mut known.built, place.built),
                    (&mut known.website, place.website),
                    (&mut known.phone, place.phone),
                ] {
                    if known.is_empty() {
                        *known = new;
                    }
                }
            }
            None => places.push(place),
        }
    }
    Ok(places)
}

fn is_item(id: &str) -> bool {
    id.strip_prefix('Q').is_some_and(|digits| {
        !digits.is_empty() && digits.len() < 12 && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Places the map finds for what was typed, best first. The list may be empty.
pub fn find(input: &str) -> Result<Vec<Place>, String> {
    let (building, _) = split_unit(input);
    let client = sources::client()?;
    let places = ask_map(&client, &building)?;
    let short = short_ordinals(&building);
    let vague = places.iter().all(|place| place.number.is_empty());
    if !vague || short == building {
        return Ok(places);
    }
    // The map allows one question per second.
    thread::sleep(Duration::from_millis(1100));
    let better = ask_map(&client, &short)?;
    Ok(if better.is_empty() { places } else { better })
}

/// The map knows "5th Avenue" but not "Fifth Avenue".
fn short_ordinals(text: &str) -> String {
    text.split(' ')
        .map(|word| {
            ORDINALS
                .iter()
                .find(|(name, _)| word.eq_ignore_ascii_case(name))
                .map_or(word, |(_, short)| short)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn ask_map(client: &Client, query: &str) -> Result<Vec<Place>, String> {
    let answer = fetch(
        client
            .get("https://nominatim.openstreetmap.org/search")
            .query(&[
                ("q", query),
                ("format", "jsonv2"),
                ("addressdetails", "1"),
                ("extratags", "1"),
                ("dedupe", "0"),
                ("limit", "40"),
                ("accept-language", "en"),
            ]),
    )?;
    read_places(&answer)
}

/// Looks a saved address up again.
pub fn again(address: &str) -> Report {
    let places = match find(address) {
        Ok(places) => places,
        Err(reason) => return Report::unreachable(address, reason),
    };
    let index = places
        .iter()
        .position(|place| place.address == address)
        .or((places.len() == 1).then_some(0));
    let Some(mut place) = index.and_then(|index| places.into_iter().nth(index)) else {
        return Report::unreachable(address, "It doesn't find this address".into());
    };
    // The map may have corrected a detail. It is still the same saved address.
    place.address = address.into();
    examine(place)
}

/// Asks the other sources about a place that the map found.
pub fn examine(place: Place) -> Report {
    let mut listing = Listing {
        owners: place.names.clone(),
        asked: vec![STREET_MAP.into()],
        ..Listing::default()
    };
    let (wikidata, companies) = thread::scope(|scope| {
        let wikidata = scope.spawn(|| {
            (!place.items.is_empty())
                .then(|| sources::client().and_then(|client| wikidata(&client, &place.items)))
        });
        let companies = scope.spawn(|| {
            // The country is only known when the map knows the place.
            (!place.number.is_empty() && !place.country_code.is_empty())
                .then(|| sources::client().and_then(|client| companies(&client, &place)))
        });
        let ended = || Some(Err("The check stopped unexpectedly".to_owned()));
        (
            wikidata.join().unwrap_or_else(|_| ended()),
            companies
                .join()
                .unwrap_or_else(|_| Some(Err("The check stopped unexpectedly".into()))),
        )
    });
    match wikidata {
        None => {}
        Some(Ok(owners)) => {
            listing.asked.push(WIKIDATA.into());
            listing.owners.extend(owners);
        }
        Some(Err(reason)) => listing.failed.push((WIKIDATA.into(), reason)),
    }
    match companies {
        None => {}
        Some(Ok((owners, cut))) => {
            listing.asked.push(COMPANIES.into());
            listing.owners.extend(owners);
            if cut {
                listing.cut.push(COMPANIES.into());
            }
        }
        Some(Err(reason)) => listing.failed.push((COMPANIES.into(), reason)),
    }
    Report {
        place,
        listing,
        checked_at: clock::now(),
    }
}

/// Organizations and people connected to the building today.
fn wikidata(client: &Client, items: &[String]) -> Result<Vec<Owner>, String> {
    let items: Vec<_> = items.iter().map(|id| format!("wd:{id}")).collect();
    let query = format!(
        "SELECT DISTINCT ?item ?itemLabel ?role ?who ?whoLabel WHERE {{ \
         VALUES ?item {{ {} }} VALUES (?property ?value ?role) {{ \
         (p:P127 ps:P127 \"owner\") (p:P137 ps:P137 \"operator\") (p:P466 ps:P466 \"tenant\") }} \
         ?item ?property ?fact. ?fact ?value ?who. MINUS {{ ?fact pq:P582 [] }} \
         MINUS {{ ?fact wikibase:rank wikibase:DeprecatedRank }} \
         SERVICE wikibase:label {{ bd:serviceParam wikibase:language \
         \"en,mul,es,fr,de,pt,it,nl,pl,ru,ja,zh,ar\". }} }} LIMIT 100",
        items.join(" ")
    );
    read_wikidata(&ask_wikidata(client, &query)?)
}

fn read_wikidata(answer: &Value) -> Result<Vec<Owner>, String> {
    let mut owners: Vec<Owner> = Vec::new();
    for row in bindings(answer)? {
        let of = |key: &str| text(&row[key], "value");
        if of("whoLabel").is_empty() {
            continue;
        }
        let url = sources::wikidata_page(of("who"));
        let about = format!("{} of {}", of("role"), of("itemLabel"));
        match owners.iter_mut().find(|owner| owner.url == url) {
            Some(owner) => owner.about += &format!(", {about}"),
            None => owners.push(Owner {
                name: of("whoLabel").into(),
                about,
                url,
                source: WIKIDATA.into(),
            }),
        }
    }
    Ok(owners)
}

/// Companies registered at the address, and whether there were too many to read.
fn companies(client: &Client, place: &Place) -> Result<(Vec<Owner>, bool), String> {
    // The register looks for exact words, and both "5th" and "Fifth" are common.
    let mut roads = BTreeSet::from([place.road.to_lowercase()]);
    for (name, short) in ORDINALS {
        for road in roads.clone() {
            let swap = |from: &str, to: &str| {
                road.split(' ')
                    .map(|word| if word == from { to } else { word })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            roads.insert(swap(short, name));
            roads.insert(swap(name, short));
        }
    }
    let (mut owners, mut cut) = (Vec::<Owner>::new(), false);
    for road in roads {
        let answer = fetch(
            client
                .get("https://api.gleif.org/api/v1/lei-records")
                .query(&[
                    (
                        "filter[entity.addresses]",
                        format!("{} {road} {}", place.number, place.postcode).as_str(),
                    ),
                    ("page[size]", &COMPANY_LIMIT.to_string()),
                ]),
        )?;
        let (found, more) = read_companies(&answer, place)?;
        cut |= more;
        for owner in found {
            if !owners.iter().any(|other| other.url == owner.url) {
                owners.push(owner);
            }
        }
    }
    owners.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((owners, cut))
}

fn read_companies(answer: &Value, place: &Place) -> Result<(Vec<Owner>, bool), String> {
    let records = answer["data"].as_array().ok_or(UNREADABLE)?;
    let total = answer["meta"]["pagination"]["total"].as_u64();
    let same_postcode =
        |postcode: &str| !place.postcode.is_empty() && postcode.starts_with(&place.postcode);
    let here = |address: &Value| {
        let lines: Vec<_> = address["addressLines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        text(address, "country").eq_ignore_ascii_case(&place.country_code)
            // Towns in different states share names and streets.
            && (same_postcode(text(address, "postalCode"))
                || (text(address, "city").eq_ignore_ascii_case(&place.city)
                    && !place.region_code.is_empty()
                    && text(address, "region") == place.region_code))
            && place.mentioned_in(&lines.join(" "))
    };
    let owners = records
        .iter()
        .filter_map(|record| {
            let entity = &record["attributes"]["entity"];
            let name = text(&entity["legalName"], "name");
            if name.is_empty() {
                return None;
            }
            let what = match text(entity, "category") {
                "SOLE_PROPRIETOR" => "one-person business",
                _ => "company",
            };
            let about = match (
                here(&entity["headquartersAddress"]),
                here(&entity["legalAddress"]),
            ) {
                (true, _) => format!("{what} with its main office here"),
                (false, true) => format!("{what} registered here"),
                _ => return None,
            };
            let closed = if text(entity, "status") == "INACTIVE" {
                ", closed"
            } else {
                ""
            };
            Some(Owner {
                name: name.into(),
                about: format!("{about}{closed}"),
                url: format!("https://search.gleif.org/#/record/{}", text(record, "id")),
                source: COMPANIES.into(),
            })
        })
        .collect();
    Ok((owners, total.is_some_and(|total| total > COMPANY_LIMIT)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn result(name: &str, id: u64, address: Value, tags: Value) -> Value {
        json!({"osm_type":"node","osm_id":id,"lat":"1.5","lon":"2.5","category":"shop",
            "type":"bakery","name":name,"address":address,"extratags":tags})
    }

    fn address(number: &str, city: &str) -> Value {
        json!({"house_number":number,"road":"5th Avenue","city":city,"state":"Example State",
            "postcode":"00001","country":"United States","country_code":"us"})
    }

    #[test]
    fn everything_at_one_address_is_one_place() {
        let places = read_places(&json!([
            result(
                "Fixture Bakery",
                1,
                address("70", "Sampletown"),
                json!({"operator":"Fixture Ltd","wikidata":"Q1"})
            ),
            result(
                "Fixture Cafe",
                2,
                address("70", "Sampletown"),
                json!({"start_date":"1931","wikidata":"Q2} evil"})
            ),
            result(
                "5th Avenue",
                3,
                json!({"road":"5th Avenue","city":"Sampletown"}),
                Value::Null
            ),
            result("", 4, address("70", "Othertown"), Value::Null)
        ]))
        .unwrap();
        assert_eq!(places.len(), 2);
        assert_eq!(
            places[0].address,
            "70 5th Avenue, Sampletown, Example State 00001, United States"
        );
        assert_eq!(places[0].names.len(), 2);
        assert_eq!(places[0].names[0].about, "bakery, run by Fixture Ltd");
        assert_eq!(
            (places[0].built.as_str(), places[0].items.len()),
            ("1931", 1)
        );
        assert!(places[1].names.is_empty());
        assert!(read_places(&json!({"error":"no"})).is_err());
        assert!(read_places(&json!([])).unwrap().is_empty());
    }

    #[test]
    fn units_are_set_aside_without_breaking_names() {
        for (input, building, unit) in [
            (
                "70 Example St, Apt 4, Sampletown",
                "70 Example St, Sampletown",
                Some("Apt 4"),
            ),
            (
                "70 Example St #12B Sampletown",
                "70 Example St Sampletown",
                Some("#12B"),
            ),
            ("Flat 2, 70 Example Road", "70 Example Road", Some("Flat 2")),
            (
                "70 Example St, Miami, FL 00001",
                "70 Example St, Miami, FL 00001",
                None,
            ),
            (
                "9 Flat Rock Road, Ste. Genevieve",
                "9 Flat Rock Road, Ste. Genevieve",
                None,
            ),
        ] {
            let (rest, found) = split_unit(input);
            assert_eq!(
                (rest.as_str(), found.as_deref()),
                (building, unit),
                "{input}"
            );
        }
    }

    #[test]
    fn the_same_street_in_other_spellings_is_recognized() {
        let place = |number: &str, road: &str| Place {
            number: number.into(),
            road: road.into(),
            ..Place::default()
        };
        let avenue = place("350", "5th Avenue");
        for text in ["Visit us: 350 Fifth Ave.", "SUITE 2, 350 5TH AVENUE"] {
            assert!(avenue.mentioned_in(text), "{text}");
        }
        assert_eq!(short_ordinals("350 Fifth Avenue"), "350 5th Avenue");
        for text in ["1350 5th Avenue", "350 6th Avenue", "5th Avenue", "350"] {
            assert!(!avenue.mentioned_in(text), "{text}");
        }
        assert!(place("7", "Musterstraße").mentioned_in("Musterstr. 7, Musterstadt"));
        assert!(!place("", "5th Avenue").mentioned_in("5th Avenue"));
        for input in [
            "70 Example St, Apt 4, Sampletown",
            "Example St 70, Sampletown",
        ] {
            let typed = Place::typed(input);
            assert_eq!(
                (typed.number.as_str(), typed.road.as_str()),
                ("70", "Example St")
            );
            assert!(typed.mentioned_in("at 70 Example Street"));
        }
    }

    #[test]
    fn only_businesses_at_the_address_are_listed() {
        let place = read_places(&json!([result(
            "",
            1,
            address("70", "Sampletown"),
            Value::Null
        )]))
        .unwrap()
        .remove(0);
        let company = |id: &str, line: &str, category: &str| {
            let postcode = if id == "D" { "00002" } else { "00001" };
            let address = json!({"addressLines":[line],"city":"SAMPLETOWN","country":"US",
                "region":"US-XX","postalCode":postcode});
            json!({"id":id,"attributes":{"entity":{"legalName":{"name":format!("Fixture {id}")},
                "category":category,"status":"ACTIVE","legalAddress":address,"headquartersAddress":address}}})
        };
        let answer = json!({"meta":{"pagination":{"total":201}},"data":[
            company("A", "Floor 2, 70 Fifth Avenue", "GENERAL"),
            company("B", "71 Fifth Avenue", "GENERAL"),
            company("C", "70 Fifth Avenue", "SOLE_PROPRIETOR"),
            company("D", "70 Fifth Avenue", "GENERAL")]});
        let (owners, cut) = read_companies(&answer, &place).unwrap();
        assert_eq!(owners.len(), 2);
        assert_eq!(owners[0].name, "Fixture A");
        assert!(owners[1].about.starts_with("one-person business"));
        assert!(cut);
        // The same town in the same state may have several postal codes.
        let place = Place {
            region_code: "US-XX".into(),
            ..place
        };
        assert_eq!(read_companies(&answer, &place).unwrap().0.len(), 3);
        assert!(read_companies(&json!({"errors":[]}), &place).is_err());
    }

    #[test]
    fn owners_and_tenants_are_named_with_their_role() {
        let row = |role: &str| {
            json!({"item":{"value":"http://www.wikidata.org/entity/Q1"},"itemLabel":{"value":"Fixture Tower"},
                "role":{"value":role},"who":{"value":"http://www.wikidata.org/entity/Q2"},"whoLabel":{"value":"Fixture Trust"}})
        };
        let owners =
            read_wikidata(&json!({"results":{"bindings":[row("owner"), row("operator")]}}))
                .unwrap();
        assert_eq!(owners.len(), 1);
        assert_eq!(
            owners[0].about,
            "owner of Fixture Tower, operator of Fixture Tower"
        );
    }

    #[test]
    fn a_map_that_gives_no_answer_keeps_the_earlier_place() {
        let mut old = Report {
            place: Place {
                address: "70 Example Street".into(),
                kind: "office".into(),
                ..Place::default()
            },
            ..Report::default()
        };
        old.listing.known.push(STREET_MAP.into());
        let new = Report::unreachable("70 Example Street", "Could not connect".into()).renew(&old);
        assert_eq!(new.place.kind, "office");
        assert_eq!(new.listing.changes, Some(Vec::new()));
        let text = json!(new).to_string();
        assert_eq!(serde_json::from_str::<Report>(&text).unwrap(), new);
    }

    #[test]
    #[ignore = "asks the real public sources about a public building"]
    fn live_sources_know_a_public_building() {
        let place = find("350 5th Ave, New York, NY 10118").unwrap().remove(0);
        let report = examine(place);
        println!("{report:#?}");
        assert!(report.listing.failed.is_empty());
        assert!(
            report
                .listing
                .owners
                .iter()
                .any(|owner| owner.source == COMPANIES)
        );
    }
}
