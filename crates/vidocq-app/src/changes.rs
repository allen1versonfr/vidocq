//! What is different between two runs of the same search.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::{
    investigation::{account_key, describe, unanswered},
    picture, sites,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    New,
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

fn links(details: &Value) -> BTreeSet<&str> {
    details["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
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
    let absent = |answers: Option<&Vec<&Value>>| {
        answers.is_some_and(|checks| checks.iter().any(|check| check["outcome"] == "not_found"))
    };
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
        if hidden(row) {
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
}
