//! Follow-up suggestions and similarities, computed only from what matched profiles say publicly.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::LazyLock,
};

use regex::Regex;
use reqwest::Url;
use serde_json::{Value, json};

use crate::{investigation::account_key, picture, sites};

/// An account a matched profile points to that has not been looked up yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lead {
    pub platform: String,
    pub username: String,
    /// The profile or page that names the account.
    pub source: String,
}

/// Something a profile mentions that can be looked up next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trail {
    Account(Lead),
    /// An @name without saying on which site.
    Name(String),
    Website(String),
    Email(String),
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn bio(row: &Value) -> &str {
    text(&row["profile"]["details"], "bio")
}

/// Links written out in a text.
pub fn written(text: &str) -> Vec<Url> {
    // Markdown puts the words right before the address: "[Twitter](https://...)".
    text.replace("](", " ")
        .split_whitespace()
        .filter_map(|word| {
            // A long bio is cut off, and half a link leads nowhere.
            if word.ends_with('…') {
                return None;
            }
            // An arrow or a word such as "IG:" can stand right before the link.
            let start = word.find("https://").or_else(|| word.find("http://"));
            let word = word[start.unwrap_or(0)..]
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '>', '"', '\'']);
            if start.is_some() {
                Url::parse(word).ok()
            } else {
                // Without https only a known profile address is surely a link.
                let url = Url::parse(&format!("https://{word}")).ok()?;
                (word.contains('/') && sites::recognize(&url).is_some()).then_some(url)
            }
        })
        .collect()
}

/// Links in the link fields, and those written out in the bio.
fn links(row: &Value) -> Vec<Url> {
    let listed = row["profile"]["details"]["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|link| Url::parse(link.as_str()?).ok());
    let mut all: Vec<Url> = Vec::new();
    for url in listed.chain(written(bio(row))) {
        if !all.contains(&url) {
            all.push(url);
        }
    }
    all
}

/// "ig: name" or "insta @name".
static LABELLED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^\w@./-])(instagram|insta|ig|tiktok|twitter|x|snapchat|snap|sc|telegram|tg|youtube|yt|twitch|github|threads)\s*(?:[:=]\s*@?|[-–—|]?\s*@)([a-z0-9_][a-z0-9_.-]{1,38})",
    )
    .unwrap()
});
/// "@name" in a text, but not the end of an email address.
pub static MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^\w@./-])@([A-Za-z0-9_][A-Za-z0-9_.]{1,29})").unwrap());
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9._%+-]{1,64}@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+").unwrap()
});

/// Every email address in a text.
pub fn emails(text: &str) -> impl Iterator<Item = &str> {
    EMAIL
        .find_iter(text)
        // "@name@server" is an account on another network, and "ja**e@gmail.com" is half hidden.
        .filter(|email| !text[..email.start()].ends_with(['@', '*', '•']))
        .map(|email| email.as_str().trim_start_matches('.'))
}

/// Sites where a plain @name in a bio means an account on that same site.
const OWN_NAMES: [&str; 7] = [
    "GitHub",
    "Instagram",
    "Telegram",
    "Threads",
    "TikTok",
    "X",
    "YouTube",
];

/// Accounts the bio names in words, with the site where it is clear.
fn mentions(row: &Value) -> Vec<(Option<&'static sites::Site>, String)> {
    let bio = bio(row);
    let mut found: Vec<(Option<&'static sites::Site>, String)> = Vec::new();
    for part in LABELLED.captures_iter(bio) {
        let site = match part[1].to_lowercase().as_str() {
            "instagram" | "insta" | "ig" => "Instagram",
            "tiktok" => "TikTok",
            "twitter" | "x" => "X",
            "snapchat" | "snap" | "sc" => "Snapchat",
            "telegram" | "tg" => "Telegram",
            "youtube" | "yt" => "YouTube",
            "twitch" => "Twitch",
            "github" => "GitHub",
            _ => "Threads",
        };
        let name = part[2].trim_end_matches(['.', '-']);
        if let Some(site) = sites::find(site).filter(|site| site.valid(name)) {
            found.push((Some(site), name.to_owned()));
        }
    }
    let own = sites::find(&account_key(&row["profile"]).0)
        .filter(|site| OWN_NAMES.contains(&site.name.as_str()));
    for part in MENTION.captures_iter(bio) {
        let name = &part[1];
        // "@name@server" is an address on another network, "@gmail.com" the end of an email.
        let rest = &bio[part.get(1).unwrap().end()..];
        let name = name.trim_end_matches('.');
        let domain = [".com", ".net", ".org"]
            .iter()
            .any(|end| name.to_lowercase().ends_with(end));
        if rest.starts_with('@')
            || domain
            || found
                .iter()
                .any(|(_, known)| known.eq_ignore_ascii_case(name))
        {
            continue;
        }
        found.push((own.filter(|site| site.valid(name)), name.to_owned()));
    }
    found
}

/// Account keys with the username folded, because links rarely keep its exact case.
pub fn folded(value: &Value) -> (String, String) {
    let (platform, username) = account_key(value);
    (platform, username.to_lowercase())
}

fn account(site: &sites::Site, username: &str) -> (String, String) {
    folded(&json!({"platform":site.name,"username":username}))
}

fn linked_account(url: &Url) -> Option<(String, String)> {
    let (site, username) = sites::recognize(url)?;
    Some(account(site, &username))
}

/// Services many people share, so who registered them says nothing about one person.
const SHARED: [&str; 42] = [
    "amazon.com",
    "amzn.to",
    "apple.com",
    "beacons.ai",
    "behance.net",
    "bit.ly",
    "blogspot.com",
    "buymeacoffee.com",
    "carrd.co",
    "cash.app",
    "discord.com",
    "discord.gg",
    "etsy.com",
    "facebook.com",
    "fb.com",
    "flickr.com",
    "forms.gle",
    "github.io",
    "gofundme.com",
    "goo.gl",
    "google.com",
    "ko-fi.com",
    "lnkd.in",
    "netlify.app",
    "notion.site",
    "onlyfans.com",
    "patreon.com",
    "paypal.me",
    "soundcloud.com",
    "spotify.com",
    "t.co",
    "throne.com",
    "tinyurl.com",
    "tumblr.com",
    "twitter.com",
    "vercel.app",
    "vimeo.com",
    "vk.com",
    "wa.me",
    "whatsapp.com",
    "wordpress.com",
    "youtu.be",
];

/// The website of a link, when it could belong to one person or company.
fn own_website(url: &Url) -> Option<String> {
    let host = url.domain()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    let below = |shared: &str| {
        host.strip_suffix(shared)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    };
    let listed = || {
        sites::all().iter().any(|site| {
            site.addresses("name").iter().any(|address| {
                address.domain().is_some_and(|other| {
                    let other = other.strip_prefix("www.").unwrap_or(other);
                    below(other.strip_prefix("name.").unwrap_or(other))
                })
            })
        })
    };
    (host.contains('.') && !SHARED.iter().any(|shared| below(shared)) && !listed())
        .then(|| host.to_owned())
}

/// Suggestions per row. Nothing is looked up until the person asks for it.
pub fn suggest(rows: &[Value], checks: &[Value]) -> Vec<Vec<Trail>> {
    let known: BTreeSet<_> = checks
        .iter()
        .map(folded)
        .chain(rows.iter().map(|row| folded(&row["profile"])))
        .collect();
    let names: BTreeSet<_> = known.iter().map(|(_, name)| name.clone()).collect();
    let mut accounts = BTreeSet::new();
    let mut others = BTreeSet::new();
    rows.iter()
        .map(|row| {
            let mut trails = Vec::new();
            let mut lead = |site: &sites::Site, username: String, source: &str| {
                let key = account(site, &username);
                (!known.contains(&key) && accounts.insert(key)).then(|| {
                    Trail::Account(Lead {
                        platform: site.name.clone(),
                        username,
                        source: source.to_owned(),
                    })
                })
            };
            let profile = text(&row["profile"], "url");
            let links = links(row);
            for (site, username) in links.iter().filter_map(sites::recognize) {
                trails.extend(lead(site, username, profile));
            }
            for (site, name) in mentions(row) {
                match site {
                    Some(site) => trails.extend(lead(site, name, profile)),
                    None if names.contains(&name.to_lowercase()) => {}
                    None => {
                        if others.insert(format!("@{}", name.to_lowercase())) {
                            trails.push(Trail::Name(name));
                        }
                    }
                }
            }
            let found = row["profile"]["details"]["found_links"].as_array();
            for item in found.into_iter().flatten() {
                let url = Url::parse(text(item, "url")).ok();
                if let Some((site, username)) = url.as_ref().and_then(sites::recognize) {
                    trails.extend(lead(site, username, text(item, "source")));
                }
            }
            for website in links
                .iter()
                .filter(|url| sites::recognize(url).is_none())
                .filter_map(own_website)
            {
                if others.insert(website.clone()) {
                    trails.push(Trail::Website(website));
                }
            }
            let field = text(&row["profile"]["details"], "email");
            for written in [field, bio(row)] {
                for email in emails(written) {
                    if others.insert(email.to_lowercase()) {
                        trails.push(Trail::Email(email.to_owned()));
                    }
                }
            }
            trails
        })
        .collect()
}

/// Every account the matches mention, without those of hidden matches.
pub fn mentioned(rows: &[Value], checks: &[Value]) -> Vec<Lead> {
    // `suggest` lists an account only under the first match that names it, so a hidden
    // match must not be the one. The hidden account itself still counts as known.
    let (hidden, shown): (Vec<Value>, Vec<Value>) =
        rows.iter().cloned().partition(|row| row["removed"] == true);
    let known: Vec<_> = checks
        .iter()
        .cloned()
        .chain(hidden.into_iter().map(|mut row| row["profile"].take()))
        .collect();
    suggest(&shown, &known)
        .into_iter()
        .flatten()
        .filter_map(|trail| match trail {
            Trail::Account(lead) => Some(lead),
            Trail::Name(_) | Trail::Website(_) | Trail::Email(_) => None,
        })
        .collect()
}

/// A comparable address, or nothing for the front page of a site everyone shares.
fn page(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    let path = url.path().trim_end_matches('/');
    let shared = path.is_empty()
        && sites::all().iter().any(|site| {
            site.addresses("name").iter().any(|address| {
                address
                    .host_str()
                    .is_some_and(|other| other.strip_prefix("www.").unwrap_or(other) == host)
            })
        });
    (!shared).then(|| match url.query() {
        Some(query) => format!("{host}{path}?{query}"),
        None => format!("{host}{path}"),
    })
}

/// How a match was reached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trust {
    #[default]
    Found,
    /// Several things point to it, but no account links to it. Only for alt candidates.
    Inferred,
    /// Another matched account links to it or names it.
    Confirmed,
}

impl Trust {
    /// The label on a single finding. A profile detail takes the one of its account.
    pub fn word(self) -> &'static str {
        match self {
            Self::Found => "Found",
            Self::Inferred => "Inferred",
            Self::Confirmed => "Confirmed",
        }
    }

    /// A web page that clearly shows what was looked up is found, any other is a guess.
    pub fn of_hit(exact: bool) -> Self {
        if exact { Self::Found } else { Self::Inferred }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Found => "Found by username",
            Self::Inferred => "Inferred from what they have in common",
            Self::Confirmed => "Confirmed by a link from another account",
        }
    }
}

/// The trust in each match. Hidden matches confirm nothing.
pub fn trust(rows: &[Value]) -> Vec<Trust> {
    let mut named = BTreeSet::new();
    for row in rows.iter().filter(|row| row["removed"] != true) {
        let own = folded(&row["profile"]);
        let found = row["profile"]["details"]["found_links"].as_array();
        let found = found
            .into_iter()
            .flatten()
            .filter_map(|item| Url::parse(text(item, "url")).ok());
        let linked = links(row)
            .into_iter()
            .chain(found)
            .filter_map(|url| linked_account(&url));
        let mentioned = mentions(row)
            .into_iter()
            .filter_map(|(site, name)| Some(account(site?, &name)));
        named.extend(linked.chain(mentioned).filter(|key| *key != own));
    }
    rows.iter()
        .map(|row| {
            if row["discovery_method"] == "linked_profile"
                || named.contains(&folded(&row["profile"]))
            {
                Trust::Confirmed
            } else {
                Trust::Found
            }
        })
        .collect()
}

/// How much points to a match belonging to the same person as another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sign {
    None,
    /// Names, bios, pictures and one-way links can be copied by anyone.
    Weak,
    /// Two accounts link to each other, which takes access to both.
    Strong,
}

/// One line of the overview of how the matches connect.
#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    pub row: usize,
    pub depth: usize,
    /// What connects it to the line it stands under.
    pub why: String,
}

/// Things matches have in common: for each pair, seen from the first one.
#[derive(Default)]
pub struct Ties {
    pairs: BTreeMap<(usize, usize), BTreeSet<String>>,
    /// The first links to the second.
    linked: BTreeSet<(usize, usize)>,
}

impl Ties {
    fn add(&mut self, from: usize, to: usize, reason: String) {
        self.pairs.entry((from, to)).or_default().insert(reason);
    }

    /// What the first has in common with the second.
    pub fn between(&self, from: usize, to: usize) -> impl Iterator<Item = &str> {
        let reasons = self.pairs.get(&(from, to));
        reasons.into_iter().flatten().map(String::as_str)
    }

    pub fn clues(&self, row: usize) -> Vec<String> {
        let all: BTreeSet<_> = self
            .pairs
            .iter()
            .filter(|((from, _), _)| *from == row)
            .flat_map(|(_, reasons)| reasons.iter().cloned())
            .collect();
        all.into_iter().collect()
    }

    pub fn sign(&self, row: usize) -> Sign {
        if self
            .linked
            .iter()
            .any(|&(from, to)| from == row && self.linked.contains(&(to, from)))
        {
            Sign::Strong
        } else if self.pairs.keys().any(|(from, _)| *from == row) {
            Sign::Weak
        } else {
            Sign::None
        }
    }

    /// The connected matches as a list, each under the one it was reached from.
    pub fn tree(&self, rows: &[Value]) -> Vec<Step> {
        let shown = |row: usize| rows.get(row).is_some_and(|row| row["removed"] != true);
        let mut starts: Vec<_> = self
            .pairs
            .keys()
            .map(|(from, _)| *from)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|&row| shown(row))
            .collect();
        starts.sort_by_key(|&row| {
            let links = self.linked.iter().filter(|(from, _)| *from == row).count();
            (
                rows[row]["discovery_method"] == "linked_profile",
                std::cmp::Reverse(links),
            )
        });
        let mut seen = BTreeSet::new();
        let mut steps = Vec::new();
        for start in starts {
            if !seen.insert(start) {
                continue;
            }
            // Nearest first, so that each match stands under its most direct connection.
            let mut below = BTreeMap::<usize, Vec<usize>>::new();
            let mut queue = VecDeque::from([start]);
            while let Some(row) = queue.pop_front() {
                let mut next: Vec<_> = self
                    .pairs
                    .keys()
                    .filter(|(from, to)| *from == row && shown(*to))
                    .map(|(_, to)| *to)
                    .collect();
                next.sort_by_key(|&to| {
                    !(self.linked.contains(&(row, to)) || self.linked.contains(&(to, row)))
                });
                for to in next {
                    if seen.insert(to) {
                        below.entry(row).or_default().push(to);
                        queue.push_back(to);
                    }
                }
            }
            if below.is_empty() {
                continue;
            }
            let mut stack = vec![(start, None, 0)];
            while let Some((row, parent, depth)) = stack.pop() {
                let why = parent
                    .and_then(|parent| self.pairs.get(&(row, parent)))
                    .map(|reasons| reasons.iter().cloned().collect::<Vec<_>>().join("  ·  "))
                    .unwrap_or_default();
                steps.push(Step { row, depth, why });
                for &child in below.get(&row).into_iter().flatten().rev() {
                    stack.push((child, Some(row), depth + 1));
                }
            }
        }
        steps
    }
}

/// Compares every match with the others.
pub fn ties(rows: &[Value]) -> Ties {
    let mut found = Ties::default();
    let title = |index: usize| {
        let profile = &rows[index]["profile"];
        format!(
            "{} / {}",
            sites::title(text(profile, "platform")),
            text(profile, "username")
        )
    };
    let mut accounts = BTreeMap::<_, Vec<usize>>::new();
    for (index, row) in rows.iter().enumerate() {
        accounts
            .entry(folded(&row["profile"]))
            .or_default()
            .push(index);
    }
    let mut shared = BTreeMap::<(&str, String), BTreeSet<usize>>::new();
    for (index, row) in rows.iter().enumerate() {
        let own = folded(&row["profile"]);
        for url in links(row) {
            let account = linked_account(&url);
            if account.as_ref() == Some(&own) {
                continue;
            }
            for &other in account
                .as_ref()
                .and_then(|account| accounts.get(account))
                .into_iter()
                .flatten()
            {
                found.linked.insert((index, other));
                found.add(index, other, format!("Links to {}", title(other)));
                found.add(other, index, format!("Linked from {}", title(index)));
            }
            let address = match account {
                Some((platform, username)) => Some(format!("{platform}/{username}")),
                None => page(&url),
            };
            if let Some(address) = address {
                shared
                    .entry(("Same link", address))
                    .or_default()
                    .insert(index);
            }
        }
        for (site, username) in mentions(row) {
            let Some(key) = site.map(|site| account(site, &username)) else {
                continue;
            };
            for &other in accounts.get(&key).into_iter().flatten() {
                if key != own && !found.linked.contains(&(index, other)) {
                    found.add(index, other, format!("Mentions {}", title(other)));
                    found.add(other, index, format!("Mentioned by {}", title(index)));
                }
            }
        }
        let details = &row["profile"]["details"];
        let name = text(details, "display_name").to_lowercase();
        // A single word is usually just the username again.
        if name.contains(' ') && name.chars().count() >= 5 {
            shared.entry(("Same name", name)).or_default().insert(index);
        }
        let bio = text(details, "bio").to_lowercase();
        if bio.chars().count() >= 25 {
            shared.entry(("Same bio", bio)).or_default().insert(index);
        }
    }
    for ((kind, _), indexes) in shared {
        for &index in &indexes {
            for &other in indexes.iter().filter(|&&other| other != index) {
                found.add(index, other, format!("{kind} as {}", title(other)));
            }
        }
    }
    for (index, row) in rows.iter().enumerate() {
        for (other, other_row) in rows.iter().enumerate().skip(index + 1) {
            let (first, second) = (&row["profile"], &other_row["profile"]);
            // Accounts on one site can share that site's stand-in picture.
            if folded(first).0 != folded(second).0
                && picture::same_look(
                    text(&first["picture"], "hash"),
                    text(&second["picture"], "hash"),
                )
            {
                found.add(index, other, format!("Same picture as {}", title(other)));
                found.add(other, index, format!("Same picture as {}", title(index)));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clues(rows: &[Value]) -> Vec<Vec<String>> {
        let ties = ties(rows);
        (0..rows.len()).map(|row| ties.clues(row)).collect()
    }

    fn row(platform: &str, username: &str, details: Value) -> Value {
        json!({"profile":{"platform":platform,"username":username,
            "url":format!("https://example.invalid/{platform}/{username}"),"details":details}})
    }

    #[test]
    fn linked_accounts_are_suggested_once_and_only_when_unchecked() {
        let rows = [
            row(
                "github",
                "fixture",
                json!({"links":["https://twitter.com/Fixture_X","https://gitlab.com/known","https://example.org/"]}),
            ),
            row(
                "keybase",
                "fixture",
                json!({"links":["https://x.com/fixture_x","https://github.com/Fixture"]}),
            ),
        ];
        let checks = [json!({"platform":"GitLab","username":"known","outcome":"not_found"})];
        let leads = suggest(&rows, &checks);
        assert_eq!(
            leads[0],
            [
                Trail::Account(Lead {
                    platform: "X".into(),
                    username: "Fixture_X".into(),
                    source: "https://example.invalid/github/fixture".into(),
                }),
                Trail::Website("example.org".into()),
            ]
        );
        assert!(leads[1].is_empty());
    }

    #[test]
    fn harvested_links_are_suggested_with_the_page_that_shows_them() {
        let page = "https://www.twitch.tv/fixture/about";
        let link = |url: &str| json!({"url":url,"source":page});
        let rows = [row(
            "twitch",
            "fixture",
            json!({"found_links":[
                link("https://www.twitch.tv/Fixture"),
                link("https://www.youtube.com/fixture2"),
                link("https://www.youtube.com/@Fixture2"),
                link("https://x.com/known"),
                link("https://www.youtube.com/playlist?list=1"),
                link("https://discord.gg/abc")]}),
        )];
        let checks = [json!({"platform":"X","username":"Known","outcome":"match"})];
        assert_eq!(
            suggest(&rows, &checks)[0],
            [Trail::Account(Lead {
                platform: "YouTube".into(),
                username: "fixture2".into(),
                source: page.into(),
            })]
        );
    }

    #[test]
    fn similarities_are_reported_for_both_profiles() {
        let rows = [
            row(
                "github",
                "one",
                json!({"display_name":"Fixture Person","links":["https://www.example.org/me/","https://github.com/"]}),
            ),
            row(
                "gitlab",
                "two",
                json!({"display_name":"fixture person","links":["http://example.org/me","https://github.com/one","https://github.com/"]}),
            ),
            row("reddit", "one", json!({"display_name":"one"})),
        ];
        let clues = clues(&rows);
        assert_eq!(
            clues[0],
            [
                "Linked from GitLab / two",
                "Same link as GitLab / two",
                "Same name as GitLab / two"
            ]
        );
        assert_eq!(
            clues[1],
            [
                "Links to GitHub / one",
                "Same link as GitHub / one",
                "Same name as GitHub / one"
            ]
        );
        assert!(clues[2].is_empty());
    }

    #[test]
    fn copied_pictures_are_a_hint_only_across_sites() {
        let with = |platform: &str, username: &str, seed| {
            let mut row = row(platform, username, Value::Null);
            row["profile"]["picture"] = json!({"hash":picture::sample(seed).0});
            row
        };
        let clues = clues(&[
            with("github", "one", 1),
            with("gitlab", "two", 1),
            with("gitlab", "three", 1),
            with("lichess", "one", 5),
        ]);
        assert_eq!(clues[0].len(), 2);
        assert_eq!(clues[1], ["Same picture as GitHub / one"]);
        assert!(clues[3].is_empty());
    }

    fn trails(platform: &str, bio: &str) -> Vec<String> {
        let rows = [row(platform, "fixture", json!({"bio":bio}))];
        suggest(&rows, &[])[0]
            .iter()
            .map(|trail| match trail {
                Trail::Account(lead) => format!("{}/{}", lead.platform, lead.username),
                Trail::Name(name) => format!("@{name}"),
                Trail::Website(host) => host.clone(),
                Trail::Email(address) => address.clone(),
            })
            .collect()
    }

    #[test]
    fn a_bio_can_lead_to_accounts_websites_and_emails() {
        assert_eq!(
            trails(
                "gitlab",
                "IG: kim.example. Also snap - @kim_s and @other_name!"
            ),
            ["Instagram/kim.example", "Snapchat/kim_s", "@other_name"]
        );
        assert_eq!(
            trails("instagram", "with @friend.one"),
            ["Instagram/friend.one"]
        );
        assert_eq!(
            trails(
                "gitlab",
                "Mail kim@example.org, see (https://www.kim.example/me) or github.com/kim-ex."
            ),
            ["GitHub/kim-ex", "kim.example", "kim@example.org"]
        );
        for nothing in [
            "I love instagram models",
            "kim @gmail.com",
            "@kim@mastodon.example",
            "k**m@example.org",
            "https://github.com/kim/project https://discord.gg/abc https://me.github.io",
            "https://cut.example/of…",
            "ratio 3/4, and/or",
            "@fixture",
        ] {
            assert!(trails("gitlab", nothing).is_empty(), "{nothing}");
        }
    }

    #[test]
    fn only_accounts_that_visible_matches_mention_are_collected() {
        let bio = "ig: shared.name, @someone, https://example.org, kim@example.org";
        let mut rows = [
            row(
                "gitlab",
                "hidden",
                json!({"bio":format!("{bio} snap: only_hidden")}),
            ),
            row(
                "lichess",
                "shown",
                json!({"bio":bio,"links":["https://gitlab.com/hidden"]}),
            ),
        ];
        rows[0]["removed"] = json!(true);
        let names = |rows: &[Value]| -> Vec<_> {
            mentioned(rows, &[])
                .into_iter()
                .map(|lead| format!("{}/{}", lead.platform, lead.username))
                .collect()
        };
        assert_eq!(names(&rows), ["Instagram/shared.name"]);
        rows[1]["removed"] = json!(true);
        assert!(names(&rows).is_empty());
    }

    #[test]
    fn accounts_that_another_match_points_to_are_confirmed() {
        let mut rows = [
            row(
                "twitch",
                "fixture",
                json!({"bio":"ig: named","links":["https://github.com/Listed","https://www.twitch.tv/fixture"],
                    "found_links":[{"url":"https://x.com/harvested","source":"https://www.twitch.tv/fixture/about"}]}),
            ),
            row("instagram", "named", Value::Null),
            row("github", "listed", Value::Null),
            row("x", "harvested", Value::Null),
            row("gitlab", "fixture", Value::Null),
            row("gitlab", "followed", Value::Null),
        ];
        // Found by username and linked: the link wins.
        rows[2]["discovery_method"] = json!("exact_handle");
        rows[4]["discovery_method"] = json!("exact_handle");
        rows[5]["discovery_method"] = json!("linked_profile");
        use Trust::{Confirmed, Found};
        assert_eq!(
            trust(&rows),
            [Found, Confirmed, Confirmed, Confirmed, Found, Confirmed]
        );
        rows[0]["removed"] = json!(true);
        assert_eq!(trust(&rows), [Found, Found, Found, Found, Found, Confirmed]);
    }

    #[test]
    fn only_links_in_both_directions_are_a_strong_sign() {
        let rows = [
            row(
                "github",
                "one",
                json!({"links":["https://gitlab.com/two"],"display_name":"Fixture Person"}),
            ),
            row("gitlab", "two", json!({"links":["https://github.com/one"]})),
            // Copies the name and links to the real account.
            row(
                "lichess",
                "fake",
                json!({"links":["https://github.com/one"],"display_name":"Fixture Person"}),
            ),
            row("reddit", "one", Value::Null),
        ];
        let ties = ties(&rows);
        let signs: Vec<_> = (0..4).map(|row| ties.sign(row)).collect();
        assert_eq!(signs, [Sign::Strong, Sign::Strong, Sign::Weak, Sign::None]);
        let steps = ties.tree(&rows);
        let places: Vec<_> = steps.iter().map(|step| (step.row, step.depth)).collect();
        assert_eq!(places, [(0, 0), (1, 1), (2, 1)]);
        assert_eq!(
            steps[1].why,
            "Linked from GitHub / one  ·  Links to GitHub / one"
        );
    }

    #[test]
    fn hidden_matches_are_left_out_of_the_overview() {
        let mut rows = vec![
            row("github", "one", json!({"links":["https://gitlab.com/two"]})),
            row("gitlab", "two", json!({"bio":"ig: three"})),
            row("instagram", "three", Value::Null),
        ];
        assert_eq!(ties(&rows).tree(&rows).len(), 3);
        assert_eq!(ties(&rows).clues(2), ["Mentioned by GitLab / two"]);
        rows[1]["removed"] = json!(true);
        assert!(ties(&rows).tree(&rows).is_empty());
    }
}
