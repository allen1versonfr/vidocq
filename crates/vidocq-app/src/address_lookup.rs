//! Finds an address on the map and asks public sources who is there.

use std::{collections::BTreeSet, sync::LazyLock, thread, time::Duration};

use regex::Regex;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    address::valid_us_zip,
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
    /// The map only knows the street. The house number is the one that was typed.
    pub unmapped: bool,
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

/// Street words as they are written in full and on letters.
const STREET_WORDS: [(&str, &str); 14] = [
    ("Street", "St"),
    ("Avenue", "Ave"),
    ("Road", "Rd"),
    ("Boulevard", "Blvd"),
    ("Drive", "Dr"),
    ("Lane", "Ln"),
    ("Court", "Ct"),
    ("Place", "Pl"),
    ("Square", "Sq"),
    ("Parkway", "Pkwy"),
    ("Highway", "Hwy"),
    ("Circle", "Cir"),
    ("Terrace", "Ter"),
    ("Trail", "Trl"),
];
/// Words that end a street name and have no usual short form.
const STREET_ENDS: [&str; 3] = ["Way", "Broadway", "Loop"];
const DIRECTIONS: [(&str, &str); 8] = [
    ("North", "N"),
    ("South", "S"),
    ("East", "E"),
    ("West", "W"),
    ("Northeast", "NE"),
    ("Northwest", "NW"),
    ("Southeast", "SE"),
    ("Southwest", "SW"),
];

fn is_either(word: &str, (long, short): (&str, &str)) -> bool {
    let word = word.trim_end_matches('.');
    word.eq_ignore_ascii_case(long) || word.eq_ignore_ascii_case(short)
}

fn is_direction(word: &str) -> bool {
    DIRECTIONS.iter().any(|pair| is_either(word, *pair))
}

/// Whether an address may be meant, going by a word such as "Ave".
pub fn is_street_word(word: &str) -> bool {
    STREET_WORDS.iter().any(|pair| is_either(word, *pair))
        || STREET_ENDS.iter().any(|end| word.eq_ignore_ascii_case(end))
}

/// How many words the street at the start takes, such as 4 for "1428 S Main St, Joplin".
fn street_length(words: &[&str]) -> Option<usize> {
    let number = words.first()?;
    let number = number
        .strip_suffix(|letter: char| letter.is_ascii_alphabetic())
        .unwrap_or(number);
    let is_number = |part: &str| {
        (1..=6).contains(&part.len()) && part.bytes().all(|letter| letter.is_ascii_digit())
    };
    if !number.split('-').all(is_number) || number.split('-').count() > 2 {
        return None;
    }
    let mut length = None;
    for (index, word) in words.iter().enumerate().skip(1).take(6) {
        let bare = word.trim_end_matches([',', '.']);
        let ordinal =
            bare.starts_with(|c: char| c.is_ascii_digit()) && bare.ends_with(char::is_alphabetic);
        if !bare.starts_with(char::is_uppercase) && !ordinal {
            break;
        }
        // "2 Court" is no street, "2 Broadway" is.
        if (index > 1 && is_street_word(bare)) || bare.eq_ignore_ascii_case("broadway") {
            length = Some(index + 1);
        }
        if word.ends_with(',') {
            break;
        }
    }
    length
}

/// Every address in a text that is written the American way, such as "1428 S Main St, Joplin,
/// MO 64801". Others can't be told from normal text.
pub fn written_in(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for part in text.split(['\n', '\t', ';', '|', '(', ')', '•', '·']) {
        let words: Vec<_> = part.split_whitespace().collect();
        let mut at = 0;
        while at < words.len() {
            let Some(street) = street_length(&words[at..]) else {
                at += 1;
                continue;
            };
            let mut end = at + street;
            let mut state = false;
            while end < words.len() && street_length(&words[end..]).is_none() {
                let word = words[end].trim_end_matches([',', '.']);
                let digit = word.contains(|letter: char| letter.is_ascii_digit());
                let postal = valid_us_zip(word);
                let belongs = if state {
                    // Also the two halves of "M5V 2T6".
                    postal || (digit && word.len() <= 4 && word.contains(char::is_alphabetic))
                } else {
                    postal
                        || (digit && word.len() <= 6)
                        || word.starts_with(char::is_uppercase)
                        || word.starts_with('#')
                        || ["apt", "unit", "suite", "ste"].contains(&word)
                };
                if !belongs || word.ends_with(':') {
                    break;
                }
                state |= word.len() == 2
                    && word.bytes().all(|letter| letter.is_ascii_uppercase())
                    && !is_direction(word);
                end += 1;
                if postal {
                    break;
                }
            }
            let address = words[at..end].join(" ");
            found.push(address.trim_end_matches([',', '.']).to_owned());
            at = end;
        }
    }
    found
}

/// "South Main Street" as "S Main St", or the other way round.
fn respell(road: &str, long: bool) -> String {
    let parts: Vec<_> = road.split_whitespace().collect();
    let pick = |(full, short): (&str, &str)| if long { full } else { short }.to_owned();
    let last = parts.len().saturating_sub(1);
    let turned = |index: usize| (index == 0 && last > 1) || (index == last && last > 1);
    let end = if last > 1 && is_direction(parts[last]) {
        last - 1
    } else {
        last
    };
    parts
        .iter()
        .enumerate()
        .map(|(index, word)| {
            let list: &[_] = if index == end && index > 0 {
                &STREET_WORDS
            } else if turned(index) {
                &DIRECTIONS
            } else {
                &[]
            };
            let known = list.iter().find(|pair| is_either(word, **pair));
            known.map_or_else(|| (*word).to_owned(), |pair| pick(*pair))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// "Main St Joplin MO", typed without a comma, as the street and the rest.
fn split_town(road: &str) -> (&str, &str) {
    let mut end = 0;
    let mut found = false;
    for (index, word) in road.split(' ').enumerate() {
        if found && !is_direction(word) {
            return (road[..end].trim(), road[end..].trim());
        }
        end += word.len() + 1;
        let bare = word.trim_end_matches('.');
        found |= index > 0
            && (STREET_WORDS.iter().any(|pair| is_either(word, *pair))
                || STREET_ENDS.iter().any(|end| bare.eq_ignore_ascii_case(end)));
        end = end.min(road.len());
    }
    (road, "")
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

    /// Whether a web page is about this address. Many leave out or add the North of a street.
    pub fn shown_in(&self, text: &str) -> bool {
        if self.number.is_empty() || self.road.is_empty() {
            return false;
        }
        if self.mentioned_in(text) {
            return true;
        }
        let compass = |word: &String| ["north", "south", "east", "west"].contains(&word.as_str());
        let (number, road, text) = (words(&self.number), words(&self.road), words(text));
        let bare = match road.split_first() {
            Some((first, rest)) if compass(first) && rest.len() > 1 => rest,
            _ => &road[..],
        };
        let has_compass = bare.len() < road.len();
        text.windows(number.len()).enumerate().any(|(at, part)| {
            let after = &text[at + number.len()..];
            let after = match after.split_first() {
                // North and South Main Street are two streets.
                Some((first, rest)) if compass(first) && !has_compass => rest,
                _ => after,
            };
            part == number && after.starts_with(bare)
        })
    }

    /// Everything after the street, such as "Joplin, MO 64801".
    fn town(&self) -> String {
        if !self.city.is_empty() {
            let state = self.region_code.strip_prefix("US-").unwrap_or_default();
            return format!("{} {state}", self.city).trim().to_owned();
        }
        let street = format!("{} {}", self.number, self.road);
        let rest = match self.address.strip_prefix(street.trim()) {
            Some(rest) => rest,
            None => self.address.split_once(',').map_or("", |(_, rest)| rest),
        };
        rest.replace([',', '"'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn in_town(&self, text: &str) -> bool {
        let (city, text) = (words(&self.city), words(text));
        !city.is_empty() && text.windows(city.len()).any(|part| part == city)
    }

    /// What to ask search engines. Websites write "1428 S Main St, Joplin, MO", and hardly
    /// ever the long line of the map.
    pub fn queries(&self, unit: Option<&str>) -> Vec<String> {
        if self.number.is_empty() || self.road.is_empty() {
            return vec![self.address.replace('"', " ")];
        }
        let town = self.town();
        let road = self.road.replace('"', " ");
        let write = |road: &str| self.street(road);
        let (short, long) = (write(&respell(&road, false)), write(&respell(&road, true)));
        let mut queries = vec![
            format!("\"{short}\" {town}"),
            format!("\"{long}\" {town}"),
            format!("{short}, {town} {}", self.postcode),
        ];
        if let Some(unit) = unit {
            let unit = unit.replace('"', " ");
            queries.insert(0, format!("\"{short}\" \"{unit}\" {town}"));
        }
        let mut seen = BTreeSet::new();
        queries
            .into_iter()
            .map(|query| query.trim().trim_end_matches(',').to_owned())
            .filter(|query| seen.insert(query.to_lowercase()))
            .collect()
    }

    /// An address that the map doesn't know.
    pub fn typed(input: &str) -> Self {
        let (address, _) = split_unit(input);
        let street = address.split(',').next().unwrap_or_default().trim();
        // "5th Avenue" is a street without a house number.
        let ordinal = |word: &str| {
            let word = word.to_lowercase();
            ["st", "nd", "rd", "th"].iter().any(|end| {
                word.strip_suffix(end)
                    .is_some_and(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
            })
        };
        let is_number =
            |word: &str| word.starts_with(|c: char| c.is_ascii_digit()) && !ordinal(word);
        let (number, road) = match (street.split_once(' '), street.rsplit_once(' ')) {
            (Some((first, rest)), _) if is_number(first) => (first, rest),
            (_, Some((rest, last))) if is_number(last) => (last, rest),
            _ => ("", street),
        };
        let road = if address.contains(',') {
            road
        } else {
            split_town(road).0
        };
        Self {
            number: number.into(),
            road: road.into(),
            address,
            ..Self::default()
        }
    }

    /// The street with the house number where this country writes it.
    fn street(&self, road: &str) -> String {
        match self.country_code.as_str() {
            _ if self.number.is_empty() => road.to_owned(),
            // Countries that write the house number last.
            "de" | "at" | "ch" | "nl" | "be" | "dk" | "se" | "no" | "fi" | "pl" | "cz" | "it"
            | "es" | "pt" | "br" | "mx" | "ar" | "gr" | "ro" | "hu" | "sk" | "si" | "hr" => {
                format!("{road} {}", self.number)
            }
            _ => format!("{} {road}", self.number),
        }
    }

    fn line(&self) -> String {
        let street = self.street(&self.road);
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
    if !vague {
        return Ok(places);
    }
    if short == building {
        return Ok(put_number_back(places, &building));
    }
    // The map allows one question per second.
    thread::sleep(Duration::from_millis(1100));
    let better = ask_map(&client, &short)?;
    let places = if better.is_empty() { places } else { better };
    Ok(put_number_back(places, &building))
}

/// The map knows most streets but not every house. The number that was typed must not get
/// lost, or everything after this would be about the whole street.
fn put_number_back(places: Vec<Place>, input: &str) -> Vec<Place> {
    let number = Place::typed(input).number;
    let mut kept: Vec<Place> = Vec::new();
    for mut place in places {
        if place.number.is_empty() && !number.is_empty() && place.kind == "street" {
            place.number.clone_from(&number);
            place.unmapped = true;
            // These are about some part of the street, not about the house.
            place.kind.clear();
            place.position.clear();
            place.area.clear();
            if !input.contains(&place.postcode) {
                place.postcode.clear();
            }
            place.address = place.line();
        }
        if !kept.iter().any(|other| other.address == place.address) {
            kept.push(place);
        }
    }
    kept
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

/// Organizations and people connected to the building, now or in the past.
fn wikidata(client: &Client, items: &[String]) -> Result<Vec<Owner>, String> {
    let items: Vec<_> = items.iter().map(|id| format!("wd:{id}")).collect();
    let query = format!(
        "SELECT DISTINCT ?item ?itemLabel ?role ?who ?whoLabel ?until WHERE {{ \
         VALUES ?item {{ {} }} VALUES (?property ?value ?role) {{ \
         (p:P127 ps:P127 \"owner\") (p:P137 ps:P137 \"operator\") (p:P466 ps:P466 \"tenant\") }} \
         ?item ?property ?fact. ?fact ?value ?who. OPTIONAL {{ ?fact pq:P582 ?until }} \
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
        let mut about = format!("{} of {}", of("role"), of("itemLabel"));
        if row["until"].is_object() {
            // "2009-05-01T00:00:00Z", or no date when only the end itself is known.
            let year = of("until")
                .get(..4)
                .filter(|year| year.parse::<u16>().is_ok());
            about = match year {
                Some(year) => format!("former {about} (until {year})"),
                None => format!("former {about}"),
            };
        }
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

    #[test]
    fn addresses_are_read_from_text() {
        for (text, expected) in [
            (
                "Lives at 1428 S Main St, Apt 4, Joplin, MO 64801 since 2019",
                &["1428 S Main St, Apt 4, Joplin, MO 64801"][..],
            ),
            (
                "12 OAK ST NW, NEW YORK, NY 10001-1234, 14B 5th Ave., Sampletown, MO (2010)",
                &[
                    "12 OAK ST NW, NEW YORK, NY 10001-1234",
                    "14B 5th Ave., Sampletown, MO",
                ],
            ),
            (
                "7 St James Ct, Toronto, ON M5V 2T6 Phone 202-555-0100",
                &["7 St James Ct, Toronto, ON M5V 2T6"],
            ),
            ("2 Broadway, Sampletown", &["2 Broadway, Sampletown"]),
            ("34 people live on Main Street", &[]),
            ("2 Court Records, 10 years, Jane Lane", &[]),
            ("", &[]),
        ] {
            assert_eq!(written_in(text), expected, "{text}");
        }
    }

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
        for (input, number, road) in [
            ("5th Avenue, Sampletown", "", "5th Avenue"),
            ("5th Avenue 350, Sampletown", "350", "5th Avenue"),
            ("12B 5th Avenue, Sampletown", "12B", "5th Avenue"),
        ] {
            let typed = Place::typed(input);
            assert_eq!((typed.number.as_str(), typed.road.as_str()), (number, road));
        }
    }

    #[test]
    fn a_house_the_map_does_not_know_keeps_its_number() {
        let street = |road: &str, id: u64, postcode: &str| {
            json!({"osm_type":"way","osm_id":id,"lat":"1","lon":"2","category":"highway",
                "type":"residential","name":road,"extratags":null,"address":{"road":road,
                "city":"Sampletown","state":"Example State","ISO3166-2-lvl4":"US-XX",
                "postcode":postcode,"country":"United States","country_code":"us"}})
        };
        let places = read_places(&json!([
            street("South Main Street", 1, "00001"),
            street("South Main Street", 2, "00002"),
            street("North Main Street", 3, "00001"),
        ]))
        .unwrap();
        let found = put_number_back(places.clone(), "1428 Main St, Sampletown");
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0].address,
            "1428 South Main Street, Sampletown, Example State, United States"
        );
        assert!(found[0].unmapped);
        // Asking for a whole street still means the street.
        let whole = put_number_back(places, "Main St, Sampletown");
        assert!(whole.iter().all(|place| place.number.is_empty()));
        assert_eq!(
            found[0].queries(Some("Apt 4")),
            [
                "\"1428 S Main St\" \"Apt 4\" Sampletown XX",
                "\"1428 S Main St\" Sampletown XX",
                "\"1428 South Main Street\" Sampletown XX",
                "1428 S Main St, Sampletown XX"
            ]
        );
    }

    #[test]
    fn typed_addresses_are_asked_the_way_websites_write_them() {
        let queries = |input: &str| Place::typed(input).queries(None);
        let expected = [
            "\"1500 N Example Rd\" Sampletown MO",
            "\"1500 North Example Road\" Sampletown MO",
            "1500 N Example Rd, Sampletown MO",
        ];
        for input in [
            "1500 N Example Rd Sampletown MO",
            "1500 N Example Rd, Sampletown, MO",
        ] {
            assert_eq!(queries(input), expected, "{input}");
        }
        assert_eq!(respell("St Marks Place", false), "St Marks Pl");
        assert_eq!(respell("Example Street Southeast", false), "Example St SE");
        assert_eq!(respell("North Street", false), "North St");
        assert_eq!(
            queries("Example Tower Sampletown"),
            ["Example Tower Sampletown"]
        );
    }

    #[test]
    fn pages_about_the_address_are_recognized_also_by_their_link() {
        let place = Place {
            number: "1428".into(),
            road: "South Main Street".into(),
            city: "Sampletown".into(),
            ..Place::default()
        };
        for text in [
            "1428 S. Main St",
            "1428 Main Street",
            "https://homes.example/1428-s-main-st-sampletown-xx",
        ] {
            assert!(place.shown_in(text), "{text}");
        }
        for text in ["1428 N Main St", "11428 S Main St", "1428 Maple St"] {
            assert!(!place.shown_in(text), "{text}");
        }
        let place = Place {
            road: "Main Street".into(),
            ..place
        };
        assert!(place.shown_in("1428 S Main St"));
        assert!(place.in_town("Sampletown, XX") && !place.in_town("Othertown"));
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
        let mut past = row("owner");
        past["until"] = json!({"value":"2009-05-01T00:00:00Z"});
        let owners = read_wikidata(&json!({"results":{"bindings":[past]}})).unwrap();
        assert_eq!(
            owners[0].about,
            "former owner of Fixture Tower (until 2009)"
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
