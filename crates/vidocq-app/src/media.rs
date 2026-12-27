//! Saves the profile pictures of found accounts, in the largest size that everyone can see.

use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use reqwest::{Url, blocking::Client};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    clock,
    photos::{self, Missed, Run, Step, Summary},
    picture, sites, sources,
};

const LARGEST: u64 = 25 * 1024 * 1024;
pub const MANIFEST: &str = "manifest.json";

/// Whether this is a size such as "400x400".
fn is_size(text: &str) -> bool {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    text.split_once('x')
        .is_some_and(|(width, height)| number(width) && number(height))
}

/// Splits "folder/name.jpg" into "folder/name" and ".jpg".
fn split_ending(path: &str) -> (&str, &str) {
    match path.rfind('.') {
        Some(dot) if !path[dot..].contains('/') => path.split_at(dot),
        _ => (path, ""),
    }
}

/// The address of the largest public version, for sites where it is known.
pub fn best_url(platform: &str, url: &Url) -> Url {
    let mut best = url.clone();
    let (stem, ending) = split_ending(url.path());
    match (platform, url.host_str().unwrap_or_default()) {
        ("x" | "twitter", "pbs.twimg.com") => {
            if let Some((name, size)) = stem.rsplit_once('_')
                && (matches!(size, "normal" | "bigger" | "mini") || is_size(size))
            {
                best.set_path(&format!("{name}{ending}"));
            }
            best.set_query(Some("name=orig"));
        }
        ("twitch", "static-cdn.jtvnw.net") => {
            if let Some((name, size)) = stem.rsplit_once('-')
                && is_size(size)
            {
                best.set_path(&format!("{name}-600x600{ending}"));
            }
        }
        ("github", "avatars.githubusercontent.com") => {
            let kept: Vec<_> = url
                .query_pairs()
                .into_owned()
                .filter(|(key, _)| key != "size" && key != "s")
                .collect();
            best.query_pairs_mut()
                .clear()
                .extend_pairs(kept)
                .append_pair("size", "460");
        }
        ("pinterest", "i.pinimg.com") => {
            best.set_path(&url.path().replacen("/236x/", "/originals/", 1));
        }
        _ => {}
    }
    best
}

/// The file ending that fits the picture, or nothing when it can't be opened as one.
pub fn ending(bytes: &[u8]) -> Option<&'static str> {
    picture::decode(bytes)?;
    photos::extension(bytes)
}

/// A folder name that Windows accepts and that can't lead out of its folder. A changed name
/// gets a code, so two different names never share a folder.
pub fn safe_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .take(80)
        .collect();
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    // Windows keeps names such as "con" and "com1.txt" for devices.
    let device = clean.split('.').next().unwrap_or_default().trim_end();
    let device = device.to_ascii_lowercase();
    let reserved = matches!(device.as_str(), "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|port| {
            let number = device.strip_prefix(port);
            number.is_some_and(|number| number.chars().count() == 1)
        });
    if clean == name && !clean.is_empty() && !reserved {
        return name.to_owned();
    }
    let code = format!("{:x}", Sha256::digest(name.as_bytes()));
    format!("_{clean}-{}", &code[..8])
}

pub fn folder(root: &Path, platform: &str, username: &str) -> PathBuf {
    root.join(safe_name(platform))
        .join(safe_name(sites::short_name(platform, username)))
}

/// Where all pictures go.
pub fn root() -> Option<PathBuf> {
    let data = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(data).join("Vidocq").join("pictures"))
}

/// A picture to save, and whose it is.
pub struct Wanted {
    platform: String,
    username: String,
    profile_url: String,
    url: Url,
}

/// The pictures of all matches that are not hidden.
pub fn wanted(rows: &[Value]) -> Vec<Wanted> {
    rows.iter()
        .filter(|row| row["removed"] != true)
        .filter_map(|row| {
            let profile = &row["profile"];
            let text = |key: &str| profile[key].as_str().map(str::to_owned);
            Some(Wanted {
                platform: text("platform")?,
                username: text("username")?,
                profile_url: text("url")?,
                url: Url::parse(profile["picture"]["url"].as_str()?).ok()?,
            })
        })
        .collect()
}

/// What is known about a saved picture. It lies next to it.
#[derive(Debug, PartialEq, Deserialize, Serialize)]
pub struct Manifest {
    platform: String,
    username: String,
    profile_url: String,
    pub image_url: String,
    /// UTC.
    pub fetched_at: String,
    pub file: String,
    pub sha256: String,
    /// The look fingerprint. Empty for a blank picture, which has none.
    look: String,
}

impl Manifest {
    /// Sites can pack the same picture anew, so the same look is enough.
    fn same_picture(&self, other: &Self) -> bool {
        self.sha256 == other.sha256 || !self.look.is_empty() && self.look == other.look
    }
}

/// The manifest in this folder, if its picture is still there and unchanged.
pub fn saved(folder: &Path) -> Option<Manifest> {
    let text = std::fs::read(folder.join(MANIFEST)).ok()?;
    let manifest: Manifest = serde_json::from_slice(&text).ok()?;
    let bytes = std::fs::read(folder.join(&manifest.file)).ok()?;
    (format!("{:x}", Sha256::digest(bytes)) == manifest.sha256).then_some(manifest)
}

/// The SHA-256 and look fingerprints of the profile picture that is saved now.
pub fn current(root: &Path, platform: &str, username: &str) -> Option<(String, String)> {
    saved(&folder(root, platform, username)).map(|manifest| (manifest.sha256, manifest.look))
}

/// Accounts that have the same saved profile picture.
#[derive(Debug, PartialEq)]
pub struct Group {
    /// Platform and username.
    pub accounts: Vec<(String, String)>,
    /// Empty when only the files are the same.
    pub look: String,
}

/// The saved profile pictures that more than one account has, the most used first.
pub fn matches(root: &Path) -> Vec<Group> {
    let folders = |folder: &Path| {
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        entries.map(|entry| entry.path())
    };
    let mut same: Vec<Vec<Manifest>> = Vec::new();
    // Each picture is compared with all others, because looks that are only close have no order
    // to search in. Beyond some 10,000 pictures that takes a while, but nothing is left out.
    for manifest in folders(root)
        .flat_map(|platform| folders(&platform))
        .filter_map(|account| saved(&account))
    {
        // One picture can tie two groups together: one by its file, the other by its look.
        let (tied, mut rest): (Vec<_>, Vec<_>) = same.into_iter().partition(|group| {
            group.iter().any(|other| {
                other.same_picture(&manifest) || picture::same_look(&other.look, &manifest.look)
            })
        });
        rest.push(tied.into_iter().flatten().chain([manifest]).collect());
        same = rest;
    }
    let mut groups: Vec<Group> = same
        .into_iter()
        .map(|group| {
            let looks = group.iter().map(|manifest| &manifest.look);
            let look = looks.filter(|look| !look.is_empty()).min().cloned();
            let mut accounts: Vec<_> = group
                .into_iter()
                .map(|manifest| (manifest.platform, manifest.username))
                .collect();
            accounts.sort();
            accounts.dedup();
            Group {
                accounts,
                look: look.unwrap_or_default(),
            }
        })
        .filter(|group| group.accounts.len() > 1)
        .collect();
    groups.sort_by(|a, b| {
        let order = b.accounts.len().cmp(&a.accounts.len());
        order
            .then_with(|| a.look.cmp(&b.look))
            .then_with(|| a.accounts.cmp(&b.accounts))
    });
    groups
}

/// A half-written file must never look like a saved one.
pub fn write(folder: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let part = folder.join(format!("{name}.part"));
    std::fs::write(&part, bytes)
        .and_then(|()| std::fs::rename(&part, folder.join(name)))
        .map_err(|error| format!("A file could not be written ({error})"))
}

/// A downloaded picture that can be opened.
pub struct Loaded {
    pub url: Url,
    pub bytes: Vec<u8>,
    pub ending: &'static str,
}

fn pixels(bytes: &[u8]) -> u64 {
    picture::decode(bytes).map_or(0, |one| u64::from(one.width()) * u64::from(one.height()))
}

/// Returns false when the same picture is already there, at least as large.
fn store(root: &Path, wanted: &Wanted, loaded: &Loaded) -> Result<bool, String> {
    let folder = folder(root, &wanted.platform, &wanted.username);
    let manifest = Manifest {
        platform: wanted.platform.clone(),
        username: wanted.username.clone(),
        profile_url: wanted.profile_url.clone(),
        image_url: loaded.url.to_string(),
        fetched_at: clock::now(),
        file: format!("profile.{}", loaded.ending),
        sha256: format!("{:x}", Sha256::digest(&loaded.bytes)),
        look: picture::look(&loaded.bytes).unwrap_or_default(),
    };
    if let Some(old) = saved(&folder)
        && old.same_picture(&manifest)
    {
        let larger = old.sha256 != manifest.sha256
            && std::fs::read(folder.join(&old.file))
                .is_ok_and(|bytes| pixels(&loaded.bytes) > pixels(&bytes));
        if !larger {
            return Ok(false);
        }
    }
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    write(&folder, &manifest.file, &loaded.bytes)?;
    let text = serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?;
    write(&folder, MANIFEST, &text)?;
    // The picture before this one can have another ending.
    for ending in ["jpg", "png", "webp", "gif"] {
        if ending != loaded.ending {
            let _ = std::fs::remove_file(folder.join(format!("profile.{ending}")));
        }
    }
    Ok(true)
}

pub fn download(client: &Client, url: Url) -> Result<Loaded, String> {
    // The log must not name the account, so problems never hold the address.
    let response = client
        .get(url.clone())
        .send()
        .map_err(|_| "The site could not be reached")?;
    let code = response.status().as_u16();
    if code != 200 {
        return Err(format!("The site answered with code {code}"));
    }
    let mut bytes = Vec::new();
    response
        .take(LARGEST + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "The download broke off")?;
    if bytes.len() as u64 > LARGEST {
        return Err(format!(
            "The picture is larger than {} MB",
            LARGEST / 1024 / 1024
        ));
    }
    let ending = ending(&bytes).ok_or("The site sent something that isn't a picture")?;
    Ok(Loaded { url, bytes, ending })
}

/// Loads the best version. Not every picture has one, so the known address comes next.
fn fetch(client: &Client, wanted: &Wanted) -> Result<Loaded, String> {
    let best = best_url(&wanted.platform, &wanted.url);
    let upgraded = best != wanted.url;
    match download(client, best) {
        Err(_) if upgraded => download(client, wanted.url.clone()),
        result => result,
    }
}

fn save(
    all: &[Wanted],
    root: &Path,
    cancel: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<Summary, String> {
    let client = sources::client()?;
    let mut summary = Summary {
        folder: root.to_owned(),
        ..Summary::default()
    };
    for (index, wanted) in all.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            summary.stopped = true;
            break;
        }
        match fetch(&client, wanted).and_then(|loaded| store(root, wanted, &loaded)) {
            Ok(true) => summary.new += 1,
            Ok(false) => summary.already += 1,
            Err(why) => summary.missed.push(Missed {
                date: None,
                link: wanted.profile_url.clone(),
                why,
            }),
        }
        tell(Step::Saved(index + 1, all.len()));
    }
    Ok(summary)
}

/// Saves the pictures in the background.
pub fn start(all: Vec<Wanted>, root: PathBuf, repaint: impl Fn() + Send + 'static) -> Run {
    photos::run(repaint, move |cancel, _, tell| {
        save(&all, &root, cancel, tell)
    })
}

pub fn describe(summary: &Summary) -> String {
    let noun = if summary.new == 1 {
        "picture"
    } else {
        "pictures"
    };
    format!(
        "Saved {} {noun}, {} already saved, {} failed. Folder: {}",
        summary.new,
        summary.already,
        summary.missed.len(),
        summary.folder.display()
    )
}

#[cfg(test)]
mod tests {
    use image::ImageFormat;
    use serde_json::json;

    use super::*;

    fn best(platform: &str, url: &str) -> String {
        best_url(platform, &Url::parse(url).unwrap()).into()
    }

    #[test]
    fn known_thumbnails_become_the_largest_version() {
        for (platform, url, expected) in [
            (
                "x",
                "https://pbs.twimg.com/profile_images/1/my_cat_normal.jpg?name=small",
                "https://pbs.twimg.com/profile_images/1/my_cat.jpg?name=orig",
            ),
            (
                "twitter",
                "https://pbs.twimg.com/profile_images/1/abc_400x400.png",
                "https://pbs.twimg.com/profile_images/1/abc.png?name=orig",
            ),
            (
                "x",
                "https://pbs.twimg.com/profile_images/1/my_cat",
                "https://pbs.twimg.com/profile_images/1/my_cat?name=orig",
            ),
            (
                "twitch",
                "https://static-cdn.jtvnw.net/jtv_user_pictures/a-b-profile_image-70x70.png",
                "https://static-cdn.jtvnw.net/jtv_user_pictures/a-b-profile_image-600x600.png",
            ),
            (
                "twitch",
                "https://static-cdn.jtvnw.net/jtv_user_pictures/a-profile_image-300x300.jpeg",
                "https://static-cdn.jtvnw.net/jtv_user_pictures/a-profile_image-600x600.jpeg",
            ),
            (
                "github",
                "https://avatars.githubusercontent.com/u/1?size=40&v=4",
                "https://avatars.githubusercontent.com/u/1?v=4&size=460",
            ),
            (
                "github",
                "https://avatars.githubusercontent.com/u/1",
                "https://avatars.githubusercontent.com/u/1?size=460",
            ),
            (
                "pinterest",
                "https://i.pinimg.com/236x/aa/bb/c.jpg",
                "https://i.pinimg.com/originals/aa/bb/c.jpg",
            ),
        ] {
            assert_eq!(best(platform, url), expected);
        }
    }

    #[test]
    fn other_addresses_stay_the_same() {
        for (platform, url) in [
            ("gitlab", "https://gitlab.com/uploads/a_normal.png?width=96"),
            ("x", "https://example.org/a_normal.jpg?name=small"),
            (
                "github",
                "https://avatars.githubusercontent.com.example.org/u/1",
            ),
            ("twitch", "https://static-cdn.jtvnw.net/a-profile_image.png"),
            ("pinterest", "https://i.pinimg.com/originals/aa/c.jpg"),
        ] {
            assert_eq!(best(platform, url), url);
        }
    }

    #[test]
    fn the_ending_comes_from_the_picture_itself() {
        for (format, expected) in [
            (ImageFormat::Jpeg, "jpg"),
            (ImageFormat::Png, "png"),
            (ImageFormat::WebP, "webp"),
            (ImageFormat::Gif, "gif"),
        ] {
            assert_eq!(ending(&picture::drawing(1, 40, format)), Some(expected));
        }
        let whole = picture::drawing(1, 40, ImageFormat::Png);
        assert_eq!(ending(&whole[..60]), None);
        assert_eq!(ending(b"<html>Not found</html>"), None);
    }

    #[test]
    fn names_stay_inside_their_folder() {
        let root = Path::new("pictures");
        assert_eq!(
            folder(root, "github", "Fix.ture_1"),
            root.join("github").join("Fix.ture_1")
        );
        assert_eq!(
            folder(root, "bluesky", "fixture.bsky.social"),
            root.join("bluesky").join("fixture")
        );
        for name in [
            "..",
            ".",
            "",
            "../../up",
            r"..\up",
            r"C:\Windows",
            "/etc",
            "con",
            "LPT1.txt",
            "dot.",
            "space ",
            "a\nb",
            &"long".repeat(50),
        ] {
            let safe = safe_name(name);
            assert_ne!(safe, name);
            assert!(!safe.contains(['/', '\\', ':', '\n']), "{safe}");
            assert!(safe.starts_with('_') && safe.len() < 100, "{safe}");
            assert_eq!(folder(root, "github", name).components().count(), 3);
        }
        assert_ne!(safe_name("a/b"), safe_name("a:b"));
    }

    fn wanted_picture() -> Wanted {
        Wanted {
            platform: "github".into(),
            username: "fixture".into(),
            profile_url: "https://github.com/fixture".into(),
            url: Url::parse("https://example.org/small.png").unwrap(),
        }
    }

    fn loaded(seed: u32, side: u32, format: ImageFormat) -> Loaded {
        let bytes = picture::drawing(seed, side, format);
        Loaded {
            url: Url::parse("https://example.org/large.png").unwrap(),
            ending: ending(&bytes).unwrap(),
            bytes,
        }
    }

    #[test]
    fn manifests_are_read_back() {
        let root = tempfile::tempdir().unwrap();
        let picture = loaded(1, 200, ImageFormat::Png);
        assert!(store(root.path(), &wanted_picture(), &picture).unwrap());
        let folder = folder(root.path(), "github", "fixture");
        let manifest = saved(&folder).unwrap();
        assert_eq!(
            manifest,
            Manifest {
                platform: "github".into(),
                username: "fixture".into(),
                profile_url: "https://github.com/fixture".into(),
                image_url: "https://example.org/large.png".into(),
                fetched_at: manifest.fetched_at.clone(),
                file: "profile.png".into(),
                sha256: format!("{:x}", Sha256::digest(&picture.bytes)),
                look: picture::sample(1).0,
            }
        );
        assert!(manifest.fetched_at.ends_with('Z'));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
    }

    #[test]
    fn only_new_and_changed_pictures_are_written() {
        let root = tempfile::tempdir().unwrap();
        let keep = |picture: &Loaded| store(root.path(), &wanted_picture(), picture).unwrap();
        let folder = folder(root.path(), "github", "fixture");
        let first = loaded(1, 200, ImageFormat::Png);
        assert!(keep(&first));
        assert!(!keep(&first));
        // The same picture in another file format.
        assert!(!keep(&loaded(1, 200, ImageFormat::WebP)));
        assert!(folder.join("profile.png").is_file());

        assert!(keep(&loaded(2, 200, ImageFormat::WebP)));
        assert!(!folder.join("profile.png").exists());
        assert_eq!(saved(&folder).unwrap().file, "profile.webp");

        // A lost or damaged file is saved again.
        std::fs::write(folder.join("profile.webp"), "damaged").unwrap();
        assert!(keep(&loaded(2, 200, ImageFormat::WebP)));
        assert!(!keep(&loaded(2, 200, ImageFormat::WebP)));
    }

    #[test]
    fn a_larger_copy_replaces_a_small_one_but_not_the_other_way_round() {
        let root = tempfile::tempdir().unwrap();
        let keep = |picture: &Loaded| store(root.path(), &wanted_picture(), picture).unwrap();
        let small = loaded(1, 180, ImageFormat::Png);
        let large = loaded(1, 360, ImageFormat::Png);
        assert_eq!(picture::look(&small.bytes), picture::look(&large.bytes));
        assert!(keep(&small));
        assert!(keep(&large));
        assert!(!keep(&small));
        let folder = folder(root.path(), "github", "fixture");
        assert_eq!(
            std::fs::read(folder.join("profile.png")).unwrap(),
            large.bytes
        );
    }

    #[test]
    fn a_resized_copy_with_a_slightly_different_look_matches() {
        let root = tempfile::tempdir().unwrap();
        let look = picture::sample(1).0;
        // One bit of the shape is different.
        let last = u8::from_str_radix(&look[31..32], 16).unwrap() ^ 1;
        let near = format!("{}{last:x}{}", &look[..31], &look[32..]);
        assert_ne!(look, near);
        keep(root.path(), "github", "one", "1", &look);
        keep(root.path(), "gitlab", "two", "2", &near);
        keep(root.path(), "reddit", "three", "3", &picture::sample(2).0);
        let all = [("github", "one"), ("gitlab", "two")];
        assert_eq!(matches(root.path()), [group(look.min(near).as_str(), &all)]);
    }

    #[test]
    fn blank_pictures_only_match_by_their_bytes() {
        let manifest = |sha256: &str, look: &str| Manifest {
            platform: String::new(),
            username: String::new(),
            profile_url: String::new(),
            image_url: String::new(),
            fetched_at: String::new(),
            file: String::new(),
            sha256: sha256.into(),
            look: look.into(),
        };
        assert!(manifest("a", "").same_picture(&manifest("a", "")));
        assert!(!manifest("a", "").same_picture(&manifest("b", "")));
        assert!(manifest("a", "look").same_picture(&manifest("b", "look")));
    }

    /// Saves a made-up picture with this look.
    fn keep(root: &Path, platform: &str, username: &str, bytes: &str, look: &str) -> PathBuf {
        let folder = folder(root, platform, username);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("profile.png"), bytes).unwrap();
        let manifest = Manifest {
            platform: platform.into(),
            username: username.into(),
            profile_url: String::new(),
            image_url: String::new(),
            fetched_at: String::new(),
            file: "profile.png".into(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
            look: look.into(),
        };
        let text = serde_json::to_vec(&manifest).unwrap();
        std::fs::write(folder.join(MANIFEST), text).unwrap();
        folder
    }

    fn group(look: &str, accounts: &[(&str, &str)]) -> Group {
        let owned =
            |(platform, username): &(&str, &str)| (platform.to_string(), username.to_string());
        Group {
            accounts: accounts.iter().map(owned).collect(),
            look: look.into(),
        }
    }

    #[test]
    fn accounts_match_by_look_or_by_file() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        assert_eq!(matches(&root.join("missing")), []);
        keep(root, "github", "single", "single", "single look");
        // Blank pictures have no look.
        keep(root, "github", "blank", "blank 1", "");
        keep(root, "gitlab", "blank", "blank 2", "");
        assert_eq!(matches(root), []);

        // The folder can't have this name, but the list must.
        keep(root, "github", "a:b", "look 1", "look");
        keep(root, "gitlab", "other", "look 2", "look");
        assert_eq!(
            matches(root),
            [group("look", &[("github", "a:b"), ("gitlab", "other")])]
        );
        // The same file as one of them, and the same look as nobody.
        keep(root, "reddit", "third", "look 2", "another look");
        let all = [("github", "a:b"), ("gitlab", "other"), ("reddit", "third")];
        assert_eq!(matches(root), [group("another look", &all)]);
    }

    #[test]
    fn one_account_ties_two_groups_together() {
        let root = tempfile::tempdir().unwrap();
        // The folders are read in this order, so the last one meets two groups.
        keep(root.path(), "a", "file", "same", "1");
        keep(root.path(), "b", "look", "other", "2");
        keep(root.path(), "c", "both", "same", "2");
        let all = [("a", "file"), ("b", "look"), ("c", "both")];
        assert_eq!(matches(root.path()), [group("1", &all)]);
    }

    #[test]
    fn damaged_and_missing_pictures_do_not_match() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        keep(root, "github", "whole", "1", "look");
        let folder = keep(root, "github", "damaged", "2", "look");
        std::fs::write(folder.join(MANIFEST), "damaged").unwrap();
        let folder = keep(root, "github", "missing", "3", "look");
        std::fs::remove_file(folder.join("profile.png")).unwrap();
        let folder = keep(root, "github", "changed", "4", "look");
        std::fs::write(folder.join("profile.png"), "changed").unwrap();
        assert_eq!(matches(root), []);
    }

    #[test]
    fn the_largest_groups_come_first() {
        let root = tempfile::tempdir().unwrap();
        for (platform, username, look) in [
            ("gitlab", "z", "b"),
            ("github", "y", "b"),
            ("github", "x", "b"),
            ("github", "2", "c"),
            ("github", "1", "c"),
            ("github", "4", "a"),
            ("github", "3", "a"),
        ] {
            keep(root.path(), platform, username, username, look);
        }
        assert_eq!(
            matches(root.path()),
            [
                group("b", &[("github", "x"), ("github", "y"), ("gitlab", "z")]),
                group("a", &[("github", "3"), ("github", "4")]),
                group("c", &[("github", "1"), ("github", "2")]),
            ]
        );
    }

    #[test]
    fn hidden_matches_and_ones_without_a_picture_are_left_out() {
        let row = |name: &str, picture: Value| {
            json!({"profile": {"platform": "github", "username": name,
                "url": "https://github.com/fixture", "picture": picture}})
        };
        let picture = json!({"url": "https://example.org/a.png", "hash": "", "small": ""});
        let mut hidden = row("hidden", picture.clone());
        hidden["removed"] = json!(true);
        let rows = [row("shown", picture), hidden, row("bare", Value::Null)];
        let names: Vec<_> = wanted(&rows).into_iter().map(|one| one.username).collect();
        assert_eq!(names, ["shown"]);
    }

    #[test]
    fn the_summary_counts_and_names_the_folder() {
        let summary = Summary {
            folder: "pictures".into(),
            new: 2,
            already: 1,
            ..Summary::default()
        };
        assert_eq!(
            describe(&summary),
            "Saved 2 pictures, 1 already saved, 0 failed. Folder: pictures"
        );
    }
}
