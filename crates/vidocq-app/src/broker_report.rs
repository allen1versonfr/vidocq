//! Reads the names, numbers and addresses out of a report from a people-search site, pasted
//! as JSON or as plain text, or taken from a shared Google Doc.

use std::{collections::HashMap, io::Read, sync::LazyLock};

use regex::Regex;
use reqwest::{Url, header::LOCATION};
use serde_json::{Value, json};

use crate::{address_lookup, app_log, leads, name_page, phone, search_box, sources};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Name,
    Phone,
    Email,
    Address,
    Relative,
}

impl Kind {
    pub const ALL: [Self; 5] = [
        Self::Name,
        Self::Phone,
        Self::Email,
        Self::Address,
        Self::Relative,
    ];

    pub fn heading(self) -> &'static str {
        match self {
            Self::Name => "Names",
            Self::Phone => "Phones",
            Self::Email => "Emails",
            Self::Address => "Addresses",
            Self::Relative => "Relatives",
        }
    }

    fn counted(self) -> (&'static str, &'static str) {
        match self {
            Self::Name => ("name", "names"),
            Self::Phone => ("phone", "phones"),
            Self::Email => ("email", "emails"),
            Self::Address => ("address", "addresses"),
            Self::Relative => ("relative", "relatives"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Fact {
    pub kind: Kind,
    pub text: String,
    /// Where the report says it, such as "relatives, John Doe, phones". Often more than once.
    pub from: Vec<String>,
}

/// What a key or heading says about what follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Topic {
    Name,
    Phone,
    Email,
    Address,
    Relative,
    /// A company, school, city or the like, whose name is not one of a person.
    Other,
}

const RELATIVES: &str = "relative relatives related associate associates associated family spouse spouses husband \
    wife partner partners parent parents mother father sibling siblings brother brothers \
    sister sisters child children son sons daughter daughters roommate roommates neighbor \
    neighbors neighbour neighbours housemate housemates";
/// What a heading about relatives can end with. "Relatives count" and "associated companies"
/// name nobody.
const PEOPLE: &str = "members member people persons names name list to";
const NAMES: &str = "name names fullname aka akas alias aliases";
const NAME_KINDS: &str = "full display legal real maiden married previous former other possible known primary \
    current person owner also as and or all";
const PHONES: &str = "phone phones telephone telephones tel mobile mobiles cell cellphone landline landlines \
    wireless fax";
const EMAILS: &str = "email emails mail";
const ADDRESSES: &str = "address addresses residence residences location locations";
const OTHERS: &str = "company companies employer employers employment job jobs work workplace education school \
    schools college colleges university universities business businesses organization \
    organizations organisation organisations city cities state county country street carrier \
    provider source sources site website websites domain domains social property properties \
    vehicle vehicles court criminal bankruptcies licenses product ip mac";
/// Other words in headings. A line of only such words is a heading and not a name.
const HEADING_WORDS: &str = "past history information info details contact number numbers likely potential record \
    records report background results last recent home public media view show more profile";

/// The words of a key or heading: "phoneNumbers" and "phone_numbers" are the same.
fn words(key: &str) -> Vec<String> {
    let mut spaced = String::new();
    let mut small = false;
    for letter in key.chars() {
        if small && letter.is_uppercase() {
            spaced.push(' ');
        }
        small = letter.is_lowercase();
        spaced.push(letter);
    }
    spaced
        .to_lowercase()
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a word is in one of the lists above.
fn listed(list: &str, word: &str) -> bool {
    list.split(' ').any(|known| known == word)
}

fn topic(words: &[String]) -> Option<Topic> {
    let has = |list: &str| words.iter().any(|word| listed(list, word));
    // "Address 2" is about an address.
    let last = words
        .iter()
        .rev()
        .find(|word| !word.bytes().all(|letter| letter.is_ascii_digit()))?
        .as_str();
    if has(EMAILS) {
        Some(Topic::Email)
    } else if has(PHONES) {
        Some(Topic::Phone)
    } else if listed(ADDRESSES, last) && !has("ip mac web") {
        Some(Topic::Address)
    } else if has(RELATIVES)
        && (listed(RELATIVES, last) || listed(PEOPLE, last))
        && words != ["family", "name"]
    {
        Some(Topic::Relative)
    } else if words == ["also", "known", "as"]
        || (listed(NAMES, last)
            && words
                .iter()
                .all(|word| listed(NAMES, word) || listed(NAME_KINDS, word)))
    {
        Some(Topic::Name)
    } else {
        has(OTHERS).then_some(Topic::Other)
    }
}

fn is_heading(words: &[String]) -> bool {
    let lists = [
        RELATIVES,
        PEOPLE,
        NAMES,
        NAME_KINDS,
        PHONES,
        EMAILS,
        ADDRESSES,
        OTHERS,
        HEADING_WORDS,
    ];
    let known = |word: &String| lists.iter().any(|list| listed(list, word));
    !words.is_empty() && words.iter().all(known)
}

fn has_digit(text: &str) -> bool {
    text.contains(|letter: char| letter.is_ascii_digit())
}

/// The names in a text that is said to hold names. Records often write "Doe, Jane A.".
fn names_in(text: &str) -> Vec<String> {
    text.lines()
        .flat_map(|line| {
            if let Some((last, first)) = line.split_once(',') {
                let first: Vec<_> = first.split_whitespace().collect();
                let initial = |word: &str| word.trim_end_matches('.').chars().count() == 1;
                let flipped = match first.as_slice() {
                    [_] => true,
                    [_, middle] => initial(middle),
                    _ => false,
                };
                if flipped && last.split_whitespace().count() == 1 {
                    return name_page::listed(&format!("{} {last}", first.join(" ")));
                }
            }
            name_page::listed(line)
        })
        .collect()
}

/// Where in the JSON a value is.
#[derive(Clone, Default)]
struct At {
    from: Vec<String>,
    key: Vec<String>,
    parent: Vec<String>,
    /// Below a key about relatives or phones.
    relative: bool,
    phone: bool,
}

impl At {
    fn said(&self) -> String {
        if self.from.is_empty() {
            "top of the report".into()
        } else {
            self.from.join(", ")
        }
    }
}

type Fields<'a> = [(Vec<String>, &'a Value)];

/// The first of these fields that has a text or number, and its place.
fn field(fields: &Fields, wanted: &[&str]) -> Option<(usize, String)> {
    wanted.iter().find_map(|wanted| {
        let place = fields.iter().position(|(key, _)| key.concat() == *wanted)?;
        let text = match fields[place].1 {
            Value::String(text) => text.trim().to_owned(),
            Value::Number(number) => number.to_string(),
            _ => return None,
        };
        (!text.is_empty()).then_some((place, text))
    })
}

/// A name that is split over fields.
fn split_name(fields: &Fields) -> Option<String> {
    let part = |wanted: &[&str]| field(fields, wanted).map(|(_, text)| text);
    let first = part(&["firstname", "first", "givenname", "given"])?;
    let last = part(&["lastname", "last", "surname", "familyname"])?;
    let middle = part(&["middlename", "middle", "middleinitial"]).unwrap_or_default();
    let name = format!("{first} {middle} {last}");
    // "first" and "last" can also be the days when something was seen.
    (!has_digit(&name)).then(|| name.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// An address that is split over fields, and the places of those fields.
fn split_address(fields: &Fields) -> Option<(String, Vec<usize>)> {
    let house = field(fields, &["housenumber", "streetnumber"]);
    let street = field(
        fields,
        &[
            "street",
            "streetaddress",
            "street1",
            "streetname",
            "addressline1",
            "addressline",
            "line1",
            "address1",
            "address",
        ],
    )?;
    if house.is_none() && !has_digit(&street.1) {
        return None;
    }
    let mut used = vec![street.0];
    let mut address = street.1;
    if let Some((place, house)) = house {
        used.push(place);
        if !address.starts_with(&house) {
            address = format!("{house} {address}");
        }
    }
    let mut add = |wanted: &[&str], before: &str| {
        let Some((place, mut text)) = field(fields, wanted) else {
            return;
        };
        used.push(place);
        // A postal code written as a number has lost the zeros at its start.
        if fields[place].1.is_number() && before == " " {
            text = format!("{text:0>5}");
        }
        // The street field often holds the whole address already.
        let known = words(&address);
        if !words(&text).iter().all(|word| known.contains(word)) {
            address = format!("{address}{before}{text}");
        }
    };
    add(&["unit", "apt", "apartment", "addressline2", "line2"], ", ");
    add(&["city", "town", "locality"], ", ");
    add(&["state", "statecode", "region", "province"], ", ");
    add(&["zip", "zipcode", "postalcode", "postcode", "postal"], " ");
    Some((address, used))
}

/// "Joplin, MO 64801" on a line of its own, below the street.
static TOWN_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\p{Lu}[\p{L} .'-]*,\s*(?:[A-Z]{2}|\p{Lu}[a-z]+(?: \p{Lu}[a-z]+)?)\s+\d{5}(?:-\d{4})?$",
    )
    .unwrap()
});

/// The lines with their number. A street and the town below it become one line.
fn lines(text: &str) -> Vec<(usize, String)> {
    let mut lines: Vec<(usize, String)> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line
            .trim_start_matches(|c: char| c.is_whitespace() || "•●○▪*-–".contains(c))
            .trim_end();
        if line.is_empty() {
            continue;
        }
        if TOWN_LINE.is_match(line)
            && let Some((_, above)) = lines.last_mut()
            && address_lookup::written_in(above)
                .last()
                .is_some_and(|street| above.trim_end_matches([',', '.']).ends_with(street))
            && !above.split_whitespace().any(crate::address::valid_us_zip)
        {
            *above = format!("{}, {line}", above.trim_end_matches(','));
            continue;
        }
        lines.push((index + 1, line.to_owned()));
    }
    lines
}

/// "Phone: 202-555-0100" as the words before the colon and the rest.
fn split_label(line: &str) -> Option<(&str, &str)> {
    let (label, rest) = line.split_once([':', '\t'])?;
    let fits = (1..=6).contains(&label.split_whitespace().count())
        && !has_digit(label)
        && !label.contains('@')
        && !rest.starts_with("//");
    fits.then(|| (label.trim(), rest.trim()))
}

#[derive(Debug, Default)]
pub struct Report {
    pub facts: Vec<Fact>,
    /// The place of each fact, by its kind and its text without capitals and punctuation.
    places: HashMap<(Kind, String), usize>,
    /// It starts like JSON but can't be read as such.
    pub damaged: bool,
}

impl Report {
    /// `region` is the country of phone numbers without a code.
    pub fn read(text: &str, region: &str) -> Self {
        // Google puts an invisible mark at the start.
        let text = text.trim_start_matches('\u{feff}').trim();
        let mut report = Self::default();
        if text.starts_with(['{', '[']) {
            match serde_json::from_str::<Value>(text) {
                Ok(value) => {
                    report.walk(&value, &At::default(), region);
                    return report;
                }
                Err(_) => report.damaged = true,
            }
        }
        report.read_text(text, region);
        report
    }

    fn add(&mut self, kind: Kind, text: &str, from: &str) {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let key = match kind {
            Kind::Name | Kind::Relative | Kind::Address => words(&text.to_lowercase()).join(" "),
            // "a.b@example.org" and "a-b@example.org" are two addresses.
            Kind::Phone | Kind::Email => text.to_lowercase(),
        };
        let place = *self.places.entry((kind, key)).or_insert(self.facts.len());
        if place == self.facts.len() {
            self.facts.push(Fact {
                kind,
                text,
                from: Vec::new(),
            });
        }
        let known = &mut self.facts[place].from;
        if !known.iter().any(|known| known == from) {
            known.push(from.into());
        }
    }

    /// Adds what can be told by its looks alone. Returns whether there were phone numbers or
    /// emails, and whether there were addresses.
    fn add_shaped(&mut self, text: &str, region: &str, phone: bool, from: &str) -> (bool, bool) {
        let phones = phone::written_in(text, region, phone);
        for facts in &phones {
            self.add(Kind::Phone, &facts.international, from);
        }
        let mut contact = !phones.is_empty();
        for email in leads::emails(text) {
            self.add(Kind::Email, email, from);
            contact = true;
        }
        let addresses = address_lookup::written_in(text);
        for address in &addresses {
            self.add(Kind::Address, address, from);
        }
        (contact, !addresses.is_empty())
    }

    fn walk(&mut self, value: &Value, at: &At, region: &str) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| self.walk(item, at, region)),
            Value::Object(fields) => {
                let fields: Vec<_> = fields
                    .iter()
                    .map(|(key, value)| (words(key), value))
                    .collect();
                let people = if at.relative {
                    Kind::Relative
                } else {
                    Kind::Name
                };
                let split = split_name(&fields);
                if let Some(name) = &split {
                    self.add(people, name, &at.said());
                }
                let mut used = Vec::new();
                if let Some((address, places)) = split_address(&fields) {
                    self.add(Kind::Address, &address, &at.said());
                    used = places;
                }
                // What is known about a relative must not look like it is about the person.
                let whose = split
                    .or_else(|| field(&fields, &["name", "fullname"]).map(|(_, name)| name))
                    .filter(|_| at.relative);
                for (place, (key, value)) in fields.into_iter().enumerate() {
                    if used.contains(&place) {
                        continue;
                    }
                    let topic = topic(&key);
                    let mut from = at.from.clone();
                    if topic != Some(Topic::Name) {
                        from.extend(whose.clone());
                    }
                    // "relatives" says as much as "relatives, name".
                    if key != ["name"] || from.is_empty() {
                        from.push(key.join(" "));
                    }
                    let below = At {
                        from,
                        relative: at.relative || topic == Some(Topic::Relative),
                        phone: (at.phone || topic == Some(Topic::Phone))
                            && !key.contains(&"id".to_owned()),
                        parent: at.key.clone(),
                        key,
                    };
                    self.walk(value, &below, region);
                }
            }
            Value::String(text) => self.leaf(text, at, region),
            Value::Number(number) if at.phone => self.leaf(&number.to_string(), at, region),
            _ => {}
        }
    }

    fn leaf(&mut self, text: &str, at: &At, region: &str) {
        let from = at.said();
        let (contact, address) = self.add_shaped(text, region, at.phone, &from);
        match topic(&at.key) {
            Some(Topic::Address)
                if !contact
                    && !address
                    && text.trim().contains([' ', ','])
                    && text.contains(char::is_alphabetic) =>
            {
                self.add(Kind::Address, text, &from);
            }
            Some(topic @ (Topic::Name | Topic::Relative)) => {
                // The name of a school or a city.
                if at.key == ["name"]
                    && matches!(self::topic(&at.parent), Some(Topic::Other | Topic::Address))
                {
                    return;
                }
                let mut names = names_in(text);
                let plain = text
                    .chars()
                    .all(|letter| letter.is_alphabetic() || " .'’-".contains(letter));
                if names.is_empty() && plain && text.split_whitespace().count() > 1 {
                    names.push(text.to_owned());
                }
                let relative = at.relative || topic == Topic::Relative;
                let kind = if relative { Kind::Relative } else { Kind::Name };
                for name in names {
                    self.add(kind, &name, &from);
                }
            }
            _ => {}
        }
    }

    fn read_text(&mut self, text: &str, region: &str) {
        let mut section: Option<(Topic, String)> = None;
        for (index, (number, line)) in lines(text).into_iter().enumerate() {
            let label = split_label(&line);
            let (title, rest) = label.unwrap_or((&line, ""));
            // Headings often end with a count, such as "Relatives (3)" or "Relatives: 3".
            let bare_count = !rest.contains(char::is_alphabetic)
                && line.chars().filter(char::is_ascii_digit).count() < 7;
            let mut heading = words(title);
            heading.retain(|word| !has_digit(word));
            if bare_count && (label.is_some() || is_heading(&heading)) {
                // "Brother" below a relative says who that is, and more relatives can follow.
                let one = heading.len() == 1 && !heading[0].ends_with('s');
                let inside = matches!(&section, Some((Topic::Relative, _)));
                if let Some(topic) = topic(&heading)
                    && !(topic == Topic::Relative && one && inside)
                {
                    section = Some((topic, heading.join(" ")));
                }
                if label.is_none() || topic(&heading).is_some() {
                    continue;
                }
            }

            let named = label.and_then(|(title, _)| topic(&words(title)));
            let current = section.as_ref().map(|(topic, _)| *topic);
            let topic = match (named, current) {
                (Some(Topic::Name), Some(Topic::Relative)) => Some(Topic::Relative),
                (Some(named), _) => Some(named),
                (None, current) => current,
            };
            let from = match (&section, named) {
                (Some((_, section)), Some(_)) => format!("{section}, {}", words(title).join(" ")),
                (Some((_, section)), None) => section.clone(),
                (None, Some(_)) => words(title).join(" "),
                (None, None) => format!("line {number}"),
            };
            let body = if named.is_some() { rest } else { &line };
            let phone = topic == Some(Topic::Phone);
            let (contact, address) = self.add_shaped(body, region, phone, &from);
            match topic {
                Some(Topic::Address)
                    if !contact
                        && !address
                        && body.contains(char::is_alphabetic)
                        && (body.contains(',') || (named.is_some() && body.contains(' '))) =>
                {
                    self.add(Kind::Address, body, &from);
                }
                Some(topic @ (Topic::Name | Topic::Relative)) => {
                    let mut names = match (named, label) {
                        // "John Doe: brother". The rest is about them.
                        (None, Some((title, _))) => title,
                        _ => body,
                    };
                    if address {
                        // A town can look like a name.
                        let end = names.find(|letter: char| letter.is_ascii_digit());
                        names = &names[..end.unwrap_or(names.len())];
                    }
                    let kind = if topic == Topic::Relative {
                        Kind::Relative
                    } else {
                        Kind::Name
                    };
                    for name in names_in(names) {
                        self.add(kind, &name, &from);
                    }
                }
                // Most reports start with the name, such as "Jane Doe, 34".
                None if index == 0 && label.is_none() && !address => {
                    if let [name] = names_in(&line).as_slice() {
                        self.add(Kind::Name, name, "first line");
                    }
                }
                _ => {}
            }
        }
    }

    pub fn of(&self, kind: Kind) -> impl Iterator<Item = &Fact> {
        self.facts.iter().filter(move |fact| fact.kind == kind)
    }

    pub fn summary(&self) -> String {
        let counts: Vec<_> = Kind::ALL
            .into_iter()
            .filter_map(|kind| {
                let (one, many) = kind.counted();
                search_box::count(self.of(kind).count(), one, many)
            })
            .collect();
        if counts.is_empty() {
            "No phone numbers, addresses or names found in that text.".into()
        } else {
            format!("Found {}.", counts.join(", "))
        }
    }

    pub fn to_json(&self) -> Value {
        let list = |kind| -> Vec<Value> {
            self.of(kind)
                .map(|fact| json!({"text": fact.text, "from": fact.from}))
                .collect()
        };
        json!({
            "names": list(Kind::Name),
            "phones": list(Kind::Phone),
            "emails": list(Kind::Email),
            "addresses": list(Kind::Address),
            "relatives": list(Kind::Relative),
        })
    }
}

/// Where Google hands out a document as plain text, or nothing when the link is not to one.
pub fn export_url(link: &str) -> Option<Url> {
    let link = link.trim();
    let url = if link.contains("://") {
        Url::parse(link)
    } else {
        Url::parse(&format!("https://{link}"))
    }
    .ok()?;
    if url.scheme() != "https" || url.host_str() != Some("docs.google.com") {
        return None;
    }
    // Somebody with several accounts gets /document/u/1/d/<id>.
    let mut parts = url.path_segments()?;
    if parts.next() != Some("document") {
        return None;
    }
    let id = parts.skip_while(|part| *part != "d").nth(1)?;
    let fits = id.len() >= 20
        && id
            .bytes()
            .all(|letter| letter.is_ascii_alphanumeric() || b"-_".contains(&letter));
    if !fits {
        return None;
    }
    Url::parse(&format!(
        "https://docs.google.com/document/d/{id}/export?format=txt"
    ))
    .ok()
}

const CLOSED: &str = "Google doesn't show this document to everyone. Set its sharing to \"Anyone with the link\", or paste its text below";
/// A document holds about a million characters of up to 4 bytes, so this fits every one.
const LARGEST: u64 = 8 * 1024 * 1024;

/// Google keeps the text on another server of its own. Anything else is the page to sign in.
fn holds_text(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str().is_some_and(|host| {
            host == "docs.google.com" || host.ends_with(".googleusercontent.com")
        })
}

fn load(mut url: Url) -> Result<String, String> {
    let client = sources::client()?;
    // Google sends the question on once. More often than a few times is a circle.
    for _ in 0..5 {
        let response = client.get(url.clone()).send().map_err(|error| {
            if error.is_timeout() {
                "Google took too long to answer. Try again, or paste the text below"
            } else {
                "Google could not be reached. Check your internet connection, or paste the text below"
            }
        })?;
        match response.status().as_u16() {
            200 => {}
            300..=399 => {
                url = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|place| url.join(place.to_str().ok()?).ok())
                    .filter(holds_text)
                    .ok_or(CLOSED)?;
                continue;
            }
            401 | 403 => return Err(CLOSED.into()),
            404 | 410 => {
                return Err(
                    "Google has no document at this link. Check it, or paste the text below".into(),
                );
            }
            429 | 500..=599 => {
                return Err(
                    "Google is too busy right now. Try again later, or paste the text below".into(),
                );
            }
            code => {
                return Err(format!(
                    "Google answered with error {code}. Paste the text below instead"
                ));
            }
        }
        let mut text = Vec::new();
        response.take(LARGEST + 1).read_to_end(&mut text).map_err(
            |_| "The document was cut off on the way. Try again, or paste the text below",
        )?;
        if text.len() as u64 > LARGEST {
            return Err("The document is larger than 8 MB. Paste its text below instead".into());
        }
        return Ok(String::from_utf8_lossy(&text)
            .trim_start_matches('\u{feff}')
            .to_owned());
    }
    Err("Google kept sending Vidocq on to other pages. Paste the text below instead".into())
}

/// Loads the text of a shared document. `url` comes from `export_url`.
pub fn fetch(url: Url) -> Result<String, String> {
    let text = load(url);
    // The log must not say which document it was.
    app_log::note(match &text {
        Ok(_) => "Google Doc: loaded".into(),
        Err(problem) => format!("Google Doc: {problem}"),
    });
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(report: &Report, kind: Kind) -> Vec<(&str, String)> {
        report
            .of(kind)
            .map(|fact| (fact.text.as_str(), fact.from.join(" + ")))
            .collect()
    }

    fn texts(report: &Report, kind: Kind) -> Vec<&str> {
        report.of(kind).map(|fact| fact.text.as_str()).collect()
    }

    #[test]
    fn a_nested_people_search_report_is_read() {
        let report = Report::read(
            &json!({"results": [{
                "id": 2025550199_u64,
                "firstSeen": "2019-01-02 10:30",
                "names": [{"first": "Jane", "middle": "A", "last": "Doe"}],
                "akas": ["Jane Smith"],
                "phoneNumbers": [
                    {"number": "(202) 555-0100", "type": "Wireless", "lastSeen": "2020-05-12"},
                    {"number": 2025550101_u64, "carrier": {"name": "Fixture Mobile"}}
                ],
                "emailAddresses": ["jane@example.org", "j***@example.org"],
                "addresses": [
                    {"street": "1428 S Main St", "city": "Joplin", "state": "MO", "zip": 1234},
                    {"fullAddress": "Beispielweg 5, Berlin"}
                ],
                "employers": [{"name": "Example Orchard"}],
                "relatives": [{
                    "name": "John Doe", "relationship": "Half Brother", "age": 61,
                    "phones": ["202-555-0102", "202-555-0100"]
                }],
                "associates": ["Roe, Mary B."],
                "summary": {"relativesCount": "3"}
            }]})
            .to_string(),
            "US",
        );
        assert!(!report.damaged);
        assert_eq!(
            list(&report, Kind::Name),
            [
                ("Jane Smith", "results, akas".to_owned()),
                ("Jane A Doe", "results, names".to_owned()),
            ]
        );
        assert_eq!(
            list(&report, Kind::Phone),
            [
                (
                    "+1 202-555-0100",
                    "results, phone numbers, number + results, relatives, John Doe, phones"
                        .to_owned()
                ),
                (
                    "+1 202-555-0101",
                    "results, phone numbers, number".to_owned()
                ),
                (
                    "+1 202-555-0102",
                    "results, relatives, John Doe, phones".to_owned()
                ),
            ]
        );
        assert_eq!(texts(&report, Kind::Email), ["jane@example.org"]);
        assert_eq!(
            list(&report, Kind::Address),
            [
                (
                    "1428 S Main St, Joplin, MO 01234",
                    "results, addresses".to_owned()
                ),
                (
                    "Beispielweg 5, Berlin",
                    "results, addresses, full address".to_owned()
                ),
            ]
        );
        assert_eq!(
            list(&report, Kind::Relative),
            [
                ("Mary B Roe", "results, associates".to_owned()),
                ("John Doe", "results, relatives".to_owned()),
            ]
        );
        assert_eq!(
            report.summary(),
            "Found 2 names, 3 phones, 1 email, 2 addresses, 2 relatives."
        );
        assert_eq!(report.to_json()["relatives"][1]["text"], "John Doe");
    }

    #[test]
    fn a_flat_profile_is_read() {
        let report = Report::read(
            &json!({
                "full_name": "Jane A. Doe",
                "dob": "1985-05-12",
                "username": "jane_doe",
                "family_name": "Doe",
                "phone": "2025550100",
                "mobile_phone": "202.555.0101",
                "user_id": "2025550199",
                "last_ip": "216.58.21.102",
                "email": "jane@example.org",
                "address": "1428 S Main St, Joplin, MO 64801",
                "city": "Joplin",
                "employer": "Example Orchard",
                "spouse": "John Doe",
                "relatives": "Mary Roe, 61, Sam Lee"
            })
            .to_string(),
            "US",
        );
        assert_eq!(
            list(&report, Kind::Name),
            [("Jane A Doe", "full name".to_owned())]
        );
        assert_eq!(
            texts(&report, Kind::Phone),
            ["+1 202-555-0101", "+1 202-555-0100"]
        );
        assert_eq!(texts(&report, Kind::Email), ["jane@example.org"]);
        assert_eq!(
            texts(&report, Kind::Address),
            ["1428 S Main St, Joplin, MO 64801"]
        );
        assert_eq!(
            list(&report, Kind::Relative),
            [
                ("Mary Roe", "relatives".to_owned()),
                ("Sam Lee", "relatives".to_owned()),
                ("John Doe", "spouse".to_owned()),
            ]
        );
    }

    const PASTED: &str = "\u{feff}Jane A. Doe, 41

Born: 05/12/1985
Also known as: Jane Smith, Jane Roe

Phone Numbers (2)
• 2025550100 - Wireless
• (202) 555-0101, last seen 2019-01-02 10:30

Email Addresses
jane@example.org

Current Address:
1428 S Main St
Joplin, MO 64801
Previous Addresses
12 Oak Rd, New York, NY 10001 (2010 - 2015)
Sampletown, MO
View Details

Possible Relatives
John Doe, 61
Brother
View Full Profile
Mary B. Roe (mother) 202-555-0102
Sam Lee: cousin
Age: 61
Ann Lee, 14 Elm St, New York, NY

Education
Lincoln High
";

    #[test]
    fn text_pasted_from_a_document_is_read() {
        let report = Report::read(PASTED, "US");
        assert_eq!(
            list(&report, Kind::Name),
            [
                ("Jane A Doe", "first line".to_owned()),
                ("Jane Smith", "also known as".to_owned()),
                ("Jane Roe", "also known as".to_owned()),
            ]
        );
        assert_eq!(
            list(&report, Kind::Phone),
            [
                ("+1 202-555-0100", "phone numbers".to_owned()),
                ("+1 202-555-0101", "phone numbers".to_owned()),
                ("+1 202-555-0102", "possible relatives".to_owned()),
            ]
        );
        assert_eq!(
            list(&report, Kind::Email),
            [("jane@example.org", "email addresses".to_owned())]
        );
        assert_eq!(
            list(&report, Kind::Address),
            [
                (
                    "1428 S Main St, Joplin, MO 64801",
                    "current address".to_owned()
                ),
                (
                    "12 Oak Rd, New York, NY 10001",
                    "previous addresses".to_owned()
                ),
                ("Sampletown, MO", "previous addresses".to_owned()),
                ("14 Elm St, New York, NY", "possible relatives".to_owned()),
            ]
        );
        assert_eq!(
            texts(&report, Kind::Relative),
            ["John Doe", "Mary B Roe", "Sam Lee", "Ann Lee"]
        );
    }

    #[test]
    fn labels_on_every_line_and_damaged_json_are_read() {
        let report = Report::read(
            "Name: Jane Doe\nCell: 2025550100\nRelatives: John Doe, Mary Roe\nEmployer: Example Orchard\nSeen 2019-01-02 10",
            "US",
        );
        assert_eq!(report.summary(), "Found 1 name, 1 phone, 2 relatives.");
        let report = Report::read(r#"{"phone": "202-555-0100", "email": "jane@exam"#, "US");
        assert!(report.damaged);
        assert_eq!(texts(&report, Kind::Phone), ["+1 202-555-0100"]);
    }

    #[test]
    fn a_report_without_facts_says_so() {
        for text in ["", "{}", "[1, null]", "nothing to see here", "2019-01-02"] {
            assert_eq!(
                Report::read(text, "US").summary(),
                "No phone numbers, addresses or names found in that text.",
                "{text}"
            );
        }
    }

    #[test]
    fn only_links_to_a_google_doc_are_loaded() {
        const ID: &str = "1aB-cD_eF2gH3iJ4kL5mN6oP7qR8sT9uV0wX1yZ2aB3c";
        let wanted = format!("https://docs.google.com/document/d/{ID}/export?format=txt");
        for link in [
            format!("https://docs.google.com/document/d/{ID}/edit?usp=sharing#heading=h.1"),
            format!(" https://docs.google.com/document/d/{ID} "),
            format!("docs.google.com/document/d/{ID}/view"),
            format!("https://docs.google.com/document/u/1/d/{ID}/edit"),
        ] {
            assert_eq!(export_url(&link).unwrap().as_str(), wanted, "{link}");
        }
        for link in [
            String::new(),
            "not a link".into(),
            "https://docs.google.com/document/d/".into(),
            "https://docs.google.com/document/d/short/edit".into(),
            format!("https://docs.google.com/document/d/e/2PACX-{ID}/pub"),
            format!("https://docs.google.com/spreadsheets/d/{ID}/edit"),
            format!("http://docs.google.com/document/d/{ID}/edit"),
            format!("https://docs.google.com.example.org/document/d/{ID}/edit"),
            format!("https://docs.google.com@example.org/document/d/{ID}/edit"),
            format!("https://example.org/document/d/{ID}/edit"),
        ] {
            assert!(export_url(&link).is_none(), "{link}");
        }
        for (url, expected) in [
            (
                "https://doc-0c-1k-docstext.googleusercontent.com/export/a",
                true,
            ),
            ("https://accounts.google.com/ServiceLogin", false),
            ("https://googleusercontent.com.example.org/", false),
            ("http://doc-0c.googleusercontent.com/", false),
        ] {
            assert_eq!(holds_text(&Url::parse(url).unwrap()), expected, "{url}");
        }
    }
}
