//! Whom several accounts of one person follow, read from the saved follow lists.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::{follows, sites};

/// Someone at least two of the accounts follow.
#[derive(Debug, PartialEq, Eq)]
pub struct Shared {
    pub name: String,
    /// The accounts that follow them, such as "Instagram / name".
    pub followed_by: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Circle {
    /// The accounts whose saved lists were read.
    pub read: Vec<String>,
    /// Followed by the most accounts first.
    pub shared: Vec<Shared>,
    /// One of the lists may have names missing.
    pub incomplete: bool,
}

/// `accounts` are (platform, username) in small letters; one may come more than once.
pub fn find(root: &Path, accounts: &BTreeSet<(String, String)>) -> Circle {
    let mut circle = Circle::default();
    // By site and name: the same name on two sites may be two different people.
    let mut followers: BTreeMap<(&str, String), Vec<String>> = BTreeMap::new();
    for (platform, username) in accounts {
        let Some(lists) = follows::saved(root, platform, username) else {
            continue;
        };
        let label = format!("{} / {username}", sites::title(platform));
        circle.incomplete |= lists.incomplete();
        for name in lists.following {
            let name = name.to_lowercase();
            // Her own accounts are not her circle.
            if accounts.contains(&(platform.clone(), name.clone())) {
                continue;
            }
            let by = followers.entry((platform, name)).or_default();
            if by.last() != Some(&label) {
                by.push(label.clone());
            }
        }
        circle.read.push(label);
    }
    circle.shared = followers
        .into_iter()
        .filter(|(_, followed_by)| followed_by.len() > 1)
        .map(|((_, name), followed_by)| Shared { name, followed_by })
        .collect();
    // Stable, so equal counts stay in the order of site and name.
    circle
        .shared
        .sort_by_key(|shared| std::cmp::Reverse(shared.followed_by.len()));
    circle
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::follows::Follows;

    #[test]
    fn shared_accounts_are_ranked_by_how_many_follow_them() {
        let root = tempfile::tempdir().unwrap();
        let save = |platform: &str, username: &str, following: &[&str], partial| {
            let lists = Follows {
                platform: platform.into(),
                username: username.into(),
                following: following.iter().map(|name| (*name).to_owned()).collect(),
                following_partial: partial,
                ..Follows::default()
            };
            follows::save(root.path(), &lists).unwrap();
        };
        save(
            "instagram",
            "one",
            &["zoe", "Amy", "amy", "two", "solo"],
            false,
        );
        save("instagram", "two", &["amy", "zoe", "one"], false);
        save("instagram", "three", &["zoe"], true);
        // Another site: its "amy" may be somebody else.
        save("tiktok", "one", &["amy", "solo"], false);
        // Saved, but not an account of this person.
        save("instagram", "stranger", &["solo"], false);

        let account = |platform: &str, name: &str| (platform.to_owned(), name.to_owned());
        let accounts = BTreeSet::from([
            account("instagram", "one"),
            account("instagram", "two"),
            account("instagram", "three"),
            account("tiktok", "one"),
            account("github", "one"),
        ]);
        let circle = find(root.path(), &accounts);
        let shared: Vec<_> = circle
            .shared
            .iter()
            .map(|shared| (shared.name.as_str(), shared.followed_by.join(", ")))
            .collect();
        assert_eq!(
            shared,
            [
                (
                    "zoe",
                    "Instagram / one, Instagram / three, Instagram / two".to_owned()
                ),
                ("amy", "Instagram / one, Instagram / two".to_owned()),
            ]
        );
        assert_eq!(circle.read.len(), 4);
        assert!(circle.incomplete);
    }

    #[test]
    fn no_saved_lists_give_an_empty_circle() {
        let root = tempfile::tempdir().unwrap();
        let accounts = BTreeSet::from([("instagram".to_owned(), "one".to_owned())]);
        assert_eq!(find(root.path(), &accounts), Circle::default());
    }
}
