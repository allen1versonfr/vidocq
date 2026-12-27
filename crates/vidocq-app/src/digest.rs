//! Everything the watchers and the follow history know about one profile, in one text, for a
//! scheduled task or a cron job: `Vidocq.exe --digest <profile>`. It only reads what is saved
//! and asks no website anything.
//!
//! "New" means since the digest before, whose first line says when it was made.

use std::{
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use crate::{
    alts, churn, clock, follow_history,
    follows::{self, List},
    highlights, media,
    people::Member,
    sites,
};

const HEAD: &str = "Vidocq digest";

fn section(text: &mut String, title: &str, lines: &[String], none: &str) {
    text.push_str(&format!("\n{title}\n"));
    if lines.is_empty() {
        text.push_str(&format!("  {none}\n"));
    }
    for line in lines {
        text.push_str(&format!("  {line}\n"));
    }
}

/// What the follow histories of these accounts gained after `since`.
fn follow_lines(
    root: &Path,
    accounts: &[(String, String)],
    since: &str,
) -> Result<(bool, Vec<String>), String> {
    let mut compared = false;
    let mut lines = Vec::new();
    for (platform, username) in accounts {
        let history = follow_history::load(root, platform, username)?;
        for (list, more, less) in [
            (List::Following, "followed", "unfollowed"),
            (List::Followers, "was followed by", "lost the follower"),
        ] {
            compared |= history.snapshots(list).len() > 1;
            for diff in history.diffs_since(list, since) {
                let day = diff.to.get(..10).unwrap_or(&diff.to);
                for (verb, names) in [(more, &diff.followed), (less, &diff.unfollowed)] {
                    lines.extend(
                        names
                            .iter()
                            .map(|name| format!("{day} {platform} @{username} {verb} @{name}")),
                    );
                }
            }
        }
    }
    Ok((compared, lines))
}

/// The digest text. Anything that can't be read fails it, so no news is taken for none.
fn assemble(data: &Path, profile: &str, since: &str, now: &str) -> Result<String, String> {
    let mut text = format!("{HEAD} of {profile}, {now}\n");
    text.push_str(&if since.is_empty() {
        "First digest: everything saved so far.\n".to_owned()
    } else {
        format!("New since {since}.\n")
    });

    let status = churn::status(data, profile, since)?;
    let current = status.as_ref().map(|status| status.handle.clone());
    let lines = status.map(|status| status.lines).unwrap_or_default();
    section(
        &mut text,
        "Handle",
        &lines,
        "Not checked yet (--watch-churn).",
    );

    let stories = highlights::watch::new_since(data, profile, since)?;
    let none = match stories {
        Some(_) => "Nothing new.",
        None => "Nothing saved by --watch-stories yet.",
    };
    section(
        &mut text,
        "Stories and highlights",
        &stories.unwrap_or_default(),
        none,
    );

    let leads = alts::watch::new_since(data, profile, since)?;
    let none = match leads {
        Some(_) => "Nothing new.",
        None => "Not checked yet (--watch-alts).",
    };
    section(&mut text, "Alt leads", &leads.unwrap_or_default(), none);

    let person = alts::watch::subject(data, profile)?;
    let mut accounts: Vec<_> = person
        .members
        .into_iter()
        .filter_map(|member| match member {
            Member::Account {
                platform,
                username,
                lead: false,
                ..
            } => Some((platform, username)),
            _ => None,
        })
        .collect();
    // After a rename, the lists saved since are under the new handle.
    if let Some(current) = current
        && !accounts.iter().any(|(platform, username)| {
            platform == "Instagram" && username.eq_ignore_ascii_case(&current)
        })
    {
        accounts.push(("Instagram".into(), current));
    }
    let (compared, lines) = follow_lines(&data.join("follows"), &accounts, since)?;
    let none = if compared {
        "Nothing new."
    } else {
        "No follow lists to compare yet."
    };
    section(&mut text, "Follows", &lines, none);
    Ok(text)
}

/// When the digest in this file was made. Empty when there is none.
fn made(path: &Path) -> Result<String, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(format!("The last digest could not be read ({error})")),
    };
    let first = text.lines().next().unwrap_or_default();
    Ok(match first.rsplit_once(", ") {
        Some((head, time)) if head.starts_with(HEAD) => time.into(),
        _ => String::new(),
    })
}

fn write(data: &Path, profile: &str, now: &str) -> Result<String, String> {
    let (folder, name) = follows::place(data, "digest", profile, "txt");
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let since = made(&folder.join(&name))?;
    let text = assemble(data, profile, &since, now)?;
    media::write(&folder, &name, text.as_bytes())?;
    Ok(text)
}

/// The exit code: 0 when the digest was made, 1 when it was not, 2 for a name that can't be
/// one.
pub fn run(profile: &str) -> i32 {
    let profile = profile.trim().trim_start_matches('@').to_lowercase();
    let valid = sites::find("Instagram").is_some_and(|site| site.valid(&profile));
    if !valid || profile.contains(char::is_whitespace) {
        return 2;
    }
    let Some(data) = std::env::var_os("LOCALAPPDATA") else {
        return 1;
    };
    let data = PathBuf::from(data).join("Vidocq");
    // The time from before reading: what arrives meanwhile is in the next digest too.
    let (text, code) = match write(&data, &profile, &clock::now()) {
        Ok(text) => (text, 0),
        Err(why) => (format!("PROBLEM {why}\n"), 1),
    };
    // Without a console or a pipe there is nowhere to print, and the file is enough.
    let _ = std::io::stdout().write_all(text.as_bytes());
    code
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn put(data: &Path, file: &str, text: &str) {
        let path = data.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn fake_states(data: &Path) {
        let rename = |from: &str, to: &str, seen: &str| json!({"from": from, "to": to, "verified": true, "seen": seen});
        let churn = json!({"handle": "renamed", "id": "1", "gone": false,
            "renames": [rename("fixture", "renamed", "2026-03-02T00:00:00Z")]});
        put(data, "churn/fixture.json", &churn.to_string());
        let item = |sha256: &str, file: &str, first_seen: &str| {
            json!({"kind": "story", "id": file, "media": file, "sha256": sha256,
                "file": file, "first_seen": first_seen})
        };
        let stories = json!({"items": [
            item("aa", "old.jpg", "2026-01-01T00:00:00Z"),
            item("bb", "new.jpg", "2026-03-02T00:00:00Z"),
            // The same content again is not news.
            item("aa", "old.jpg", "2026-03-02T00:00:00Z")]});
        put(data, "stories/fixture.json", &stories.to_string());
        put(data, "alts/fixture.json", r#"{"seen": []}"#);
        put(
            data,
            "alts/alts.log",
            "2026-01-01T00:00:00Z fixture NEW early 14 Instagram: x\n\
             2026-03-02T00:00:00Z fixture NEW late 20 Instagram: y\n\
             2026-03-02T00:00:00Z other NEW stranger 20 Instagram: y\n\
             2026-03-02T00:00:00Z fixture DONE 1 new\n",
        );
        let snapshot =
            |fetched_at: &str, names: &[&str]| json!({"fetched_at": fetched_at, "names": names});
        let history = json!({"followers": [], "following": [
            snapshot("2026-01-01T00:00:00Z", &["a"]),
            snapshot("2026-03-02T00:00:00Z", &["b"])]});
        put(
            data,
            "follows/instagram/renamed.history",
            &history.to_string(),
        );
    }

    #[test]
    fn only_what_came_after_the_last_digest_is_new() {
        let root = tempfile::tempdir().unwrap();
        fake_states(root.path());
        let since = "2026-02-01T00:00:00Z";
        let text = assemble(root.path(), "fixture", since, "2026-04-01T00:00:00Z").unwrap();
        for wanted in [
            "Renamed to @renamed",
            "fixture -> renamed",
            "new.jpg",
            "late 20 Instagram: y",
            "@renamed followed @b",
            "@renamed unfollowed @a",
        ] {
            assert!(text.contains(wanted), "{wanted}: {text}");
        }
        for unwanted in ["old.jpg", "early", "stranger"] {
            assert!(!text.contains(unwanted), "{unwanted}: {text}");
        }
    }

    #[test]
    fn each_digest_starts_where_the_one_before_ended() {
        let root = tempfile::tempdir().unwrap();
        fake_states(root.path());
        let first = write(root.path(), "fixture", "2026-04-01T00:00:00Z").unwrap();
        assert!(first.contains("old.jpg") && first.contains("early"));
        let second = write(root.path(), "fixture", "2026-05-01T00:00:00Z").unwrap();
        assert!(second.contains("New since 2026-04-01T00:00:00Z."));
        assert_eq!(second.matches("Nothing new.").count(), 3, "{second}");
        // Still renamed, though that is no longer news.
        assert!(second.contains("Renamed to @renamed"));
        assert!(!second.contains("fixture -> renamed"));
        let file = root.path().join("digest").join("fixture.txt");
        assert_eq!(std::fs::read_to_string(file).unwrap(), second);
    }

    #[test]
    fn nothing_saved_is_said_in_each_section() {
        let root = tempfile::tempdir().unwrap();
        let text = write(root.path(), "fixture", "2026-04-01T00:00:00Z").unwrap();
        for wanted in [
            "Not checked yet (--watch-churn).",
            "Nothing saved by --watch-stories yet.",
            "Not checked yet (--watch-alts).",
            "No follow lists to compare yet.",
        ] {
            assert!(text.contains(wanted), "{wanted}: {text}");
        }
    }

    #[test]
    fn a_damaged_state_keeps_the_last_digest() {
        let root = tempfile::tempdir().unwrap();
        let first = write(root.path(), "fixture", "2026-04-01T00:00:00Z").unwrap();
        for state in ["churn", "stories", "alts"] {
            let file = format!("{state}/fixture.json");
            put(root.path(), &file, "{");
            assert!(write(root.path(), "fixture", "2026-05-01T00:00:00Z").is_err());
            std::fs::remove_file(root.path().join(file)).unwrap();
        }
        let file = root.path().join("digest").join("fixture.txt");
        assert_eq!(std::fs::read_to_string(file).unwrap(), first);
    }
}
