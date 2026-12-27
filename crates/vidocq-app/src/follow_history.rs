//! Every follow list that was ever saved for a profile, and what changed between them.
//! Snapshots are only added, never changed.

use std::{collections::HashMap, io::ErrorKind, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    follows::{self, Follows, List},
    media,
};

/// One list as it was saved after one run.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Snapshot {
    /// UTC.
    pub fetched_at: String,
    pub names: Vec<String>,
    /// Names are missing that no run had read yet.
    #[serde(default)]
    pub partial: bool,
}

/// The snapshots of both lists of one profile, the oldest first.
// shortcut: every snapshot holds all its names in one file; store only the differences when
// files of often-checked big profiles get slow to read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct History {
    following: Vec<Snapshot>,
    followers: Vec<Snapshot>,
}

/// What changed in one list from the run before to the newest one.
#[derive(Debug, PartialEq, Eq)]
pub struct Diff {
    /// When the run before was, and the newest one. A change happened between the two.
    pub from: String,
    pub to: String,
    pub followed: Vec<String>,
    pub unfollowed: Vec<String>,
}

/// When each name was on a saved list for the first time.
pub type FirstSeen = HashMap<String, String>;

impl History {
    pub fn snapshots(&self, list: List) -> &[Snapshot] {
        match list {
            List::Following => &self.following,
            List::Followers => &self.followers,
        }
    }

    fn add(&mut self, follows: &Follows) {
        let snapshot = |names: &[String], partial| Snapshot {
            fetched_at: follows.fetched_at.clone(),
            names: names.to_vec(),
            partial,
        };
        self.following
            .push(snapshot(&follows.following, follows.following_partial));
        self.followers
            .push(snapshot(&follows.followers, follows.followers_partial));
    }

    /// Compares the newest snapshot with the one before. Nothing when there is only one.
    pub fn diff(&self, list: List) -> Option<Diff> {
        let [.., old, new] = self.snapshots(list) else {
            return None;
        };
        Some(Self::between(old, new))
    }

    /// The changes of every run after `since`, the oldest first.
    pub fn diffs_since(&self, list: List, since: &str) -> Vec<Diff> {
        self.snapshots(list)
            .windows(2)
            .filter(|pair| *pair[1].fetched_at >= *since)
            .map(|pair| Self::between(&pair[0], &pair[1]))
            .collect()
    }

    fn between(old: &Snapshot, new: &Snapshot) -> Diff {
        let (mut followed, mut unfollowed) = follows::difference(&old.names, &new.names);
        if old.partial {
            followed.clear();
        }
        if new.partial {
            unfollowed.clear();
        }
        Diff {
            from: old.fetched_at.clone(),
            to: new.fetched_at.clone(),
            followed,
            unfollowed,
        }
    }

    pub fn first_seen(&self, list: List) -> FirstSeen {
        let mut seen = FirstSeen::new();
        for snapshot in self.snapshots(list) {
            for name in &snapshot.names {
                seen.entry(name.clone())
                    .or_insert_with(|| snapshot.fetched_at.clone());
            }
        }
        seen
    }
}

/// "@name", with the day it was first seen where that is known.
pub fn label(name: &str, first_seen: &FirstSeen) -> String {
    match first_seen.get(name).and_then(|time| time.get(..10)) {
        Some(day) => format!("@{name}  ·  first seen {day}"),
        None => format!("@{name}"),
    }
}

/// The history of this profile. A missing file is an empty history. A damaged one is an
/// error, so that nothing writes over it.
pub fn load(root: &Path, platform: &str, username: &str) -> Result<History, String> {
    let (folder, name) = follows::place(root, platform, username, "history");
    match std::fs::read(folder.join(name)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("The history file is damaged ({error})")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(History::default()),
        Err(error) => Err(format!("The history file could not be read ({error})")),
    }
}

/// Adds the newest lists. `before` are the lists that were saved until now. They are added
/// first when the history doesn't have them, as with lists from an earlier Vidocq.
pub fn record(root: &Path, before: Option<&Follows>, newest: &Follows) -> Result<History, String> {
    let mut history = load(root, &newest.platform, &newest.username)?;
    if let Some(before) = before
        && history
            .following
            .last()
            .is_none_or(|last| last.fetched_at < before.fetched_at)
    {
        history.add(before);
    }
    history.add(newest);
    let (folder, name) = follows::place(root, &newest.platform, &newest.username, "history");
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let text = serde_json::to_vec(&history).map_err(|error| error.to_string())?;
    media::write(&folder, &name, &text)?;
    Ok(history)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lists(fetched_at: &str, following: &[&str]) -> Follows {
        Follows {
            platform: "instagram".into(),
            username: "fixture".into(),
            fetched_at: fetched_at.into(),
            following: following.iter().map(|name| (*name).to_owned()).collect(),
            ..Follows::default()
        }
    }

    #[test]
    fn every_snapshot_is_kept_and_the_newest_two_are_compared() {
        let root = tempfile::tempdir().unwrap();
        let first = lists("2026-01-01T00:00:00Z", &["a", "b"]);
        let second = lists("2026-02-01T00:00:00Z", &["b"]);
        let third = lists("2026-03-01T00:00:00Z", &["b", "a", "c"]);
        let one = record(root.path(), None, &first).unwrap();
        assert_eq!(one.diff(List::Following), None);
        record(root.path(), Some(&first), &second).unwrap();
        record(root.path(), Some(&second), &third).unwrap();

        let history = load(root.path(), "instagram", "fixture").unwrap();
        assert_eq!(history.snapshots(List::Following).len(), 3);
        assert_eq!(history.snapshots(List::Followers).len(), 3);
        let diff = history.diff(List::Following).unwrap();
        assert_eq!((diff.from, diff.to), (second.fetched_at, third.fetched_at));
        assert_eq!(diff.followed, ["a", "c"]);
        assert!(diff.unfollowed.is_empty());
        // Followed again, so the first time still counts.
        let seen = history.first_seen(List::Following);
        assert_eq!(label("a", &seen), "@a  ·  first seen 2026-01-01");
        assert_eq!(label("unknown", &seen), "@unknown");
    }

    #[test]
    fn lists_from_before_the_history_are_its_start() {
        let root = tempfile::tempdir().unwrap();
        let before = lists("2026-01-01T00:00:00Z", &["a"]);
        let newest = lists("2026-02-01T00:00:00Z", &["b"]);
        let history = record(root.path(), Some(&before), &newest).unwrap();
        let diff = history.diff(List::Following).unwrap();
        assert_eq!(
            (diff.followed, diff.unfollowed),
            (vec!["b".into()], vec!["a".to_owned()])
        );
    }

    #[test]
    fn a_partial_snapshot_invents_no_changes() {
        let mut history = History::default();
        let short = Follows {
            following_partial: true,
            ..lists("2026-01-01T00:00:00Z", &["a"])
        };
        history.add(&short);
        history.add(&lists("2026-02-01T00:00:00Z", &["a", "b"]));
        assert!(history.diff(List::Following).unwrap().followed.is_empty());
        history.add(&short);
        assert!(history.diff(List::Following).unwrap().unfollowed.is_empty());
    }

    #[test]
    fn a_damaged_history_is_left_as_it_is() {
        let root = tempfile::tempdir().unwrap();
        let (folder, name) = follows::place(root.path(), "instagram", "fixture", "history");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(&name), "damaged").unwrap();
        assert!(record(root.path(), None, &lists("", &["a"])).is_err());
        assert_eq!(std::fs::read(folder.join(name)).unwrap(), b"damaged");
    }
}
