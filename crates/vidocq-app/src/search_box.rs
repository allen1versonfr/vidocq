//! Works out what was typed into the search box: a username, a phone number, an address...

use crate::{
    address_lookup, bitcoin_page, car_page, email_page, linked_account, phone, website_page,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Username,
    Name,
    Phone,
    Email,
    Address,
    Website,
    Car,
    Bitcoin,
}

impl What {
    pub const ALL: [Self; 8] = [
        Self::Username,
        Self::Name,
        Self::Phone,
        Self::Email,
        Self::Address,
        Self::Website,
        Self::Car,
        Self::Bitcoin,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Username => "Username",
            Self::Name => "Real name",
            Self::Phone => "Phone number",
            Self::Email => "Email",
            Self::Address => "Address",
            Self::Website => "Website",
            Self::Car => "Car (VIN or license plate)",
            Self::Bitcoin => "Bitcoin address",
        }
    }
}

/// Everything to look up, each kind but usernames at most once.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub usernames: Vec<String>,
    pub others: Vec<(What, String)>,
}

impl Plan {
    fn add(&mut self, what: What, text: String) -> Result<(), String> {
        if what == What::Username {
            if !self.usernames.contains(&text) {
                self.usernames.push(text);
            }
            return Ok(());
        }
        match self.others.iter().find(|(other, _)| *other == what) {
            Some((_, other)) if *other == text => Ok(()),
            Some(_) => Err(format!(
                "Only usernames can be searched several at a time. Look up one of these first: {}.",
                what.label().to_lowercase()
            )),
            None => {
                self.others.push((what, text));
                Ok(())
            }
        }
    }

    /// In words, such as "the phone number 202-555-0100 and the username alex".
    pub fn describe(&self) -> String {
        let mut parts: Vec<_> = self
            .others
            .iter()
            .map(|(what, text)| {
                let what = match what {
                    What::Name => "the person".into(),
                    What::Car => "the car".into(),
                    What::Bitcoin => "the Bitcoin address".into(),
                    what => format!("the {}", what.label().to_lowercase()),
                };
                format!("{what} \"{text}\"")
            })
            .collect();
        match self.usernames.as_slice() {
            [] => {}
            [name] => parts.push(format!("the username \"{name}\"")),
            names => parts.push(format!("{} usernames", names.len())),
        }
        match parts.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => parts.concat(),
        }
    }
}

/// What to look up. `chosen` is what the user says it is, `region` the country of phone
/// numbers without a code.
pub fn plan(input: &str, chosen: Option<What>, region: &str) -> Result<Plan, String> {
    let mut plan = Plan::default();
    for line in input.split(['\n', ';']).map(str::trim) {
        let parts: Vec<_> = line.split(',').map(str::trim).collect();
        // "alex, sam" is a list, "Joplin Street 5, Berlin" is not.
        let list = !parts
            .iter()
            .any(|part| part.contains(char::is_whitespace) && !is_phone(part, region));
        let items = match chosen {
            Some(What::Username) => parts,
            None if list => parts,
            _ => vec![line],
        };
        for item in items.into_iter().filter(|item| !item.is_empty()) {
            match chosen {
                Some(what) => plan.add(what, item.to_owned())?,
                None => {
                    for (what, text) in guess(item, region) {
                        plan.add(what, text)?;
                    }
                }
            }
        }
    }
    if plan == Plan::default() {
        return Err("Type something first.".into());
    }
    Ok(plan)
}

/// Endings that are far more often a website than a part of a username.
const WEBSITE_ONLY: [&str; 5] = ["com", "net", "org", "edu", "gov"];
/// Names like alex.me or sam.dev can be either, so both are looked up.
const ENDINGS: [&str; 52] = [
    "app", "at", "au", "be", "biz", "blog", "br", "ca", "ch", "cloud", "club", "cn", "co", "cz",
    "de", "dev", "dk", "es", "eu", "fi", "fr", "gg", "ie", "in", "info", "io", "it", "jp", "kr",
    "live", "me", "mx", "news", "nl", "no", "nz", "online", "pl", "pro", "pt", "ru", "se", "shop",
    "site", "store", "tech", "tv", "uk", "us", "xyz", "za", "ai",
];
/// Everybody can have an address there, so the company says nothing about the person.
const MAILBOXES: [&str; 22] = [
    "gmail.com",
    "googlemail.com",
    "outlook.com",
    "hotmail.com",
    "hotmail.co.uk",
    "live.com",
    "msn.com",
    "yahoo.com",
    "yahoo.co.uk",
    "ymail.com",
    "aol.com",
    "icloud.com",
    "me.com",
    "mac.com",
    "proton.me",
    "protonmail.com",
    "gmx.com",
    "gmx.de",
    "gmx.net",
    "web.de",
    "mail.com",
    "comcast.net",
];
/// Mailboxes of a job and not of a person.
const JOBS: [&str; 10] = [
    "admin", "contact", "hello", "help", "info", "mail", "noreply", "no-reply", "sales", "support",
];

fn is_phone(item: &str, region: &str) -> bool {
    let digits = item.chars().filter(char::is_ascii_digit).count();
    let words = item
        .split(|letter: char| !letter.is_alphabetic())
        .filter(|word| !word.is_empty());
    let spoken =
        |word: &str| ["tel", "ext", "extension", "x"].contains(&word.to_ascii_lowercase().as_str());
    // A wrong number in brackets or with a + is still meant as one, and its page says what
    // is wrong with it.
    let shaped = item.starts_with(['+', '('])
        && item
            .chars()
            .all(|letter| letter.is_ascii_digit() || " +-().".contains(letter));
    digits >= 7 && words.into_iter().all(spoken) && (shaped || phone::facts(item, region).is_ok())
}

fn guess(item: &str, region: &str) -> Vec<(What, String)> {
    let one = |what| vec![(what, item.to_owned())];
    let spaced = item.contains(char::is_whitespace);
    if linked_account(item).is_some() {
        return one(What::Username);
    }
    let bare = item.strip_prefix("mailto:").unwrap_or(item);
    if !spaced && !bare.starts_with('@') && bare.contains('@') && !bare.contains('/') {
        return email(bare);
    }
    if bitcoin_page::is_address(item) {
        return one(What::Bitcoin);
    }
    if !spaced && let Some(sure) = car_page::looks_like_vin(item) {
        let mut found = one(What::Car);
        if !sure {
            found.push((What::Username, item.to_owned()));
        }
        return found;
    }
    if is_phone(item, region) {
        return one(What::Phone);
    }
    if !spaced {
        return website(item);
    }
    let digit = item.chars().any(|letter| letter.is_ascii_digit());
    // "Main Street, Joplin". Without a comma it can be a person called Jane Lane.
    let street = item.split_once(',').is_some_and(|(road, _)| {
        road.split_whitespace()
            .skip(1)
            .any(address_lookup::is_street_word)
    });
    if digit || street {
        one(What::Address)
    } else {
        one(What::Name)
    }
}

/// An email also has a name and mostly a website in it.
fn email(address: &str) -> Vec<(What, String)> {
    let mut found = vec![(What::Email, address.to_owned())];
    if let Some((name, domain, throwaway)) = email_page::parts(address) {
        if !throwaway && !MAILBOXES.contains(&domain.as_str()) {
            found.push((What::Website, domain));
        }
        if name.len() > 2 && !JOBS.contains(&name.to_ascii_lowercase().as_str()) {
            found.push((What::Username, name));
        }
    }
    found
}

fn website(item: &str) -> Vec<(What, String)> {
    let website = vec![(What::Website, item.to_owned())];
    let username = (What::Username, item.to_owned());
    let Some(name) = website_page::domain(item) else {
        return vec![username];
    };
    if item.contains('/') || name.starts_with("www.") {
        return website;
    }
    let mut parts = name.rsplit('.');
    let ending = parts.next().unwrap_or_default();
    // example.co.uk
    let nested = ["co", "com", "org", "ac", "gov"].contains(&parts.next().unwrap_or_default());
    if WEBSITE_ONLY.contains(&ending) || (nested && ending.len() == 2) {
        website
    } else if ENDINGS.contains(&ending) {
        [website, vec![username]].concat()
    } else {
        vec![username]
    }
}

/// "Jane Doe, Boston" as the name and what else is known.
pub fn split_person(text: &str) -> (&str, &str) {
    text.split_once(',')
        .map_or((text, ""), |(name, detail)| (name.trim(), detail.trim()))
}

/// What one page found, for the list of everything that was looked up.
pub struct Glance {
    pub title: String,
    pub text: String,
    pub busy: bool,
}

/// "3 web pages", or nothing for none.
pub fn count(number: usize, one: &str, many: &str) -> Option<String> {
    match number {
        0 => None,
        1 => Some(format!("1 {one}")),
        number => Some(format!("{number} {many}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(input: &str) -> Vec<What> {
        let plan = plan(input, None, "US").unwrap();
        let mut kinds: Vec<_> = plan.others.iter().map(|(what, _)| *what).collect();
        if !plan.usernames.is_empty() {
            kinds.push(What::Username);
        }
        kinds
    }

    #[test]
    fn everyday_input_is_recognized() {
        use What::{Address, Bitcoin, Car, Email, Name, Phone, Username, Website};
        for (input, expected) in [
            ("alex_smith99", vec![Username]),
            ("@alex", vec![Username]),
            ("alex.smith", vec![Username]),
            ("12345678", vec![Username]),
            ("alex, sam;kim", vec![Username]),
            ("https://www.instagram.com/kim/?hl=en", vec![Username]),
            ("https://www.tiktok.com/@kim", vec![Username]),
            ("Jane Doe", vec![Name]),
            ("Jane Doe, Boston", vec![Name]),
            ("Jane Lane", vec![Name]),
            ("202-555-0143", vec![Phone]),
            ("(202) 555-0143 ext. 5", vec![Phone]),
            ("+44 20 7946 0958", vec![Phone]),
            ("2025550143", vec![Phone]),
            ("70 Example St, Sampletown, MO", vec![Address]),
            ("1500 N Example Rd Sampletown", vec![Address]),
            ("Beispielstraße 5, Berlin", vec![Address]),
            ("Example Street, Sampletown", vec![Address]),
            ("example.com", vec![Website]),
            ("https://shop.example.com/a?b=1", vec![Website]),
            ("example.co.uk", vec![Website]),
            ("alex.me", vec![Website, Username]),
            ("alex@example.com", vec![Email, Website, Username]),
            ("mailto:alex@gmail.com", vec![Email, Username]),
            ("info@example.com", vec![Email, Website]),
            ("a@mailinator.com", vec![Email]),
            ("1HGCM82633A004352", vec![Car]),
            ("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa", vec![Bitcoin]),
            ("202-555-0143, alex", vec![Phone, Username]),
        ] {
            assert_eq!(kinds(input), expected, "{input}");
        }
    }

    #[test]
    fn the_choice_of_the_user_wins_and_mistakes_are_named() {
        let chosen = plan("70 Example St, Sampletown", Some(What::Name), "US").unwrap();
        assert_eq!(
            chosen.others,
            [(What::Name, "70 Example St, Sampletown".into())]
        );
        let list = plan("ab1, cd2", Some(What::Username), "US").unwrap();
        assert_eq!(list.usernames, ["ab1", "cd2"]);
        assert!(plan(" \n", None, "US").unwrap_err().contains("Type"));
        let two = plan("Jane Doe\nJohn Roe", None, "US").unwrap_err();
        assert!(two.contains("one of these first: real name"), "{two}");
        // The same thing twice is no mistake.
        assert!(plan("Jane Doe\nJane Doe", None, "US").is_ok());
    }

    #[test]
    fn the_plan_is_told_in_words() {
        let told = |input: &str| plan(input, None, "US").unwrap().describe();
        assert_eq!(told("alex"), "the username \"alex\"");
        assert_eq!(told("alex\nsam"), "2 usernames");
        assert_eq!(
            told("alex@example.com"),
            "the email \"alex@example.com\", the website \"example.com\" and the username \"alex\""
        );
        assert_eq!(split_person("Jane Doe, Boston"), ("Jane Doe", "Boston"));
    }
}
