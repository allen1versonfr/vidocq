//! Reading phone numbers the way people write them, and what the number itself says.

use std::{collections::HashMap, io::Read, net::Ipv4Addr, sync::LazyLock};

use flate2::read::GzDecoder;
use phonenumber::{Mode, PhoneNumber, Type, country::Id};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use vidocq_benchmark::Counts;

pub struct Country {
    pub region: &'static str,
    pub code: &'static str,
    pub name: &'static str,
}

/// Every country with its calling code, sorted by name.
pub static COUNTRIES: LazyLock<Vec<Country>> = LazyLock::new(|| {
    include_str!("../data/phone_countries.txt")
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '|');
            Some(Country {
                region: fields.next()?,
                code: fields.next()?,
                name: fields.next()?,
            })
        })
        .collect()
});

pub fn country(region: &str) -> Option<&'static Country> {
    COUNTRIES.iter().find(|country| country.region == region)
}

type Prefixes = HashMap<Box<str>, Box<str>>;

fn unpack(packed: &[u8]) -> Prefixes {
    let mut text = String::new();
    GzDecoder::new(packed)
        .read_to_string(&mut text)
        .expect("bundled phone data is intact");
    text.lines()
        .filter_map(|line| line.split_once('|'))
        .map(|(prefix, label)| (prefix.into(), label.into()))
        .collect()
}

static AREAS: LazyLock<Prefixes> =
    LazyLock::new(|| unpack(include_bytes!("../data/phone_areas.txt.gz")));
static CARRIERS: LazyLock<Prefixes> =
    LazyLock::new(|| unpack(include_bytes!("../data/phone_carriers.txt.gz")));

/// The label of the longest known prefix.
fn longest(prefixes: &Prefixes, digits: &str) -> Option<String> {
    (1..=digits.len())
        .rev()
        .find_map(|length| prefixes.get(&digits[..length]))
        .map(ToString::to_string)
}

/// What a number says about itself. None of it comes from the internet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    /// Standard form, such as +12025550100.
    pub number: String,
    pub international: String,
    pub national: String,
    pub extension: Option<String>,
    /// Two letters, or empty for numbers that belong to no country.
    pub region: String,
    pub country: String,
    pub area: Option<String>,
    pub carrier: Option<String>,
    pub kind: String,
}

fn e164(number: &PhoneNumber) -> String {
    number.format().mode(Mode::E164).to_string()
}

fn kind(number: &PhoneNumber) -> &'static str {
    match number.number_type(&phonenumber::metadata::DATABASE) {
        Type::FixedLine => "Landline",
        Type::Mobile => "Mobile phone",
        Type::FixedLineOrMobile => "Landline or mobile phone",
        Type::TollFree => "Free to call, used by businesses",
        Type::PremiumRate => "Expensive to call (premium rate)",
        Type::SharedCost => "Shared cost, used by businesses",
        Type::Voip => "Internet phone (VoIP)",
        Type::PersonalNumber => "Personal number that forwards calls",
        Type::Pager => "Pager",
        Type::Uan => "Company number",
        Type::Voicemail => "Voicemail",
        _ => "Unknown",
    }
}

static EXTENSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[\s,;]*(?:;ext=|extension|ext\.?|x|#)\s*(\d{1,7})\s*$").unwrap()
});

/// Digits with an optional leading +, from text as people write or copy it.
fn digits(input: &str) -> Result<String, String> {
    let mut out = String::new();
    for character in input.chars() {
        match character {
            '0'..='9' => out.push(character),
            // Full-width digits and plus from East Asian keyboards.
            '\u{ff10}'..='\u{ff19}' => {
                out.push(char::from(b'0' + (character as u32 - 0xff10) as u8));
            }
            '+' | '\u{ff0b}' if out.is_empty() => out.push('+'),
            '-'
            | '.'
            | '/'
            | '('
            | ')'
            | '['
            | ']'
            | '~'
            | '\u{2010}'..='\u{2015}'
            | '\u{2212}' => {}
            // Invisible characters that come along when copying from websites.
            '\u{ad}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}' => {}
            space if space.is_whitespace() => {}
            ',' | ';' | '&' => return Err("Type one number at a time.".into()),
            letter if letter.is_alphabetic() => {
                return Err("That has letters in it. Type only the phone number.".into());
            }
            other => return Err(format!("\"{other}\" can't be part of a phone number.")),
        }
    }
    Ok(out)
}

/// Reads a number. `region` is used when it has no country code of its own.
fn read(input: &str, region: Option<Id>) -> Result<(PhoneNumber, Option<String>), String> {
    let mut input = input.trim();
    if let Some(rest) = input
        .get(..4)
        .filter(|start| start.eq_ignore_ascii_case("tel:"))
        .map(|_| &input[4..])
    {
        input = rest.trim();
    }
    let mut extension = None;
    if let Some(found) = EXTENSION.captures(input) {
        extension = Some(found[1].to_owned());
        input = &input[..found.get(0).unwrap().start()];
    }
    // "+44 (0)20 …": the zero is only for calls inside the country.
    let written = input.replacen("(0)", "", 1);
    let mut plain = digits(if written.trim_start().starts_with(['+', '0']) {
        &written
    } else {
        input
    })?;
    if plain.trim_start_matches('+').is_empty() {
        return Err("Type a phone number first.".into());
    }
    let american = region.is_some_and(|region| {
        country(&format!("{region:?}")).is_some_and(|country| country.code == "1")
    });
    if !plain.starts_with('+') {
        if american && plain.starts_with("011") {
            plain = format!("+{}", &plain[3..]);
        } else if let Some(rest) = plain.strip_prefix("00") {
            plain = format!("+{rest}");
        }
    }
    let count = plain.trim_start_matches('+').len();
    if count > 17 {
        return Err("That's too long for one phone number. Type one number at a time.".into());
    }
    let valid = |region, text: &str| {
        phonenumber::parse(region, text)
            .ok()
            .filter(|number| number.is_valid())
    };
    let number = if plain.starts_with('+') {
        valid(None, &plain).ok_or(
            "No country uses a number like this. Check the digits, and the country code after the +.",
        )?
    } else {
        let region = region.ok_or("Choose a country, or start the number with + and its code.")?;
        let place = country(&format!("{region:?}"));
        let code = place.map_or("", |country| country.code);
        // People also write the country code without the plus.
        valid(Some(region), &plain)
            .or_else(|| {
                plain
                    .starts_with(code)
                    .then(|| valid(None, &format!("+{plain}")))
                    .flatten()
            })
            .ok_or_else(|| {
                format!(
                    "This isn't a possible number in {}. Check the digits, or choose another country.",
                    place.map_or("this country", |country| country.name)
                )
            })?
    };
    Ok((number, extension))
}

pub fn facts(input: &str, region: &str) -> Result<Facts, String> {
    let (number, extension) = read(input, region.parse().ok())?;
    let standard = e164(&number);
    let region = number
        .country()
        .id()
        .map(|id| format!("{id:?}"))
        .filter(|region| country(region).is_some())
        .unwrap_or_default();
    let place = country(&region).map_or("", |country| country.name);
    let kind = kind(&number);
    let digits = &standard[1..];
    Ok(Facts {
        international: number.format().mode(Mode::International).to_string(),
        national: number.format().mode(Mode::National).to_string(),
        area: longest(&AREAS, digits).filter(|area| area != place),
        carrier: longest(&CARRIERS, digits),
        country: if place.is_empty() {
            "No single country".into()
        } else {
            place.into()
        },
        kind: kind.into(),
        number: standard,
        extension,
        region,
    })
}

fn same_number(left: &str, right: &str) -> Result<bool, String> {
    Ok(e164(&read(left, None)?.0) == e164(&read(right, None)?.0))
}

static WRITTEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\+?\(?\d[\d\s().\-/\u{2010}-\u{2015}]{5,}\d").unwrap());

/// Dates and spans of years, whose digits can also be a possible phone number.
static DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:19|20)\d{2}(?:[-/.]\d{1,2}[-/.]\d{1,2}|\s*[-\u{2013}]\s*(?:19|20)\d{2}\b)|\b\d{1,2}[-/.]\d{1,2}[-/.](?:19|20)\d{2}\b",
    )
    .unwrap()
});

/// Every phone number in a text. Digits without spaces or dashes can be anything, so they
/// count only when the text is `labelled` as a phone number.
pub fn written_in(text: &str, region: &str, labelled: bool) -> Vec<Facts> {
    let text = DATE.replace_all(text, ";");
    let mut found = Vec::new();
    for run in WRITTEN.find_iter(&text) {
        // Two numbers, or a postal code and a number, can stand next to each other.
        let parts: Vec<_> = run.as_str().split_whitespace().collect();
        let mut at = 0;
        while at < parts.len() {
            // No number has more than 17 digits, so it can't have more parts either.
            let longest = parts.len().min(at + 17);
            let number = (at + 1..=longest).rev().find_map(|end| {
                let written = parts[at..end].join(" ");
                let groups = written
                    .split(|letter: char| !letter.is_ascii_digit())
                    .filter(|group| !group.is_empty())
                    .count();
                let sure = labelled || written.starts_with(['+', '(']) || groups >= 3;
                if !sure || written.parse::<Ipv4Addr>().is_ok() {
                    return None;
                }
                Some((end, facts(&written, region).ok()?))
            });
            at = match number {
                Some((end, facts)) => {
                    found.push(facts);
                    end
                }
                None => at + 1,
            };
        }
    }
    found
}

impl Facts {
    /// Ways websites write this number, most common first.
    pub fn spellings(&self) -> Vec<String> {
        let digits = |text: &str| -> String { text.chars().filter(char::is_ascii_digit).collect() };
        let international = self.international.replace(['(', ')'], "");
        let mut all = vec![
            self.number.clone(),
            self.international.clone(),
            international.replace(['-', '.'], " "),
            international.replace([' ', '.'], "-"),
        ];
        // National spellings are only unmistakable in North America.
        if self.number.starts_with("+1") && self.number.len() == 12 {
            let (area, middle, last) = (&self.number[2..5], &self.number[5..8], &self.number[8..]);
            all.push(format!("+1 ({area}) {middle}-{last}"));
            all.push(format!("({area}) {middle}-{last}"));
            all.push(format!("{area}-{middle}-{last}"));
        }
        let own = digits(&self.number);
        let mut seen = Vec::new();
        all.retain(|text| {
            let fresh = !seen.contains(text) && own.ends_with(&digits(text));
            seen.push(text.clone());
            fresh
        });
        all
    }

    /// What to ask search engines. Websites rarely write the country code, and a number
    /// without spaces is a different word to a search engine.
    pub fn queries(&self) -> Vec<String> {
        let digits = |text: &str| -> String { text.chars().filter(char::is_ascii_digit).collect() };
        let mut all = if self.number.starts_with("+1") && self.number.len() == 12 {
            let (area, middle, last) = (&self.number[2..5], &self.number[5..8], &self.number[8..]);
            vec![
                format!("\"{area}-{middle}-{last}\""),
                format!("\"({area}) {middle}-{last}\""),
                format!("\"{}\"", &self.number[2..]),
            ]
        } else {
            vec![
                format!("\"{}\"", self.international),
                format!("\"{}\"", self.national),
                format!("\"{}\"", digits(&self.national)),
            ]
        };
        let mut seen = Vec::new();
        all.retain(|query| {
            let fresh = !seen.contains(query);
            seen.push(query.clone());
            fresh
        });
        all
    }

    /// Whether a text contains this number in any usual spelling.
    pub fn mentioned_in(&self, text: &str) -> bool {
        let own = &self.number[1..];
        let national: String = self.national.chars().filter(char::is_ascii_digit).collect();
        WRITTEN.find_iter(text).any(|found| {
            let found = found.as_str().replacen("(0)", "", 1);
            let digits: String = found.chars().filter(char::is_ascii_digit).collect();
            digits == own
                || digits.strip_prefix("00") == Some(own)
                || (national.len() >= 7 && digits == national && !found.starts_with('+'))
        })
    }
}

pub fn fixture_report() -> Result<Value, String> {
    // Valid-pattern examples are from North American and UK reserved fictional ranges.
    let fixtures = [
        ("+1 (202) 555-0100", "+12025550100", Some(true)),
        (" +1.202.555.0100 ", "+1 202 555 0100", Some(true)),
        ("+1 202 555 0101", "+1 (202) 555-0101", Some(true)),
        ("+1 202 555 0100", "+1 202 555 0101", Some(false)),
        ("+1 202 555 0100", "+1 303 555 0100", Some(false)),
        ("202 555 0100", "+12025550100", None),
        ("+1 202 555 0100 x2", "+12025550100", Some(true)),
        ("+1 (202 555-0100", "+12025550100", Some(true)),
        ("+0 202 555 0100", "+12025550100", None),
        ("+1234567890123456", "+12025550100", None),
        ("+44 20 7946 0958", "+442079460958", Some(true)),
        ("+99912345678", "+99912345678", None),
        ("+44 123", "+44 123", None),
        ("+44 020 7946 0958", "+44 020 7946 0958", Some(true)),
        ("+800123", "+800123", None),
    ];
    let mut counts = Counts::default();
    let mut correct = 0;
    let mut rejected = 0;
    for (left, right, expected) in fixtures {
        if expected == Some(true) {
            counts.eligible_active += 1;
            counts.eligible_confirmed += 1;
        }
        let observed = same_number(left, right).ok();
        if observed == expected {
            correct += 1;
        }
        if observed.is_none() {
            rejected += 1;
        }
        if observed == Some(true) {
            if expected == Some(true) {
                counts.confirmed_found += 1;
                counts.active_found += 1;
            } else {
                counts.unexpected += 1;
            }
        }
    }
    let scores = counts.scores();
    Ok(json!({
        "suite": "synthetic-phone-plan-v3",
        "app_version": env!("CARGO_PKG_VERSION"),
        "cases": fixtures.len(),
        "correct_cases": correct,
        "rejected_cases": rejected,
        "counts": counts,
        "scores": scores
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(input: &str, region: &str) -> Result<String, String> {
        facts(input, region).map(|facts| facts.number)
    }

    #[test]
    fn synthetic_fixture_matches_and_rejects_as_expected() {
        let report = fixture_report().unwrap();
        assert_eq!(report["cases"], report["correct_cases"]);
        assert_eq!(report["scores"]["precision"], 1.0);
        assert_eq!(report["scores"]["overall_recall"], 1.0);
        assert_eq!(report["rejected_cases"], 6);
    }

    #[test]
    fn reads_numbers_the_way_people_write_them() {
        for input in [
            "202-555-0100",
            "1-202-555-0100",
            "12025550100",
            "(202) 555.0100",
            "202/555/0100",
            "tel:+12025550100",
            "+1\u{2011}202\u{2011}555\u{2011}0100",
            "\u{202a}+1\u{a0}202 555 0100\u{202c}",
            "+１２０２５５５０１００",
            "001 202 555 0100",
            "202 555 0100 ext. 5",
            "202 555 0100 x5",
        ] {
            assert_eq!(number(input, "US"), Ok("+12025550100".into()), "{input:?}");
        }
        for (input, region) in [
            ("+44 (0)20 7946 0958", "US"),
            ("011 44 20 7946 0958", "US"),
            ("0044 20 7946 0958", "GB"),
            ("(020) 7946 0958", "GB"),
            ("44 20 7946 0958", "GB"),
        ] {
            assert_eq!(
                number(input, region),
                Ok("+442079460958".into()),
                "{input:?}"
            );
        }
        assert_eq!(
            facts("202 555 0100 ext. 5", "US")
                .unwrap()
                .extension
                .as_deref(),
            Some("5")
        );
    }

    #[test]
    fn wrong_numbers_get_a_reason() {
        for (input, reason) in [
            ("", "first"),
            ("+", "first"),
            ("alex_smith", "letters"),
            ("12", "United States"),
            ("202 555 010", "United States"),
            ("+99912345678", "No country"),
            ("+44 123", "No country"),
            ("+1 202 555 0100, +1 202 555 0101", "one number"),
            ("202*5550100", "\"*\""),
        ] {
            let error = number(input, "US").unwrap_err();
            assert!(error.contains(reason), "{input:?}: {error}");
        }
    }

    #[test]
    fn says_where_a_number_is_from() {
        let american = facts("+1 202 555 0100", "US").unwrap();
        assert_eq!(american.country, "United States");
        assert_eq!(american.area.as_deref(), Some("Washington D.C."));
        let british = facts("+44 20 7946 0958", "US").unwrap();
        assert_eq!(
            (british.country.as_str(), british.kind.as_str()),
            ("United Kingdom", "Landline")
        );
        assert_eq!(british.area.as_deref(), Some("London"));
        assert_eq!(facts("+1 416 555 0100", "US").unwrap().country, "Canada");
        // Reserved by the Australian regulator for fiction.
        let mobile = facts("+61 491 570 156", "US").unwrap();
        assert_eq!(
            (mobile.country.as_str(), mobile.kind.as_str()),
            ("Australia", "Mobile phone")
        );
        assert!(mobile.carrier.is_some());
        assert!(
            COUNTRIES
                .iter()
                .all(|country| country.region.parse::<Id>().is_ok())
        );
    }

    #[test]
    fn search_engines_are_asked_in_the_spellings_of_websites() {
        assert_eq!(
            facts("+1 202 555 0100", "US").unwrap().queries(),
            ["\"202-555-0100\"", "\"(202) 555-0100\"", "\"2025550100\""]
        );
        let london = facts("+44 20 7946 0958", "US").unwrap().queries();
        assert_eq!(london.len(), 3);
        assert_eq!(london[2], "\"02079460958\"");
    }

    #[test]
    fn numbers_are_read_from_text_and_dates_are_not() {
        let numbers = |text: &str, labelled| -> Vec<String> {
            written_in(text, "US", labelled)
                .into_iter()
                .map(|facts| facts.number)
                .collect()
        };
        assert_eq!(
            numbers(
                "Joplin, MO 64801-1234 (202) 555-0100 202-555-0101\n+44 20 7946 0958",
                false
            ),
            ["+12025550100", "+12025550101", "+442079460958"]
        );
        // All of them would be possible numbers without a look at what they are.
        for text in [
            "2019-01-02 10:30",
            "2019-01-02T10:30",
            "born 05/12/1985, seen 2010 - 2015",
            "216.58.21.102",
            "-84.38798240",
            "id 2025550100",
        ] {
            assert!(numbers(text, false).is_empty(), "{text}");
        }
        assert!(numbers("2019-01-02 10:30", true).is_empty());
        assert_eq!(numbers("2025550100", true), ["+12025550100"]);
        let long = "12 ".repeat(20_000);
        assert!(numbers(&long, false).is_empty());
    }

    #[test]
    fn finds_the_number_in_text_without_confusing_others() {
        let facts = facts("+1 202 555 0100", "US").unwrap();
        for text in [
            "Call me: (202) 555-0100!",
            "https://wa.me/12025550100",
            "bookings +1.202.555.0100 / mail",
            "00 1 202 555 0100",
        ] {
            assert!(facts.mentioned_in(text), "{text}");
        }
        for text in [
            "202 555 0101",
            "+44 2025550100",
            "id 9912025550100",
            "born 2002",
        ] {
            assert!(!facts.mentioned_in(text), "{text}");
        }
        let spellings = facts.spellings();
        for expected in [
            "+12025550100",
            "+1-202-555-0100",
            "+1 202 555 0100",
            "202-555-0100",
        ] {
            assert!(
                spellings.iter().any(|text| text == expected),
                "{expected} {spellings:?}"
            );
        }
    }
}
