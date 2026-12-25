//! The usernames the user keeps an eye on, and the feed of what changed about them.
//! Nothing is asked on the web here: `App` runs the checks, one after the other.

use std::{collections::VecDeque, path::Path};

use serde::{Deserialize, Serialize};

use crate::{app_log, changes::Change, media};

const FILE: &str = "watch.json";
/// The file is written after every check and the whole feed is drawn at once, so it must stay
/// small. Older changes are still in the saved searches under History.
/// shortcut: "No changes." lines count too, so many quiet checks push out older changes; keep
/// those lines only for the latest check when that bothers somebody.
pub const FEED_MOST: usize = 200;

pub const NO_CHANGES: &str = "No changes.";
const NOTHING_BEFORE: &str = "First check. Changes show up from the next one.";

/// One watched search.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    /// What was searched: a username, or several with commas between them.
    pub query: String,
    /// The saved search that the next check is compared with. Nothing before the first check.
    pub record: Option<i64>,
    /// When that search was made (UTC). Empty before the first check.
    pub checked_at: String,
    /// Why the latest check gave nothing. Empty when it worked.
    pub problem: String,
}

/// One line of the feed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Line {
    /// When the check of the whole list was started (UTC).
    pub at: String,
    pub query: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watch {
    pub items: Vec<Item>,
    /// The oldest first.
    pub feed: Vec<Line>,
}

/// Capital letters make no difference.
pub fn same(first: &str, second: &str) -> bool {
    first.trim().to_lowercase() == second.trim().to_lowercase()
}

/// What the feed says about one check. `changes` is nothing when there was no earlier search.
pub fn lines(at: &str, query: &str, changes: Option<&[Change]>) -> Vec<Line> {
    let texts = match changes {
        None => vec![NOTHING_BEFORE],
        Some([]) => vec![NO_CHANGES],
        Some(changes) => changes.iter().map(|change| change.text.as_str()).collect(),
    };
    let line = |text: &str| Line {
        at: at.to_owned(),
        query: query.to_owned(),
        text: text.to_owned(),
    };
    texts.into_iter().map(line).collect()
}

impl Watch {
    /// A missing or damaged file counts as an empty list.
    pub fn load(folder: &Path) -> Self {
        let Ok(bytes) = std::fs::read(folder.join(FILE)) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            app_log::note("Watch list: the saved list is damaged");
            Self::default()
        })
    }

    pub fn save(&self, folder: &Path) -> Result<(), String> {
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("The folder could not be made ({error})"))?;
        let text = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        media::write(folder, FILE, &text)
    }

    pub fn has(&self, query: &str) -> bool {
        self.items.iter().any(|item| same(&item.query, query))
    }

    /// Returns false when it is already there.
    pub fn add(&mut self, item: Item) -> bool {
        let new = !item.query.trim().is_empty() && !self.has(&item.query);
        if new {
            self.items.push(item);
        }
        new
    }

    /// Its lines stay in the feed.
    pub fn remove(&mut self, query: &str) {
        self.items.retain(|item| !same(&item.query, query));
    }

    pub fn item(&mut self, query: &str) -> Option<&mut Item> {
        self.items.iter_mut().find(|item| same(&item.query, query))
    }

    pub fn append(&mut self, lines: Vec<Line>) {
        self.feed.extend(lines);
        let extra = self.feed.len().saturating_sub(FEED_MOST);
        self.feed.drain(..extra);
    }
}

/// How one check ended.
pub struct Checked {
    /// The new saved search.
    pub record: i64,
    /// When it was made (UTC).
    pub at: String,
    /// Nothing when there was no earlier search to compare with.
    pub changes: Option<Vec<Change>>,
}

/// One go through the list.
pub struct Round {
    at: String,
    waiting: VecDeque<String>,
    current: String,
}

impl Round {
    pub fn new(watch: &Watch, at: String) -> Self {
        Self {
            at,
            waiting: watch.items.iter().map(|item| item.query.clone()).collect(),
            current: String::new(),
        }
    }

    /// The search that is being checked, and how many come after it.
    pub fn progress(&self) -> (&str, usize) {
        (&self.current, self.waiting.len())
    }

    /// The next one to check. What was removed from the list meanwhile is skipped.
    pub fn next(&mut self, watch: &mut Watch) -> Option<Item> {
        while let Some(query) = self.waiting.pop_front() {
            if let Some(item) = watch.item(&query) {
                self.current = query;
                return Some(item.clone());
            }
        }
        None
    }

    /// Takes in how the current check ended. After a failed one, the next check is still
    /// compared with the last search that worked.
    pub fn finished(&self, watch: &mut Watch, result: Result<Checked, String>) {
        let Some(item) = watch.item(&self.current) else {
            return;
        };
        match result {
            Ok(checked) => {
                item.record = Some(checked.record);
                item.checked_at = checked.at;
                item.problem.clear();
                watch.append(lines(&self.at, &self.current, checked.changes.as_deref()));
            }
            Err(problem) => item.problem = problem,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::Kind;

    const AT: &str = "2026-01-02T03:04:05Z";

    fn item(query: &str) -> Item {
        Item {
            query: query.into(),
            ..Item::default()
        }
    }

    fn change(text: &str) -> Change {
        Change {
            kind: Kind::Changed,
            text: text.into(),
        }
    }

    fn checked(record: i64, changes: Option<Vec<Change>>) -> Result<Checked, String> {
        Ok(Checked {
            record,
            at: "2026-01-02T03:05:00Z".into(),
            changes,
        })
    }

    #[test]
    fn the_list_and_the_feed_are_read_back() {
        let folder = tempfile::tempdir().unwrap();
        // The folder of the app may not be there yet.
        let folder = folder.path().join("Vidocq");
        assert_eq!(Watch::load(&folder), Watch::default());
        let mut watch = Watch::default();
        watch.add(Item {
            record: Some(7),
            checked_at: AT.into(),
            problem: "Fictional problem".into(),
            ..item("fixture")
        });
        watch.append(lines(AT, "fixture", Some(&[])));
        watch.save(&folder).unwrap();
        assert_eq!(Watch::load(&folder), watch);
    }

    #[test]
    fn a_damaged_file_counts_as_none_and_can_be_replaced() {
        let folder = tempfile::tempdir().unwrap();
        for damaged in ["damaged", "[]", r#"{"items":7}"#] {
            std::fs::write(folder.path().join(FILE), damaged).unwrap();
            assert_eq!(Watch::load(folder.path()), Watch::default(), "{damaged}");
        }
        let mut watch = Watch::default();
        watch.add(item("fixture"));
        watch.save(folder.path()).unwrap();
        assert_eq!(Watch::load(folder.path()), watch);
    }

    #[test]
    fn a_name_is_listed_once_and_can_be_removed() {
        let mut watch = Watch::default();
        assert!(watch.add(item("Fixture")));
        assert!(!watch.add(item("fixture")));
        assert!(!watch.add(item(" FIXTURE ")));
        assert!(!watch.add(item(" ")));
        assert!(watch.add(item("other")));
        assert_eq!(watch.items, [item("Fixture"), item("other")]);
        assert!(watch.has("fixture"));
        watch.remove("fixture");
        assert_eq!(watch.items, [item("other")]);
        assert!(!watch.has("Fixture"));
        assert!(watch.add(item("fixture")));
    }

    #[test]
    fn the_feed_keeps_the_newest_lines() {
        let mut watch = Watch::default();
        let texts = |range: std::ops::Range<usize>| -> Vec<_> {
            range.map(|number| change(&number.to_string())).collect()
        };
        watch.append(lines(AT, "fixture", Some(&texts(0..150))));
        assert_eq!(watch.feed.len(), 150);
        watch.append(lines(AT, "fixture", Some(&texts(150..250))));
        assert_eq!(watch.feed.len(), 200);
        assert_eq!(watch.feed[0].text, "50");
        assert_eq!(watch.feed[199].text, "249");
    }

    #[test]
    fn changes_become_dated_lines() {
        let line = |text: &str| Line {
            at: AT.into(),
            query: "fixture".into(),
            text: text.into(),
        };
        let changes = [
            change("GitHub / fixture: New link"),
            change("GitLab / fixture: gone"),
        ];
        assert_eq!(
            lines(AT, "fixture", Some(&changes)),
            [
                line("GitHub / fixture: New link"),
                line("GitLab / fixture: gone")
            ]
        );
        assert_eq!(lines(AT, "fixture", Some(&[])), [line(NO_CHANGES)]);
        assert_eq!(lines(AT, "fixture", None), [line(NOTHING_BEFORE)]);
    }

    #[test]
    fn everything_on_the_list_is_checked_in_turn() {
        let mut watch = Watch::default();
        for query in ["first", "broken", "removed", "last"] {
            watch.add(Item {
                record: Some(1),
                checked_at: AT.into(),
                ..item(query)
            });
        }
        let mut round = Round::new(&watch, AT.into());
        assert_eq!(round.next(&mut watch).unwrap().query, "first");
        assert_eq!(round.progress(), ("first", 3));
        round.finished(&mut watch, checked(5, Some(vec![change("Bio changed")])));
        assert_eq!(watch.items[0].record, Some(5));
        assert_eq!(watch.items[0].checked_at, "2026-01-02T03:05:00Z");

        // A failed check keeps the search to compare with, says why, and doesn't end the round.
        assert_eq!(round.next(&mut watch).unwrap().query, "broken");
        round.finished(&mut watch, Err("Fictional problem".into()));
        assert_eq!(watch.items[1].record, Some(1));
        assert_eq!(watch.items[1].checked_at, AT);
        assert_eq!(watch.items[1].problem, "Fictional problem");

        watch.remove("removed");
        assert_eq!(round.next(&mut watch).unwrap().query, "last");
        // Removed while it was being checked.
        watch.remove("last");
        round.finished(&mut watch, checked(6, Some(Vec::new())));
        assert!(round.next(&mut watch).is_none());
        let texts: Vec<_> = watch.feed.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["Bio changed"]);

        // A problem is gone once a check works.
        let mut round = Round::new(&watch, AT.into());
        round.next(&mut watch);
        round.next(&mut watch);
        round.finished(&mut watch, checked(8, None));
        assert_eq!(
            (watch.items[1].record, watch.items[1].problem.as_str()),
            (Some(8), "")
        );
    }
}
