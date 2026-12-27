//! One check of a profile's stories and highlights, for a scheduled task or a cron job:
//! `Vidocq.exe --watch-stories <profile>`. What was never seen before is downloaded before
//! the site drops it, noted in a state file, printed and logged. Nothing stays running.
//!
//! It never waits for a sign-in: log in once on the "Instagram, TikTok" page first.

use std::{
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    INSTAGRAM, Item, LARGEST, MOST, PAUSE, PHOTO_PAUSE, Reader, Trouble, file_key, inside, item,
};
use crate::{
    clock, follows,
    location_trail::{Place, Stop},
    media, photos,
    posts::{self, Site, text},
    sites,
    web::Window,
};

/// One story or highlight item that is saved.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Seen {
    /// "story" or "highlight".
    kind: String,
    id: String,
    /// The name of the file on the site. Its address changes with every visit, this doesn't.
    media: String,
    sha256: String,
    /// The name of the saved file.
    file: String,
    /// UTC.
    first_seen: String,
    /// The location sticker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    place: Option<Place>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct State {
    items: Vec<Seen>,
}

impl State {
    fn knows(&self, id: &str, media: &str) -> bool {
        self.items
            .iter()
            .any(|seen| !id.is_empty() && seen.id == id || !media.is_empty() && seen.media == media)
    }

    /// Notes a downloaded item. False when the same content was already saved under another
    /// name: then it is only noted, so that it isn't downloaded again, and is not news.
    fn merge(&mut self, mut seen: Seen) -> bool {
        let old = self.items.iter().find(|known| known.sha256 == seen.sha256);
        let new = old.is_none();
        if let Some(old) = old {
            seen.file.clone_from(&old.file);
        }
        self.items.push(seen);
        new
    }

    /// Adds the sticker to an item saved before. False when there is nothing to add.
    fn place(&mut self, id: &str, media: &str, place: &Place) -> bool {
        let known = self.items.iter_mut().find(|seen| {
            !id.is_empty() && seen.id == id || !media.is_empty() && seen.media == media
        });
        match known {
            Some(seen) if seen.place.is_none() => {
                seen.place = Some(place.clone());
                true
            }
            _ => false,
        }
    }

    /// A missing file is an empty state. A damaged one is an error, so nothing writes over it.
    fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| format!("The state file is damaged ({error})")),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("The state file could not be read ({error})")),
        }
    }
}

/// The items saved after `since`, as their kind and file. None when nothing was ever saved.
pub fn new_since(root: &Path, profile: &str, since: &str) -> Result<Option<Vec<String>>, String> {
    let (parent, name) = follows::place(root, "stories", profile, "json");
    let state_file = parent.join(name);
    if !state_file.try_exists().map_err(|error| error.to_string())? {
        return Ok(None);
    }
    let folder = parent.join(media::safe_name(profile));
    let items = State::load(&state_file)?.items;
    let new = items.iter().enumerate().filter(|(position, seen)| {
        let known = items[..*position]
            .iter()
            .any(|old| old.sha256 == seen.sha256);
        *seen.first_seen >= *since && !known
    });
    Ok(Some(
        new.map(|(_, seen)| format!("{} {}", seen.kind, folder.join(&seen.file).display()))
            .collect(),
    ))
}

/// The location stickers of the saved stories and highlights. The day is the one in the
/// file's name.
pub fn places(root: &Path, profile: &str) -> Result<Vec<Stop>, String> {
    let (parent, name) = follows::place(root, "stories", profile, "json");
    let items = State::load(&parent.join(name))?.items;
    Ok(items
        .into_iter()
        .filter_map(|seen| {
            Some(Stop {
                day: seen.file.get(..10).unwrap_or_default().to_owned(),
                place: seen.place?,
                from: seen.kind,
            })
        })
        .collect())
}

fn file_name(date: &str, kind: &str, sha256: &str, ending: &str) -> String {
    format!("{date} {kind} {}.{ending}", &sha256[..12])
}

/// The active stories of this profile. The same data can hold the stories of others.
fn story(profile: &str, value: &Value) -> Option<Vec<Item>> {
    let owned = ["user", "owner"]
        .iter()
        .any(|key| text(&value[*key], "username").eq_ignore_ascii_case(profile));
    if owned
        && !text(value, "id").starts_with("highlight:")
        && let Some(items) = value["items"].as_array().filter(|items| !items.is_empty())
    {
        return Some(items.iter().map(item).collect());
    }
    inside(value)
        .into_iter()
        .filter_map(|inner| story(profile, inner))
        .max_by_key(Vec::len)
}

/// What a check found, both as lines to report.
#[derive(Debug, Default)]
struct Found {
    new: Vec<String>,
    problems: Vec<String>,
}

struct Check {
    folder: PathBuf,
    state_file: PathBuf,
    state: State,
    found: Found,
}

impl Check {
    /// Saves what was never seen. It must run while the page of these items is open.
    fn keep(
        &mut self,
        reader: &mut Reader,
        kind: &str,
        link: &str,
        items: &[Item],
    ) -> Result<(), Trouble> {
        for (position, item) in items.iter().enumerate() {
            let media = item.url.as_deref().map(file_key).unwrap_or_default();
            if self.state.knows(&item.id, media) {
                if let Some(place) = &item.place
                    && self.state.place(&item.id, media, place)
                {
                    self.write_state()?;
                }
                continue;
            }
            let place = format!("{link}#{}", position + 1);
            let Some(url) = &item.url else {
                self.found
                    .problems
                    .push(format!("{place} not saved: the site gave no address"));
                continue;
            };
            let largest = if item.video { posts::LARGEST } else { LARGEST };
            let loaded = reader.window.load(url, largest).and_then(|bytes| {
                let ending = if item.video {
                    photos::extension(&bytes).filter(|ending| *ending == "mp4")
                } else {
                    media::ending(&bytes)
                };
                let ending = ending.ok_or("The site sent something else")?;
                Ok((bytes, ending))
            });
            match loaded {
                Ok((bytes, ending)) => self.store(kind, item, media, &bytes, ending)?,
                Err(why) => self
                    .found
                    .problems
                    .push(format!("{place} not saved: {why}")),
            }
            reader.wait(PHOTO_PAUSE)?;
        }
        Ok(())
    }

    /// The file comes first, so the state never names one that isn't there.
    fn store(
        &mut self,
        kind: &str,
        item: &Item,
        media: &str,
        bytes: &[u8],
        ending: &str,
    ) -> Result<(), Trouble> {
        let now = clock::now();
        let sha256 = format!("{:x}", Sha256::digest(bytes));
        let date = item.date.as_deref().unwrap_or(&now[..10]);
        let file = file_name(date, kind, &sha256, ending);
        let new = self.state.merge(Seen {
            kind: kind.into(),
            id: item.id.clone(),
            media: media.into(),
            sha256,
            file: file.clone(),
            first_seen: now,
            place: item.place.clone(),
        });
        if new {
            media::write(&self.folder, &file, bytes).map_err(Trouble::All)?;
        }
        self.write_state()?;
        if new {
            let path = self.folder.join(file);
            self.found
                .new
                .push(format!("NEW {kind} {}", path.display()));
        }
        Ok(())
    }

    fn write_state(&self) -> Result<(), Trouble> {
        let state = serde_json::to_vec_pretty(&self.state)
            .map_err(|error| Trouble::All(error.to_string()))?;
        let parent = self.state_file.parent().unwrap_or(Path::new("."));
        let name = self.state_file.file_name().unwrap_or_default();
        media::write(parent, &name.to_string_lossy(), &state).map_err(Trouble::All)
    }

    /// Stories first, because they are the ones that expire.
    fn run(&mut self, reader: &mut Reader) -> Result<(), Trouble> {
        let profile = reader.profile;
        let page = format!("{}/stories/{profile}/", reader.base);
        let part = format!("/stories/{profile}");
        match reader.play(&page, &part, &|answer| story(profile, answer)) {
            Ok(items) => self.keep(reader, "story", &page, &items)?,
            // Without a story, the site goes on to the profile.
            Err(Trouble::This(why)) => {
                let path = reader.window.eval("location.pathname")?;
                if path.as_str().is_some_and(|path| path.contains(&part)) {
                    self.found.problems.push(format!("Stories not read: {why}"));
                }
            }
            Err(other) => return Err(other),
        }
        reader.wait(PAUSE)?;
        for highlight in reader.find()?.into_iter().take(MOST) {
            let link = reader.link(&highlight.id);
            match reader.read(&highlight.id) {
                Ok(items) => self.keep(reader, "highlight", &link, &items)?,
                Err(Trouble::This(why)) => {
                    self.found.problems.push(format!("{link} not read: {why}"));
                }
                Err(other) => return Err(other),
            }
            reader.wait(PAUSE)?;
        }
        Ok(())
    }
}

/// `root` holds `stories/<profile>.json` and a folder with the files of each profile.
fn check(window: &mut Window, base: &str, profile: &str, root: &Path) -> Found {
    let (parent, name) = follows::place(root, "stories", profile, "json");
    let state_file = parent.join(name);
    let folder = parent.join(media::safe_name(profile));
    let ready = std::fs::create_dir_all(&folder)
        .map_err(|error| format!("The folder could not be made ({error})"))
        .and_then(|()| State::load(&state_file))
        .and_then(|state| window.listen(Site::Instagram.loads()).map(|()| state));
    let state = match ready {
        Ok(state) => state,
        Err(why) => {
            return Found {
                problems: vec![why],
                ..Found::default()
            };
        }
    };
    let stop = AtomicBool::new(false);
    let mut reader = Reader {
        window,
        base,
        profile,
        refused: false,
        private: false,
        cancel: &stop,
        enough: &stop,
        tell: &|_| {},
    };
    let mut check = Check {
        folder,
        state_file,
        state,
        found: Found::default(),
    };
    if let Err(trouble) = check.run(&mut reader) {
        check.found.problems.push(trouble.why());
    }
    check.found
}

/// The exit code: 0 when all went well, 1 when something was not checked or saved, 2 for a
/// name that can't be one. New items are reported either way.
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
    let stop = AtomicBool::new(false);
    let page = format!("{INSTAGRAM}/{profile}/");
    let window = Window::open_kept(&data.join("logins"), &page, &stop).and_then(|mut window| {
        if posts::signed_in(&mut window, Site::Instagram)? {
            Ok(window)
        } else {
            Err("Not logged in. Log in once on the \"Instagram, TikTok\" page".into())
        }
    });
    let found = match window {
        Ok(mut window) => check(&mut window, INSTAGRAM, &profile, &data),
        Err(why) => Found {
            problems: vec![why],
            ..Found::default()
        },
    };
    let now = clock::now();
    let problems = found.problems.iter().map(|why| format!("PROBLEM {why}"));
    let report: String = found
        .new
        .iter()
        .cloned()
        .chain(problems)
        .chain([format!("DONE {} new", found.new.len())])
        .map(|line| format!("{now} {profile} {line}\n"))
        .collect();
    // Without a console or a pipe there is nowhere to print, and the log is enough.
    let _ = std::io::stdout().write_all(report.as_bytes());
    let folder = data.join("stories");
    let logged = std::fs::create_dir_all(&folder).and_then(|()| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join("watch.log"))?
            .write_all(report.as_bytes())
    });
    i32::from(logged.is_err() || !found.problems.is_empty())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn seen(id: &str, media: &str, sha256: &str, file: &str) -> Seen {
        Seen {
            id: id.into(),
            media: media.into(),
            sha256: sha256.into(),
            file: file.into(),
            ..Seen::default()
        }
    }

    #[test]
    fn a_sticker_is_added_once_to_an_item_saved_before() {
        let mut state = State {
            items: vec![Seen {
                id: "1".into(),
                file: "2026-02-01 story s.jpg".into(),
                kind: "story".into(),
                ..Seen::default()
            }],
        };
        let place = Place {
            name: "Pier".into(),
            at: None,
        };
        assert!(!state.place("2", "", &place));
        assert!(state.place("1", "", &place));
        assert!(!state.place("1", "", &place));
        assert_eq!(state.items[0].place, Some(place));
    }

    #[test]
    fn known_items_are_told_from_new_ones() {
        let mut state = State::default();
        assert!(state.merge(seen("1", "a.jpg", "aa", "first.jpg")));
        assert!(state.knows("1", "other.jpg"));
        assert!(state.knows("", "a.jpg"));
        assert!(!state.knows("2", "b.jpg"));
        // Clicked-through items and failed addresses have nothing to match on.
        assert!(!state.knows("", ""));
        // The same content under another name is noted, but is not news.
        assert!(!state.merge(seen("", "b.jpg", "aa", "second.jpg")));
        assert!(state.knows("", "b.jpg"));
        assert_eq!(state.items[1].file, "first.jpg");
    }

    #[test]
    fn a_damaged_state_is_not_an_empty_one() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state.json");
        assert!(State::load(&path).unwrap().items.is_empty());
        std::fs::write(&path, "{").unwrap();
        assert!(State::load(&path).is_err());
    }

    #[test]
    fn files_are_named_by_day_kind_and_content() {
        assert_eq!(
            file_name("2026-01-02", "story", "0123456789abcdef", "mp4"),
            "2026-01-02 story 0123456789ab.mp4"
        );
    }

    #[test]
    fn only_the_stories_of_the_profile_are_read() {
        let reel = |id: &str, user: &str, items: &[&str]| {
            let items: Vec<_> = items.iter().map(|id| json!({"id": id})).collect();
            json!({"id": id, "user": {"username": user}, "items": items})
        };
        let answer = json!({"reels_media": [
            reel("7", "Fixture", &["70_7"]),
            reel("8", "stranger", &["80", "81"]),
            reel("highlight:9", "fixture", &["90", "91"])]});
        let ids: Vec<_> = story("fixture", &answer)
            .unwrap()
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(ids, ["70"]);
        assert_eq!(story("nobody", &answer), None);
    }

    #[test]
    #[ignore = "opens browser windows on a made-up site on this computer"]
    fn live_window_reports_each_item_once() {
        let base = super::super::tests::made_up_site();
        let root = tempfile::tempdir().unwrap();
        let run = || {
            let stop = AtomicBool::new(false);
            let mut window = Window::open(&format!("{base}/fixture/"), &stop).unwrap();
            check(&mut window, &base, "fixture", root.path())
        };
        let first = run();
        // The story, two photos of "Summer" and two of "Food".
        assert_eq!(first.new.len(), 5, "{first:?}");
        assert!(first.new[0].starts_with("NEW story "));
        assert!(run().new.is_empty());
    }
}
