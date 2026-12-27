//! One check of whether a profile changed its handle, for a scheduled task or a cron job:
//! `Vidocq.exe --watch-churn <profile>`. The schedule sets the interval. The state file is
//! named after the profile as first given, and holds the handle to follow from then on.
//!
//! A rename is only seen when the site sends the old address on to the new one.
//!
//! It never waits for a sign-in: log in once on the "Instagram, TikTok" page first.

use std::{
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    clock, follows, highlights, media,
    posts::{self, Site, text},
    sites,
    web::Window,
};

const INSTAGRAM: &str = "https://www.instagram.com";
/// The site may change the address after the page is there.
const SETTLE: Duration = Duration::from_secs(3);

#[derive(Debug, Deserialize, Serialize)]
struct Rename {
    from: String,
    to: String,
    /// Whether the profile id was the same before and after.
    verified: bool,
    /// UTC.
    seen: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct State {
    /// The handle to look at next.
    handle: String,
    id: Option<String>,
    gone: bool,
    renames: Vec<Rename>,
}

impl State {
    fn new(profile: &str) -> Self {
        Self {
            handle: profile.into(),
            id: None,
            gone: false,
            renames: Vec::new(),
        }
    }

    /// A missing file is a new state. A damaged one is an error, so nothing writes over it.
    fn load(path: &Path, profile: &str) -> Result<Self, String> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("The state file is damaged ({error})")),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::new(profile)),
            Err(error) => Err(format!("The state file could not be read ({error})")),
        }
    }

    /// Takes in what the site showed. Returns the line to report when something changed.
    fn decide(&mut self, visit: &Visit) -> Result<Option<String>, String> {
        match visit.code {
            404 => return Ok(self.lost("there is no such profile")),
            429 => return Err("The site says you are too fast. Try again tomorrow".into()),
            code if code >= 400 => return Err(format!("The site answered with error {code}")),
            _ => {}
        }
        let Some(handle) = &visit.handle else {
            return Err("The site showed something else than a profile".into());
        };
        let same_id = match (&self.id, &visit.id) {
            (Some(old), Some(new)) => Some(old == new),
            _ => None,
        };
        if same_id == Some(false) {
            return Ok(self.lost("the handle leads to another profile id"));
        }
        if *handle == self.handle {
            let back = std::mem::take(&mut self.gone);
            self.id = self.id.take().or_else(|| visit.id.clone());
            return Ok(back.then(|| format!("BACK {handle}")));
        }
        // A known id that the new page doesn't show proves nothing. Look again next time.
        if self.id.is_some() && visit.id.is_none() {
            return Err(format!(
                "Sent on to {handle}, but its profile id could not be read"
            ));
        }
        let verified = same_id == Some(true);
        let from = std::mem::replace(&mut self.handle, handle.clone());
        self.id = self.id.take().or_else(|| visit.id.clone());
        self.gone = false;
        let note = if verified {
            "same id"
        } else {
            "id not checked"
        };
        let line = format!("RENAME {from} -> {handle} ({note})");
        self.renames.push(Rename {
            from,
            to: handle.clone(),
            verified,
            seen: clock::now(),
        });
        Ok(Some(line))
    }

    /// Gone is news only once. The handle stays, in case the profile comes back.
    fn lost(&mut self, why: &str) -> Option<String> {
        let news = !std::mem::replace(&mut self.gone, true);
        news.then(|| format!("GONE {}: {why}", self.handle))
    }
}

/// What the checks so far know of a profile's handle.
pub struct Status {
    /// The handle to look at next.
    pub handle: String,
    /// The answer first, then each rename after `since`.
    pub lines: Vec<String>,
}

/// None when this profile was never checked.
pub fn status(root: &Path, profile: &str, since: &str) -> Result<Option<Status>, String> {
    let (parent, name) = follows::place(root, "churn", profile, "json");
    let state_file = parent.join(name);
    if !state_file.try_exists().map_err(|error| error.to_string())? {
        return Ok(None);
    }
    let state = State::load(&state_file, profile)?;
    let handle = &state.handle;
    let now = if state.gone {
        format!("GONE: @{handle}")
    } else if handle != profile {
        format!("Renamed to @{handle}")
    } else {
        format!("Still @{handle}")
    };
    let news = state.renames.iter().filter(|one| *one.seen >= *since);
    let news = news.map(|one| {
        let note = if one.verified {
            "same id"
        } else {
            "id not checked"
        };
        format!("{} {} -> {} ({note})", one.seen, one.from, one.to)
    });
    Ok(Some(Status {
        lines: std::iter::once(now).chain(news).collect(),
        handle: state.handle,
    }))
}

/// What opening the profile page showed.
struct Visit {
    code: u16,
    /// From the address the site ended on. None when that is no profile.
    handle: Option<String>,
    id: Option<String>,
}

fn valid(handle: &str) -> bool {
    !handle.contains(char::is_whitespace)
        && sites::find("Instagram").is_some_and(|site| site.valid(handle))
}

/// A profile's path is its handle and nothing more, unlike a sign-in or a check page.
fn handle_in(path: &str) -> Option<String> {
    let handle = path.trim_matches('/').to_lowercase();
    (!handle.contains('/') && valid(&handle)).then_some(handle)
}

/// Every id the data gives for a user of this name.
fn ids<'a>(handle: &str, value: &'a Value, found: &mut Vec<&'a str>) {
    if text(value, "username").eq_ignore_ascii_case(handle) {
        let id = ["pk", "id"].iter().map(|key| text(value, key));
        found.extend(
            id.filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
                .take(1),
        );
    }
    for inner in highlights::inside(value) {
        ids(handle, inner, found);
    }
}

/// None when the data gives no id, or two that differ.
fn profile_id(handle: &str, values: &[Value]) -> Option<String> {
    let mut found = Vec::new();
    for value in values {
        ids(handle, value, &mut found);
    }
    found.dedup();
    match found[..] {
        [id] => Some(id.into()),
        _ => None,
    }
}

fn visit(window: &mut Window, base: &str, handle: &str) -> Result<Visit, String> {
    let stop = AtomicBool::new(false);
    window.go(&format!("{base}/{handle}/"))?;
    let code = window.settle(&stop, &|| {})?.code;
    thread::sleep(SETTLE);
    let path = window.eval("location.pathname")?;
    let handle = path.as_str().and_then(handle_in);
    let built_in = window.eval(posts::BUILT_IN)?;
    let scripts = built_in.as_array().into_iter().flatten();
    let mut texts: Vec<_> = scripts
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    texts.extend(window.heard()?.into_iter().map(|reply| reply.text));
    let values: Vec<_> = texts.iter().flat_map(|text| posts::values(text)).collect();
    let id = handle
        .as_deref()
        .and_then(|handle| profile_id(handle, &values));
    Ok(Visit { code, handle, id })
}

/// Prints the lines and adds them to the log.
fn report(root: &Path, profile: &str, lines: &[String]) -> std::io::Result<()> {
    let now = clock::now();
    let report: String = lines
        .iter()
        .map(|line| format!("{now} {profile} {line}\n"))
        .collect();
    // Without a console or a pipe there is nowhere to print, and the log is enough.
    let _ = std::io::stdout().write_all(report.as_bytes());
    let folder = root.join("churn");
    std::fs::create_dir_all(&folder)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("churn.log"))?
        .write_all(report.as_bytes())
}

/// The log comes first, so the state never holds a change that was not reported.
fn record(
    root: &Path,
    profile: &str,
    state_file: &Path,
    state: &State,
    news: Option<String>,
) -> Result<(), String> {
    let done = format!("DONE {}", state.handle);
    let lines: Vec<_> = news.into_iter().chain([done]).collect();
    report(root, profile, &lines)
        .map_err(|error| format!("The log could not be written ({error})"))?;
    let bytes = serde_json::to_vec_pretty(state).map_err(|error| error.to_string())?;
    let parent = state_file.parent().unwrap_or(Path::new("."));
    let name = state_file.file_name().unwrap_or_default();
    media::write(parent, &name.to_string_lossy(), &bytes)
}

fn check(root: &Path, profile: &str) -> Result<(), String> {
    let (parent, name) = follows::place(root, "churn", profile, "json");
    std::fs::create_dir_all(&parent)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let state_file = parent.join(name);
    let mut state = State::load(&state_file, profile)?;
    let stop = AtomicBool::new(false);
    let page = format!("{INSTAGRAM}/{}/", state.handle);
    let mut window = Window::open_kept(&root.join("logins"), &page, &stop)?;
    if !posts::signed_in(&mut window, Site::Instagram)? {
        return Err("Not logged in. Log in once on the \"Instagram, TikTok\" page".into());
    }
    window.listen(Site::Instagram.loads())?;
    let seen = visit(&mut window, INSTAGRAM, &state.handle)?;
    let news = state.decide(&seen)?;
    record(root, profile, &state_file, &state, news)
}

/// The exit code: 0 when the check went well, whatever it found, 1 when it did not, 2 for a
/// name that can't be one.
pub fn run(profile: &str) -> i32 {
    let profile = profile.trim().trim_start_matches('@').to_lowercase();
    if !valid(&profile) {
        return 2;
    }
    let Some(data) = std::env::var_os("LOCALAPPDATA") else {
        return 1;
    };
    let data = PathBuf::from(data).join("Vidocq");
    match check(&data, &profile) {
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
    use serde_json::json;

    use super::*;

    fn at(code: u16, handle: &str, id: &str) -> Visit {
        Visit {
            code,
            handle: (!handle.is_empty()).then(|| handle.into()),
            id: (!id.is_empty()).then(|| id.into()),
        }
    }

    #[test]
    fn a_rename_with_the_same_id_is_followed() {
        let mut state = State::new("old");
        assert_eq!(state.decide(&at(200, "old", "1")), Ok(None));
        let line = state.decide(&at(200, "new", "1")).unwrap().unwrap();
        assert_eq!(line, "RENAME old -> new (same id)");
        assert_eq!(state.handle, "new");
        assert!(state.renames[0].verified);
        assert_eq!(state.decide(&at(200, "new", "1")), Ok(None));
    }

    #[test]
    fn a_rename_before_any_id_is_known_is_not_called_verified() {
        let mut state = State::new("old");
        let line = state.decide(&at(200, "new", "1")).unwrap().unwrap();
        assert_eq!(line, "RENAME old -> new (id not checked)");
        assert_eq!(state.id.as_deref(), Some("1"));
    }

    #[test]
    fn another_id_or_no_profile_is_gone_and_said_once() {
        for seen in [at(404, "old", ""), at(200, "old", "2"), at(200, "new", "2")] {
            let mut state = State::new("old");
            state.decide(&at(200, "old", "1")).unwrap();
            assert!(
                state
                    .decide(&seen)
                    .unwrap()
                    .unwrap()
                    .starts_with("GONE old")
            );
            assert_eq!(state.decide(&seen), Ok(None));
            assert_eq!(state.handle, "old");
            assert_eq!(state.id.as_deref(), Some("1"));
            let back = state.decide(&at(200, "old", "1"));
            assert_eq!(back, Ok(Some("BACK old".into())));
        }
    }

    #[test]
    fn an_unclear_answer_changes_nothing() {
        let mut state = State::new("old");
        state.decide(&at(200, "old", "1")).unwrap();
        for seen in [at(429, "old", ""), at(500, "old", ""), at(200, "", "")] {
            assert!(state.decide(&seen).is_err());
        }
        assert!(state.decide(&at(200, "new", "")).is_err());
        assert_eq!(state.handle, "old");
        assert!(!state.gone);
    }

    #[test]
    fn only_a_profile_address_gives_a_handle() {
        assert_eq!(handle_in("/New.Name/").as_deref(), Some("new.name"));
        for path in ["/", "/accounts/login/", "/challenge/abc/"] {
            assert_eq!(handle_in(path), None, "{path}");
        }
    }

    #[test]
    fn the_id_is_the_one_of_that_user() {
        let data = [json!({"a": [
            {"username": "Fixture", "pk": "7", "id": "99"},
            {"username": "stranger", "id": "8"}]})];
        assert_eq!(profile_id("fixture", &data).as_deref(), Some("7"));
        assert_eq!(profile_id("nobody", &data), None);
        let two = [json!([{"username": "x", "id": "1"}, {"username": "x", "id": "2"}])];
        assert_eq!(profile_id("x", &two), None);
    }

    #[test]
    fn a_damaged_state_is_not_a_new_one() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state.json");
        assert_eq!(State::load(&path, "old").unwrap().handle, "old");
        for damaged in ["{", "{}"] {
            std::fs::write(&path, damaged).unwrap();
            assert!(State::load(&path, "old").is_err());
        }
    }

    #[test]
    fn the_state_is_only_saved_after_the_log() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state.json");
        let state = State::new("new");
        let log = root.path().join("churn").join("churn.log");
        // A folder where the log belongs stops it from being written.
        std::fs::create_dir_all(&log).unwrap();
        assert!(record(root.path(), "old", &path, &state, None).is_err());
        assert!(!path.exists());
        std::fs::remove_dir(&log).unwrap();
        let news = Some("RENAME old -> new (same id)".into());
        record(root.path(), "old", &path, &state, news).unwrap();
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .contains("RENAME old -> new")
        );
        assert_eq!(State::load(&path, "old").unwrap().handle, "new");
    }
}
