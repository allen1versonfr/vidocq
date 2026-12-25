//! What is different between two runs of the same search.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::{
    clips_page::grouped,
    investigation::{account_key, describe, unanswered},
    picture,
    profile_details::COUNTS,
    sites,
};

/// With fewer posts than this, an empty profile says little.
const WIPE_MINIMUM: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    New,
    /// The same account under another username.
    Renamed,
    Gone,
    Changed,
    /// No conclusion: one of the two runs got no answer.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub kind: Kind,
    pub text: String,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn by_account(rows: &[Value]) -> BTreeMap<(String, String), &Value> {
    rows.iter()
        .map(|row| (account_key(&row["profile"]), row))
        .collect()
}

fn answers(checks: &[Value]) -> BTreeMap<(String, String), Vec<&Value>> {
    let mut answers = BTreeMap::<_, Vec<_>>::new();
    for check in checks {
        answers.entry(account_key(check)).or_default().push(check);
    }
    answers
}

fn answered(answers: Option<&Vec<&Value>>, outcome: &str) -> bool {
    answers.is_some_and(|checks| checks.iter().any(|check| check["outcome"] == outcome))
}

/// Accounts that have another username now, as old and new account. Only the site's own
/// account ID counts, never names, bios or pictures that look alike.
fn renames(
    before: &BTreeMap<(String, String), &Value>,
    after: &BTreeMap<(String, String), &Value>,
    new_answers: &BTreeMap<(String, String), Vec<&Value>>,
) -> BTreeMap<(String, String), (String, String)> {
    // Platform and account ID. Nothing for a row without an ID or one that the user hid.
    let identity = |key: &(String, String), row: &Value| {
        let id = text(&row["profile"]["details"], "account_id");
        (!id.trim().is_empty() && row["removed"] != true).then(|| (key.0.clone(), id.to_owned()))
    };
    let mut appeared = BTreeMap::new();
    for (key, row) in after {
        if !before.contains_key(key)
            && answered(new_answers.get(key), "match")
            && let Some(identity) = identity(key, row)
        {
            appeared.entry(identity).or_insert(key);
        }
    }
    before
        .iter()
        .filter(|(key, _)| {
            !after.contains_key(*key) && answered(new_answers.get(*key), "not_found")
        })
        .filter_map(|(key, row)| {
            let new = *appeared.get(&identity(key, row)?)?;
            Some((key.clone(), new.clone()))
        })
        .collect()
}

fn links(details: &Value) -> BTreeSet<&str> {
    details["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Only numbers that both runs have are compared. A missing one was not read, which is not zero.
fn count_changes(before: &Value, after: &Value) -> Vec<String> {
    let mut changes = Vec::new();
    for (key, label) in COUNTS {
        let (Some(old), Some(new)) = (before[key].as_u64(), after[key].as_u64()) else {
            continue;
        };
        if old == new {
            continue;
        }
        let (was, now) = (grouped(old), grouped(new));
        changes.push(match (old, new) {
            (0, _) => format!("{label} added: {now}"),
            (_, 0) => format!("{label} removed: was {was}, now 0"),
            _ => format!("{label} changed from {was} to {now}"),
        });
        if key == "posts" && old >= WIPE_MINIMUM && new == 0 {
            changes.push(format!(
                "Content looks wiped: posts went from {was} to {now}"
            ));
        }
    }
    changes
}

fn profile_changes(old: &Value, new: &Value) -> Vec<String> {
    let mut changes = Vec::new();
    let (before, after) = (&old["profile"]["details"], &new["profile"]["details"]);
    // Without details on both sides, an engine that reads none would look like a change.
    if before.is_object() && after.is_object() {
        for (key, label) in [
            ("display_name", "Name"),
            ("bio", "Bio"),
            ("location", "Location"),
            ("email", "Email"),
            ("account_id", "Account ID"),
        ] {
            match (text(before, key), text(after, key)) {
                (before, after) if before == after => {}
                ("", after) => changes.push(format!("{label} added: {after}")),
                (before, "") => changes.push(format!("{label} removed. It was: {before}")),
                (before, after) => {
                    changes.push(format!("{label} changed from \"{before}\" to \"{after}\""));
                }
            }
        }
        changes.extend(count_changes(before, after));
        let (before, after) = (links(before), links(after));
        changes.extend(
            after
                .difference(&before)
                .map(|link| format!("New link: {link}")),
        );
        changes.extend(
            before
                .difference(&after)
                .map(|link| format!("Link removed: {link}")),
        );
    }
    let (before, after) = (&old["profile"]["picture"], &new["profile"]["picture"]);
    if before.is_object()
        && after.is_object()
        && !picture::same_look(text(before, "hash"), text(after, "hash"))
    {
        changes.push("Profile picture changed".into());
    }
    changes
}

pub fn compare(
    old_rows: &[Value],
    old_checks: &[Value],
    rows: &[Value],
    checks: &[Value],
) -> Vec<Change> {
    let (before, after) = (by_account(old_rows), by_account(rows));
    let (old_answers, new_answers) = (answers(old_checks), answers(checks));
    let absent = |answers| answered(answers, "not_found");
    let renames = renames(&before, &after, &new_answers);
    let renamed: BTreeSet<_> = renames.values().collect();
    let title = |row: &Value| {
        format!(
            "{} / {}",
            sites::title(text(&row["profile"], "platform")),
            text(&row["profile"], "username")
        )
    };
    // The user already said these are not of interest.
    let hidden = |row: &Value| row["removed"] == true;
    let mut changes = Vec::new();
    for (key, row) in &after {
        if hidden(row) || renamed.contains(key) {
            continue;
        }
        let name = title(row);
        match before.get(key) {
            Some(old) => {
                changes.extend(profile_changes(old, row).into_iter().map(|change| Change {
                    kind: Kind::Changed,
                    text: format!("{name}: {change}"),
                }))
            }
            None if absent(old_answers.get(key)) => changes.push(Change {
                kind: Kind::New,
                text: format!("{name}: this account is new since last time"),
            }),
            None if !old_answers.contains_key(key) => changes.push(Change {
                kind: Kind::Unknown,
                text: format!("{name}: found now. It was not asked last time"),
            }),
            None => changes.push(Change {
                kind: Kind::Unknown,
                text: format!("{name}: found now, but it couldn't be checked last time"),
            }),
        }
    }
    for (key, row) in &before {
        if after.contains_key(key) || hidden(row) {
            continue;
        }
        let name = title(row);
        if let Some(new) = renames.get(key) {
            changes.push(Change {
                kind: Kind::Renamed,
                text: format!("{name}: renamed to {} (same account ID)", title(after[new])),
            });
            continue;
        }
        let answers = new_answers.get(key);
        changes.push(if absent(answers) {
            Change {
                kind: Kind::Gone,
                text: format!("{name}: the account is gone. It may be deleted or renamed"),
            }
        } else {
            let reason = answers
                .and_then(|checks| checks.iter().find(|check| unanswered(check)))
                .map_or("It was not asked", |check| describe(check));
            Change {
                kind: Kind::Unknown,
                text: format!("{name}: found last time, but no answer now. {reason}"),
            }
        });
    }
    changes.sort_by(|a, b| (a.kind, &a.text).cmp(&(b.kind, &b.text)));
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(platform: &str, details: Value) -> Value {
        json!({"profile":{"platform":platform,"username":"fixture","details":details}})
    }

    fn check(platform: &str, outcome: &str) -> Value {
        json!({"platform":platform,"username":"fixture","outcome":outcome})
    }

    #[test]
    fn a_failed_check_is_never_reported_as_a_deleted_account() {
        let old_rows = [
            row(
                "github",
                json!({"bio":"old","links":["https://example.org/"]}),
            ),
            row("gitlab", Value::Null),
            row("lichess", Value::Null),
        ];
        let old_checks = [
            check("GitHub", "match"),
            check("GitLab", "match"),
            check("Lichess", "match"),
            check("Keybase", "not_found"),
            check("Scratch", "blocked"),
        ];
        let rows = [
            row(
                "github",
                json!({"bio":"new","links":["https://example.net/"]}),
            ),
            row("keybase", Value::Null),
            row("scratch", Value::Null),
        ];
        let checks = [
            check("GitHub", "match"),
            check("GitLab", "not_found"),
            check("Lichess", "blocked"),
            check("Keybase", "match"),
            check("Scratch", "match"),
        ];
        let changes = compare(&old_rows, &old_checks, &rows, &checks);
        let of = |kind| {
            changes
                .iter()
                .filter(|change| change.kind == kind)
                .map(|change| change.text.as_str())
                .collect::<Vec<_>>()
        };
        assert!(of(Kind::New)[0].starts_with("Keybase / fixture"));
        assert_eq!(of(Kind::Gone).len(), 1);
        assert!(of(Kind::Gone)[0].starts_with("GitLab"));
        assert_eq!(of(Kind::Changed).len(), 3);
        assert_eq!(of(Kind::Unknown).len(), 2);
        assert!(compare(&rows, &checks, &rows, &checks).is_empty());
    }

    #[test]
    fn missing_details_are_not_a_change_but_a_new_picture_is() {
        let old = [row("github", json!({"bio":"old"}))];
        assert!(compare(&old, &[], &[row("github", Value::Null)], &[]).is_empty());
        let with = |seed| {
            let mut row = row("github", Value::Null);
            row["profile"]["picture"] = json!({"hash":picture::sample(seed).0});
            [row]
        };
        assert!(compare(&with(1), &[], &with(1), &[]).is_empty());
        assert_eq!(compare(&with(1), &[], &with(2), &[])[0].kind, Kind::Changed);
    }

    /// What is reported for one account whose details went from `old` to `new`.
    fn between(old: Value, new: Value) -> Vec<String> {
        compare(&[row("github", old)], &[], &[row("github", new)], &[])
            .into_iter()
            .map(|change| {
                assert_eq!(change.kind, Kind::Changed);
                change
                    .text
                    .strip_prefix("GitHub / fixture: ")
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn numbers_are_compared_in_plain_words() {
        assert_eq!(
            between(
                json!({"followers":3500,"following":0,"posts":14,"likes":5}),
                json!({"followers":3512,"following":12,"posts":9,"likes":0}),
            ),
            [
                "Followers changed from 3,500 to 3,512",
                "Following added: 12",
                "Likes removed: was 5, now 0",
                "Posts changed from 14 to 9",
            ]
        );
        let same = json!({"followers":3500,"posts":0});
        assert!(between(same.clone(), same).is_empty());
    }

    #[test]
    fn a_missing_number_is_neither_a_change_nor_a_wipe() {
        let without = json!({"bio":"same"});
        for with in [
            json!({"bio":"same","followers":12,"following":3,"posts":14,"likes":2}),
            json!({"bio":"same","followers":0,"following":0,"posts":0,"likes":0}),
        ] {
            assert!(between(without.clone(), with.clone()).is_empty());
            assert!(between(with.clone(), without.clone()).is_empty());
            assert!(between(Value::Null, with.clone()).is_empty());
            assert!(between(with, Value::Null).is_empty());
        }
    }

    #[test]
    fn only_a_profile_that_lost_all_of_several_posts_looks_wiped() {
        let posts = |old: u64, new: u64| between(json!({"posts":old}), json!({"posts":new}));
        assert_eq!(
            posts(14, 0),
            [
                "Content looks wiped: posts went from 14 to 0",
                "Posts removed: was 14, now 0",
            ]
        );
        assert_eq!(posts(3, 0).len(), 2);
        assert_eq!(posts(2, 0), ["Posts removed: was 2, now 0"]);
        assert_eq!(posts(14, 1), ["Posts changed from 14 to 1"]);
        assert_eq!(posts(0, 14), ["Posts added: 14"]);
        // Other numbers can drop to nothing without a wipe.
        assert_eq!(
            between(json!({"likes":50}), json!({"likes":0})),
            ["Likes removed: was 50, now 0"]
        );
    }

    fn account(platform: &str, username: &str, id: &str) -> Value {
        json!({"profile":{"platform":platform,"username":username,"details":{"account_id":id}}})
    }

    fn asked(username: &str, outcome: &str) -> Value {
        json!({"platform":"GitHub","username":username,"outcome":outcome})
    }

    /// What is reported when "old" was found first and `rows` later.
    fn after_old(old: Value, rows: &[Value], old_now: &str, new_now: &str) -> Vec<Change> {
        compare(
            &[old],
            &[asked("old", "match"), asked("new", "not_found")],
            rows,
            &[asked("old", old_now), asked("new", new_now)],
        )
    }

    fn kinds(changes: &[Change]) -> Vec<Kind> {
        changes.iter().map(|change| change.kind).collect()
    }

    #[test]
    fn the_same_account_id_under_a_new_name_is_one_rename() {
        let (old, new) = (account("github", "old", "7"), account("GitHub", "new", "7"));
        let rename = [Change {
            kind: Kind::Renamed,
            text: "GitHub / old: renamed to GitHub / new (same account ID)".into(),
        }];
        let rows = [new];
        assert_eq!(after_old(old.clone(), &rows, "not_found", "match"), rename);
        // The new name was not asked last time, or gave no answer.
        for old_checks in [vec![], vec![asked("new", "blocked")]] {
            let checks = [asked("old", "not_found"), asked("new", "match")];
            assert_eq!(
                compare(std::slice::from_ref(&old), &old_checks, &rows, &checks),
                rename
            );
        }
    }

    #[test]
    fn without_the_same_account_id_on_one_site_nothing_is_a_rename() {
        let both = [Kind::New, Kind::Gone];
        for (old, new) in [("", "7"), ("7", ""), ("", ""), (" ", " "), ("7", "8")] {
            let rows = [account("github", "new", new)];
            let changes = after_old(account("github", "old", old), &rows, "not_found", "match");
            assert_eq!(kinds(&changes), both, "{old:?} {new:?}");
        }
        let bare = json!({"profile":{"platform":"github","username":"old"}});
        let rows = [account("github", "new", "7")];
        assert_eq!(kinds(&after_old(bare, &rows, "not_found", "match")), both);

        // Another site can use the same number for somebody else.
        let changes = compare(
            &[account("github", "old", "7")],
            &[json!({"platform":"GitLab","username":"new","outcome":"not_found"})],
            &[account("gitlab", "new", "7")],
            &[
                asked("old", "not_found"),
                json!({"platform":"GitLab","username":"new","outcome":"match"}),
            ],
        );
        assert_eq!(kinds(&changes), both);

        // Another ID under the same name is probably another account.
        let rows = [account("github", "old", "8")];
        let changes = after_old(account("github", "old", "7"), &rows, "match", "not_found");
        assert_eq!(kinds(&changes), [Kind::Changed]);
        assert!(changes[0].text.contains("Account ID changed"));
    }

    #[test]
    fn a_failed_check_never_makes_a_rename() {
        let old = account("github", "old", "7");
        let rows = [account("github", "new", "7")];
        for outcome in ["blocked", "network_error", "unfinished"] {
            let changes = after_old(old.clone(), &rows, outcome, "match");
            assert_eq!(kinds(&changes), [Kind::New, Kind::Unknown], "{outcome}");
            let changes = after_old(old.clone(), &rows, "not_found", outcome);
            assert_eq!(kinds(&changes), [Kind::New, Kind::Gone], "{outcome}");
        }
        // The old name still works, so there are two names now and no rename.
        let rows = [old.clone(), rows[0].clone()];
        let changes = after_old(old, &rows, "match", "match");
        assert_eq!(kinds(&changes), [Kind::New]);
    }

    #[test]
    fn hidden_accounts_are_left_out_of_renames() {
        let (old, new) = (account("github", "old", "7"), account("github", "new", "7"));
        let hide = |row: &Value| {
            let mut row = row.clone();
            row["removed"] = json!(true);
            row
        };
        let seen = |old, new| kinds(&after_old(old, &[new], "not_found", "match"));
        assert_eq!(seen(hide(&old), new.clone()), [Kind::New]);
        assert_eq!(seen(old.clone(), hide(&new)), [Kind::Gone]);
        assert!(seen(hide(&old), hide(&new)).is_empty());
    }
}
