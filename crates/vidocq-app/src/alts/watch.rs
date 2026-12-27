//! One check for new alt leads of a profile, for a scheduled task or a cron job:
//! `Vidocq.exe --watch-alts <profile>`. It ranks what is saved, like "Find alt accounts", and
//! asks no website anything, so it finds something new only after the saved data has grown.
//!
//! The state file holds every lead ever reported: one that drops out and comes back, as a
//! newly followed account does, is not news again.

use std::{
    collections::BTreeSet,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{Candidate, Evidence, Key, gather, key, last_check, owns, rank};
use crate::{
    clock, follows, history, media,
    people::{self, Member},
    sites,
};

#[derive(Debug, Default, Deserialize, Serialize)]
struct State {
    seen: BTreeSet<Key>,
}

impl State {
    /// A missing file is an empty state. A damaged one is an error, so nothing writes over it.
    fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("The state file is damaged ({error})")),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("The state file could not be read ({error})")),
        }
    }

    /// Takes in the leads of this run. Returns a line for each one never seen before.
    fn merge(&mut self, leads: &[Candidate]) -> Vec<String> {
        let mut lines = Vec::new();
        for lead in leads {
            let Member::Account {
                platform, username, ..
            } = &lead.member
            else {
                continue;
            };
            if !self.seen.insert(key(platform, username)) {
                continue;
            }
            let reasons = lead.signals.iter().flat_map(|signal| &signal.reasons);
            let why: Vec<_> = reasons.map(String::as_str).collect();
            // A reason can quote a bio, and a report line must stay one line.
            let why = why.join("; ").replace(['\r', '\n'], " ");
            let score = lead.score();
            lines.push(format!("NEW {username} {score} {platform}: {why}"));
        }
        lines
    }
}

/// The saved person who has this Instagram account, or else the account on its own.
pub fn subject(data: &Path, profile: &str) -> Result<Evidence, String> {
    let database = history::open(&data.join("history.sqlite"))
        .map_err(|error| format!("The saved people could not be opened ({error})"))?;
    let mut found = Vec::new();
    for person in history::people(&database).map_err(|error| error.to_string())? {
        let members = people::members(&person)?;
        if owns(&members, "Instagram", profile) {
            found.push((person, members));
        }
    }
    if found.len() > 1 {
        return Err("More than one saved person has this account".into());
    }
    let Some((person, members)) = found.pop() else {
        return Ok(Evidence {
            name: profile.into(),
            members: vec![Member::Account {
                platform: "Instagram".into(),
                username: profile.into(),
                url: String::new(),
                engine: "native".into(),
                lead: false,
            }],
            ..Evidence::default()
        });
    };
    let (rows, checks) = last_check(&database, person.id)?;
    Ok(Evidence {
        name: person.name,
        members,
        rows,
        checks,
        ..Evidence::default()
    })
}

/// The leads reported after `since`. None when this profile was never checked. The state has
/// no times, so they come from the log, which is written first.
pub fn new_since(data: &Path, profile: &str, since: &str) -> Result<Option<Vec<String>>, String> {
    let (parent, name) = follows::place(data, "alts", profile, "json");
    let state_file = parent.join(name);
    if !state_file.try_exists().map_err(|error| error.to_string())? {
        return Ok(None);
    }
    State::load(&state_file)?;
    let log = std::fs::read(parent.join("alts.log"))
        .map_err(|error| format!("The alt log could not be read ({error})"))?;
    let leads = String::from_utf8_lossy(&log)
        .lines()
        .filter_map(|line| {
            let (time, rest) = line.split_once(' ')?;
            let lead = rest.strip_prefix(profile)?.strip_prefix(" NEW ")?;
            (time >= since).then(|| lead.to_owned())
        })
        .collect();
    Ok(Some(leads))
}

/// What is saved, ranked. Anything that could not be read fails the whole check.
fn scan(data: &Path, profile: &str) -> Result<Vec<Candidate>, String> {
    let mut evidence = subject(data, profile)?;
    let lists = data.join("follows");
    for member in &evidence.members {
        if let Member::Account {
            platform,
            username,
            lead: false,
            ..
        } = member
        {
            let (folder, name) = follows::place(&lists, platform, username, "json");
            if folder.join(name).exists() && follows::saved(&lists, platform, username).is_none() {
                return Err(format!("The follow list of {username} is damaged"));
            }
        }
    }
    if let Some(why) = gather(&mut evidence).into_iter().next() {
        return Err(why);
    }
    let followed = evidence
        .follows
        .iter()
        .any(|list| owns(&evidence.members, &list.platform, &list.username));
    if evidence.rows.is_empty() && !followed {
        return Err("Nothing is saved for this profile. Check it or save its follows first".into());
    }
    Ok(rank(&evidence))
}

/// Prints the lines and adds them to the log.
fn report(data: &Path, profile: &str, lines: &[String]) -> std::io::Result<()> {
    let now = clock::now();
    let report: String = lines
        .iter()
        .map(|line| format!("{now} {profile} {line}\n"))
        .collect();
    // Without a console or a pipe there is nowhere to print, and the log is enough.
    let _ = std::io::stdout().write_all(report.as_bytes());
    let folder = data.join("alts");
    std::fs::create_dir_all(&folder)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("alts.log"))?
        .write_all(report.as_bytes())
}

/// The log comes first, so the state never holds a lead that was not reported.
fn record(data: &Path, profile: &str, leads: &[Candidate]) -> Result<(), String> {
    let (parent, name) = follows::place(data, "alts", profile, "json");
    std::fs::create_dir_all(&parent)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let mut state = State::load(&parent.join(&name))?;
    let mut lines = state.merge(leads);
    lines.push(format!("DONE {} new", lines.len()));
    report(data, profile, &lines)
        .map_err(|error| format!("The log could not be written ({error})"))?;
    let bytes = serde_json::to_vec_pretty(&state).map_err(|error| error.to_string())?;
    media::write(&parent, &name, &bytes)
}

/// The exit code: 0 when the check went well, whatever it found, 1 when it did not, 2 for a
/// name that can't be one.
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
    let checked = std::fs::create_dir_all(&data)
        .map_err(|error| format!("The folder could not be made ({error})"))
        .and_then(|()| scan(&data, &profile))
        .and_then(|leads| record(&data, &profile, &leads));
    match checked {
        Ok(()) => 0,
        Err(why) => {
            // The exit code already says it failed, even if this can't be logged.
            let _ = report(&data, &profile, &[format!("PROBLEM {why}")]);
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::Signal, *};
    use crate::leads::Trust;

    fn lead(username: &str, reason: &str) -> Candidate {
        Candidate {
            member: Member::Account {
                platform: "Instagram".into(),
                username: username.into(),
                url: String::new(),
                engine: "native".into(),
                lead: true,
            },
            url: String::new(),
            title: String::new(),
            signals: vec![Signal {
                name: "Username",
                points: 14,
                most: 20,
                reasons: vec![reason.into()],
            }],
            trust: Trust::Found,
        }
    }

    #[test]
    fn a_lead_is_news_only_once_even_after_it_drops_out() {
        let mut state = State::default();
        assert_eq!(
            state.merge(&[lead("quiet.pixel", "Same\nbio")]),
            ["NEW quiet.pixel 14 Instagram: Same bio"]
        );
        assert!(state.merge(&[lead("Quiet.Pixel", "x")]).is_empty());
        assert!(state.merge(&[]).is_empty());
        assert!(state.merge(&[lead("quiet.pixel", "x")]).is_empty());
        assert_eq!(state.merge(&[lead("other", "x")]).len(), 1);
    }

    #[test]
    fn a_damaged_state_is_not_an_empty_one() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state.json");
        assert!(State::load(&path).unwrap().seen.is_empty());
        for damaged in ["{", "{}"] {
            std::fs::write(&path, damaged).unwrap();
            assert!(State::load(&path).is_err());
        }
    }

    #[test]
    fn the_state_is_only_saved_after_the_log() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("alts").join("fixture.json");
        let log = root.path().join("alts").join("alts.log");
        // A folder where the log belongs stops it from being written.
        std::fs::create_dir_all(&log).unwrap();
        assert!(record(root.path(), "fixture", &[lead("alt", "x")]).is_err());
        assert!(!state.exists());
        std::fs::remove_dir(&log).unwrap();
        record(root.path(), "fixture", &[lead("alt", "x")]).unwrap();
        let written = std::fs::read_to_string(&log).unwrap();
        assert!(written.contains("fixture NEW alt 14 Instagram: x"));
        assert!(written.contains("fixture DONE 1 new"));
        assert_eq!(State::load(&state).unwrap().seen.len(), 1);
    }

    #[test]
    fn a_saved_person_is_used_and_two_of_them_are_a_problem() {
        let root = tempfile::tempdir().unwrap();
        let alone = subject(root.path(), "fixture").unwrap();
        assert_eq!((alone.name.as_str(), alone.members.len()), ("fixture", 1));
        let database = history::open(&root.path().join("history.sqlite")).unwrap();
        let add = |name: &str| {
            let id = history::add_person(&database, name).unwrap();
            let members = serde_json::to_string(&alone.members).unwrap();
            history::set_members(&database, id, &members).unwrap();
        };
        add("Zoya Khan");
        assert_eq!(subject(root.path(), "fixture").unwrap().name, "Zoya Khan");
        add("Somebody Else");
        assert!(subject(root.path(), "fixture").is_err());
    }
}
