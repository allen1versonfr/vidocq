//! Alt accounts often keep the root of a username: "cinnasbored" and "barelycinna" both have
//! "cinna". This finds the root and makes usernames and web searches to try.

use std::collections::BTreeSet;

use reqwest::Url;

use crate::variants;

/// Words that people put around the root.
const FILLERS: [&str; 16] = [
    "alt", "backup", "barely", "bored", "its", "just", "not", "official", "only", "priv",
    "private", "real", "the", "tv", "xo", "xx",
];
/// Endings that are always tried.
const ENDINGS: [&str; 6] = ["bored", "2", "alt", "real", "tv", "xo"];
const MOST_ROOTS: usize = 2;
const MOST_NAMES: usize = 20;

/// The roots of one username, and the other words in it.
fn split(handle: &str) -> (Vec<String>, Vec<String>) {
    let (mut roots, mut words) = (Vec::new(), Vec::new());
    for token in variants::tokens(handle) {
        let mut rest = token.to_lowercase();
        // shortcut: only known words are peeled off, add to FILLERS when a root is missed.
        while let Some((word, left, ending)) = FILLERS.iter().find_map(|word| {
            let start = rest.strip_prefix(word).map(|left| (word, left, false));
            let end = || rest.strip_suffix(word).map(|left| (word, left, true));
            start.or_else(end).filter(|(_, left, _)| left.len() >= 4)
        }) {
            words.push((*word).to_owned());
            // "cinnasbored" is "cinna's bored".
            rest = match left.strip_suffix('s') {
                Some(owner) if ending && owner.len() >= 4 => owner.to_owned(),
                _ => left.to_owned(),
            };
        }
        if FILLERS.contains(&rest.as_str()) {
            words.push(rest);
        } else if rest.len() >= 4 && rest.chars().all(char::is_alphabetic) {
            roots.push(rest);
        }
    }
    (roots, words)
}

pub fn roots(handle: &str) -> Vec<String> {
    split(handle).0
}

fn first_roots(handles: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let all = handles.iter().flat_map(|handle| roots(handle));
    all.filter(|root| seen.insert(root.clone()))
        .take(MOST_ROOTS)
        .collect()
}

fn known_words(handles: &[String]) -> BTreeSet<String> {
    handles.iter().flat_map(|handle| split(handle).1).collect()
}

/// Usernames to check, without the ones already known.
pub fn names(handles: &[String]) -> Vec<String> {
    let roots = first_roots(handles);
    let mut endings = known_words(handles);
    endings.extend(ENDINGS.map(str::to_owned));
    let mut seen: BTreeSet<_> = handles.iter().map(|handle| handle.to_lowercase()).collect();
    // Every root gets an ending before any root gets the next one.
    std::iter::once("")
        .chain(endings.iter().map(String::as_str))
        .flat_map(|ending| roots.iter().map(move |root| format!("{root}{ending}")))
        .filter(|name| variants::usable(name) && seen.insert(name.clone()))
        .take(MOST_NAMES)
        .collect()
}

/// Web searches for the user to open, and where each one leads.
pub fn searches(handles: &[String]) -> Vec<(String, String)> {
    let words = known_words(handles);
    let mut queries = Vec::new();
    for root in first_roots(handles) {
        queries.push(format!("site:instagram.com \"{root}\""));
        queries.extend(words.iter().map(|word| format!("\"{root}\" {word}")));
    }
    queries
        .into_iter()
        .filter_map(|query| {
            let url = Url::parse_with_params("https://www.google.com/search", [("q", &query)]);
            url.ok().map(|url| (query, url.into()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_root_gives_usernames_and_searches() {
        assert_eq!(roots("cinnasbored"), ["cinna"]);
        assert_eq!(roots("barelycinna"), ["cinna"]);
        assert_eq!(roots("Cinna_bored22"), ["cinna"]);
        assert_eq!(roots("justin"), ["justin"]);
        let known = ["cinnasbored".to_owned()];
        let tried = names(&known);
        for name in ["cinna", "cinnabored", "cinna2", "cinnaalt", "cinnaxo"] {
            assert!(tried.contains(&name.to_owned()), "{name} in {tried:?}");
        }
        let found = searches(&known);
        assert_eq!(found[0].0, "site:instagram.com \"cinna\"");
        assert_eq!(found[1].0, "\"cinna\" bored");
        assert!(
            found[0]
                .1
                .starts_with("https://www.google.com/search?q=site")
        );
        assert!(names(&["x1".to_owned()]).is_empty());
    }
}
