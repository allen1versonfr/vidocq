//! Follow-up suggestions and similarities, computed only from what matched profiles say publicly.

use std::collections::{BTreeMap, BTreeSet};

use reqwest::Url;
use serde_json::Value;

use crate::{investigation::account_key, picture, sites};

/// An account a matched profile links to that has not been looked up yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lead {
    pub platform: String,
    pub username: String,
    /// The profile that contains the link.
    pub source: String,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn links(row: &Value) -> Vec<Url> {
    row["profile"]["details"]["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|link| Url::parse(link.as_str()?).ok())
        .collect()
}

/// Account keys with the username folded, because links rarely keep its exact case.
fn folded(value: &Value) -> (String, String) {
    let (platform, username) = account_key(value);
    (platform, username.to_lowercase())
}

fn linked_account(url: &Url) -> Option<(String, String)> {
    let (site, username) = sites::recognize(url)?;
    Some(folded(
        &serde_json::json!({"platform":site.name,"username":username}),
    ))
}

/// Suggestions per row. Nothing is looked up until the person asks for it.
pub fn suggest(rows: &[Value], checks: &[Value]) -> Vec<Vec<Lead>> {
    let known: BTreeSet<_> = checks
        .iter()
        .map(folded)
        .chain(rows.iter().map(|row| folded(&row["profile"])))
        .collect();
    let mut offered = BTreeSet::new();
    rows.iter()
        .map(|row| {
            links(row)
                .iter()
                .filter_map(|url| {
                    let key = linked_account(url)?;
                    let (site, username) = sites::recognize(url)?;
                    (!known.contains(&key) && offered.insert(key)).then(|| Lead {
                        platform: site.name.clone(),
                        username,
                        source: text(&row["profile"], "url").to_owned(),
                    })
                })
                .collect()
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

/// Things two matches have in common. These are hints: names, bios and links can be copied.
pub fn clues(rows: &[Value]) -> Vec<Vec<String>> {
    let mut found = vec![BTreeSet::new(); rows.len()];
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
                found[index].insert(format!("Links to {}", title(other)));
                found[other].insert(format!("Linked from {}", title(index)));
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
                found[index].insert(format!("{kind} as {}", title(other)));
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
                found[index].insert(format!("Same picture as {}", title(other)));
                found[other].insert(format!("Same picture as {}", title(index)));
            }
        }
    }
    found
        .into_iter()
        .map(|clues| clues.into_iter().collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        assert_eq!(leads[0].len(), 1);
        assert_eq!(leads[0][0].platform, "X");
        assert_eq!(leads[0][0].username, "Fixture_X");
        assert_eq!(leads[0][0].source, "https://example.invalid/github/fixture");
        assert!(leads[1].is_empty());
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
}
