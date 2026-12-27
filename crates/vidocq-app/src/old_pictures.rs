//! Saves earlier profile pictures from the copies that the Wayback Machine kept of a profile.

use std::{
    cell::Cell,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use flate2::read::MultiGzDecoder;
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    app_log, media,
    old_pages::{self, Copy},
    picture,
};

/// The newest different copies of a profile that are opened.
const MOST_COPIES: usize = 30;
const LARGEST_PAGE: u64 = 2 * 1024 * 1024;
const LARGEST_PICTURE: u64 = 10 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
/// Between two questions. The archive locks out visitors who hurry.
const PAUSE: Duration = Duration::from_secs(1);
/// After this many failures in a row the archive is left alone.
const MOST_FAILURES: usize = 3;
pub const FOLDER: &str = "_old";
const MANIFEST: &str = "manifest.json";

/// An account whose old pictures are wanted.
pub struct Profile {
    platform: String,
    username: String,
    url: Url,
}

fn profile(row: &Value) -> Option<Profile> {
    let profile = &row["profile"];
    if row["removed"] == true {
        return None;
    }
    Some(Profile {
        platform: profile["platform"].as_str()?.to_owned(),
        username: profile["username"].as_str()?.to_owned(),
        url: old_pages::read_link(profile["url"].as_str()?).ok()?,
    })
}

/// Whether this match is not hidden and has a link to look for.
pub fn has_link(row: &Value) -> bool {
    profile(row).is_some()
}

pub fn profiles(rows: &[Value]) -> Vec<Profile> {
    rows.iter().filter_map(profile).collect()
}

/// The newest copies that differ from each other, from newest to oldest.
fn newest(mut copies: Vec<Copy>) -> Vec<Copy> {
    copies.sort_by(|left, right| right.cmp(left));
    let mut seen = Vec::new();
    copies.retain(|copy| {
        let new = copy.digest.is_empty() || !seen.contains(&copy.digest);
        seen.push(copy.digest.clone());
        new
    });
    copies.truncate(MOST_COPIES);
    copies
}

/// The page as it was kept, without the archive's own additions.
fn page_address(copy: &Copy) -> String {
    format!("https://web.archive.org/web/{}id_/{}", copy.time, copy.page)
}

fn picture_address(time: &str, picture: &Url) -> String {
    format!("https://web.archive.org/web/{time}im_/{picture}")
}

/// The picture that a page names for previews. `page` is the page's own address, because a
/// short link such as "/me.jpg" belongs to that site and not to the archive.
fn picture_link(html: &str, page: &str) -> Option<Url> {
    let page = Url::parse(page).ok()?;
    let document = scraper::Html::parse_document(html);
    [
        r#"meta[property="og:image"]"#,
        r#"meta[name="twitter:image"]"#,
    ]
    .iter()
    .find_map(|tag| {
        let tag = scraper::Selector::parse(tag).unwrap();
        document
            .select(&tag)
            .filter_map(|item| item.value().attr("content"))
            .map(str::trim)
            .filter(|link| !link.is_empty())
            .filter_map(|link| page.join(link).ok())
            .find(|link| matches!(link.scheme(), "http" | "https"))
    })
}

/// "20130305010203" becomes "2013-03-05".
fn day(time: &str) -> String {
    format!("{}-{}-{}", &time[..4], &time[4..6], &time[6..8])
}

/// A name without an ending. A second picture of the same day gets the time too.
fn file_stem(folder: &Path, time: &str) -> String {
    let day = day(time);
    let taken = ["jpg", "png", "webp", "gif"]
        .iter()
        .any(|ending| folder.join(format!("{day}.{ending}")).exists());
    if taken {
        format!("{day}-{}", &time[8..])
    } else {
        day
    }
}

/// What is known about a saved picture. The list of them lies in the same folder.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Entry {
    pub file: String,
    /// When the page was copied: year, month, day and time in UTC as fourteen digits.
    pub snapshot_time: String,
    pub snapshot_url: String,
    image_url: String,
    /// Where the archive had the picture. It can be from another day than the page.
    image_snapshot_url: String,
    pub sha256: String,
    /// The look fingerprint. Empty for a blank picture, which has none.
    look: String,
}

/// The saved pictures that are still there.
pub fn entries(folder: &Path) -> Vec<Entry> {
    let mut entries: Vec<Entry> = std::fs::read(folder.join(MANIFEST))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default();
    entries.retain(|entry| folder.join(&entry.file).is_file());
    entries
}

/// A picture that can be opened, from one copy of a page.
struct Loaded {
    image_url: Url,
    found_at: Url,
    bytes: Vec<u8>,
    ending: &'static str,
}

/// Returns false when the picture is the current one or already there.
fn store(
    folder: &Path,
    current: Option<&(String, String)>,
    entries: &mut Vec<Entry>,
    copy: &Copy,
    loaded: &Loaded,
) -> Result<bool, String> {
    let sha256 = format!("{:x}", Sha256::digest(&loaded.bytes));
    let look = picture::look(&loaded.bytes).unwrap_or_default();
    let known = current
        .map(|(sha256, look)| (sha256, look))
        .into_iter()
        .chain(entries.iter().map(|entry| (&entry.sha256, &entry.look)))
        .any(|(old, old_look)| *old == sha256 || picture::same_look(old_look, &look));
    if known {
        return Ok(false);
    }
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let file = format!("{}.{}", file_stem(folder, &copy.time), loaded.ending);
    media::write(folder, &file, &loaded.bytes)?;
    entries.push(Entry {
        file,
        snapshot_time: copy.time.clone(),
        snapshot_url: page_address(copy),
        image_url: loaded.image_url.to_string(),
        image_snapshot_url: loaded.found_at.to_string(),
        sha256,
        look,
    });
    let text = serde_json::to_vec_pretty(entries).map_err(|error| error.to_string())?;
    media::write(folder, MANIFEST, &text)?;
    Ok(true)
}

/// The archive hands out raw pages the way it got them, which is often packed.
fn unpack(bytes: Vec<u8>, largest: u64) -> Vec<u8> {
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return bytes;
    }
    let mut plain = Vec::new();
    // The start of a page that breaks off is still worth reading.
    let _ = MultiGzDecoder::new(bytes.as_slice())
        .take(largest + 1)
        .read_to_end(&mut plain);
    plain
}

struct Archive {
    client: Client,
    asked: Cell<Option<Instant>>,
}

impl Archive {
    fn new() -> Result<Self, String> {
        let client = Client::builder()
            .user_agent(concat!("Vidocq/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            .https_only(true)
            // The archive sends visitors on to the nearest copy, but must not lead elsewhere.
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() <= 5
                    && attempt.url().host_str() == Some("web.archive.org")
                {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            client,
            asked: Cell::new(None),
        })
    }

    fn pause(&self) {
        if let Some(asked) = self.asked.get() {
            thread::sleep(PAUSE.saturating_sub(asked.elapsed()));
        }
        self.asked.set(Some(Instant::now()));
    }

    fn list(&self, url: &Url) -> old_pages::Answer {
        // A plain limit would keep the oldest copies. The minus asks for the newest.
        let limit = format!("-{MOST_COPIES}");
        old_pages::gather(url, |address| {
            self.pause();
            let options = [
                ("fl", "timestamp,original,digest"),
                ("collapse", "timestamp:6"),
                ("limit", &limit),
            ];
            old_pages::ask(&self.client, address, &options)
        })
    }

    /// The final address and at most one byte more than `largest`. Nothing when it isn't kept.
    fn get(&self, address: &str, largest: u64) -> Result<Option<(Url, Vec<u8>)>, String> {
        self.pause();
        let response = self
            .client
            .get(address)
            .send()
            .map_err(|error| old_pages::unreachable(&error))?;
        match response.status().as_u16() {
            200 => {}
            // A redirect that is left here leads out of the archive.
            300..=399 | 404 | 410 => return Ok(None),
            code => return Err(old_pages::refusal(code)),
        }
        let url = response.url().clone();
        let mut bytes = Vec::new();
        response
            .take(largest + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "The archive's answer was cut off. Try again.")?;
        Ok(Some((url, unpack(bytes, largest))))
    }

    /// The profile picture that this copy showed, if it names one that was kept.
    fn open(&self, copy: &Copy) -> Result<Option<Loaded>, String> {
        let Some((_, page)) = self.get(&page_address(copy), LARGEST_PAGE)? else {
            return Ok(None);
        };
        let Some(image_url) = picture_link(&String::from_utf8_lossy(&page), &copy.page) else {
            return Ok(None);
        };
        let address = picture_address(&copy.time, &image_url);
        let Some((found_at, bytes)) = self.get(&address, LARGEST_PICTURE)? else {
            return Ok(None);
        };
        if bytes.len() as u64 > LARGEST_PICTURE {
            return Ok(None);
        }
        Ok(media::ending(&bytes).map(|ending| Loaded {
            image_url,
            found_at,
            bytes,
            ending,
        }))
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    folder: PathBuf,
    new: usize,
    already: usize,
    /// Copies that show no picture.
    bare: usize,
    /// Copies that the archive didn't open.
    failed: usize,
    problem: Option<String>,
}

pub enum Step {
    /// Profiles the archive was asked about, out of all.
    Asked(usize, usize),
    Checked {
        done: usize,
        all: usize,
        saved: usize,
    },
    Done(Result<Summary, String>),
}

/// `list` finds the copies of a profile and `open` gets the picture of one copy.
fn save(
    profiles: &[Profile],
    root: &Path,
    cancel: &AtomicBool,
    tell: &dyn Fn(Step),
    list: &dyn Fn(&Url) -> old_pages::Answer,
    open: &dyn Fn(&Copy) -> Result<Option<Loaded>, String>,
) -> Result<Summary, String> {
    let stopped = || cancel.load(Ordering::Relaxed);
    let old = root.join(FOLDER);
    let mut summary = Summary {
        folder: old.clone(),
        ..Summary::default()
    };
    let (mut found, mut answered, mut failures) = (Vec::new(), false, 0);
    for (index, profile) in profiles.iter().enumerate() {
        if stopped() {
            return Ok(summary);
        }
        match list(&profile.url) {
            Ok((copies, problem)) => {
                (answered, failures) = (true, 0);
                summary.problem = problem.or(summary.problem);
                found.push((profile, newest(copies)));
            }
            Err(problem) => {
                failures += 1;
                summary.problem = Some(problem);
            }
        }
        tell(Step::Asked(index + 1, profiles.len()));
        if failures == MOST_FAILURES {
            break;
        }
    }
    if !answered && let Some(problem) = summary.problem {
        return Err(problem);
    }

    let all = found.iter().map(|(_, copies)| copies.len()).sum();
    let mut done = 0;
    failures = 0;
    for (profile, copies) in &found {
        let folder = media::folder(&old, &profile.platform, &profile.username);
        let current = media::current(root, &profile.platform, &profile.username);
        let mut entries = entries(&folder);
        for copy in copies {
            if stopped() {
                return Ok(summary);
            }
            let address = page_address(copy);
            if entries.iter().any(|entry| entry.snapshot_url == address) {
                summary.already += 1;
            } else {
                let opened = open(copy);
                // Stop can be pressed while the archive takes its time.
                if stopped() {
                    return Ok(summary);
                }
                match opened {
                    Ok(loaded) => {
                        failures = 0;
                        match loaded {
                            None => summary.bare += 1,
                            Some(loaded) => {
                                if store(&folder, current.as_ref(), &mut entries, copy, &loaded)? {
                                    summary.new += 1;
                                } else {
                                    summary.already += 1;
                                }
                            }
                        }
                    }
                    Err(problem) => {
                        failures += 1;
                        summary.failed += 1;
                        summary.problem = Some(problem);
                    }
                }
            }
            done += 1;
            tell(Step::Checked {
                done,
                all,
                saved: summary.new,
            });
            if failures == MOST_FAILURES {
                summary.failed += all - done;
                return Ok(summary);
            }
        }
    }
    Ok(summary)
}

/// Dropping it stops the work.
pub struct Run {
    pub steps: mpsc::Receiver<Step>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Saves the old pictures in the background.
pub fn start(profiles: Vec<Profile>, root: PathBuf, repaint: impl Fn() + Send + 'static) -> Run {
    let (sender, steps) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    thread::spawn(move || {
        let tell = |step| {
            let _ = sender.send(step);
            repaint();
        };
        let result = Archive::new().and_then(|archive| {
            save(
                &profiles,
                &root,
                &stop,
                &tell,
                &|url| archive.list(url),
                &|copy| archive.open(copy),
            )
        });
        app_log::note(match &result {
            Ok(summary) => format!("Old pictures: {}", counts(summary)),
            Err(problem) => format!("Old pictures: {problem}"),
        });
        tell(Step::Done(result));
    });
    Run { steps, cancel }
}

fn pictures(count: usize) -> &'static str {
    if count == 1 {
        "old picture"
    } else {
        "old pictures"
    }
}

fn counts(summary: &Summary) -> String {
    let pages = |count| if count == 1 { "page" } else { "pages" };
    let mut line = format!(
        "Saved {} {}, {} already had, {} archived {} had none",
        summary.new,
        pictures(summary.new),
        summary.already,
        summary.bare,
        pages(summary.bare)
    );
    if summary.failed > 0 {
        line += &format!(
            ", {} {} could not be opened",
            summary.failed,
            pages(summary.failed)
        );
    }
    line.push('.');
    if let Some(problem) = &summary.problem {
        line += &format!(" Not everything could be checked: {problem}");
    }
    line
}

pub fn describe(step: &Step) -> String {
    match step {
        Step::Asked(done, all) => {
            format!("Asking the archive for old copies. {done} of {all} accounts done…")
        }
        Step::Checked { done, all, saved } => format!(
            "Checked {done}/{all} archived pages, saved {saved} {}",
            pictures(*saved)
        ),
        Step::Done(Ok(summary)) if summary.new > 0 => {
            format!("{} Folder: {}", counts(summary), summary.folder.display())
        }
        Step::Done(Ok(summary)) => counts(summary),
        Step::Done(Err(problem)) => format!("The old pictures could not be saved. {problem}"),
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, io::Write};

    use image::ImageFormat;
    use serde_json::json;

    use super::*;

    fn copy(time: &str, digest: &str) -> Copy {
        Copy {
            time: time.into(),
            page: "http://example.org/me".into(),
            digest: digest.into(),
        }
    }

    fn loaded(seed: u32, side: u32, format: ImageFormat) -> Loaded {
        let bytes = picture::drawing(seed, side, format);
        Loaded {
            image_url: Url::parse("https://example.org/me.png").unwrap(),
            found_at: Url::parse("https://web.archive.org/web/2013im_/x").unwrap(),
            ending: media::ending(&bytes).unwrap(),
            bytes,
        }
    }

    fn account(name: &str) -> Profile {
        Profile {
            platform: "github".into(),
            username: name.into(),
            url: Url::parse(&format!("https://example.org/{name}")).unwrap(),
        }
    }

    #[test]
    fn the_newest_different_copies_are_taken_from_the_index() {
        let copies = old_pages::read_index(
            br#"[["timestamp","original","digest"],
                ["20130305010203","http://example.org/me","AAA"],
                ["20140305010203","http://example.org/me","BBB"],
                ["20150305010203","http://example.org/me","AAA"],
                ["soon","http://example.org/me","CCC"],
                ["20160305010203","javascript:alert(1)","DDD"],
                [null, 5]]"#,
        )
        .unwrap();
        let expected = [copy("20150305010203", "AAA"), copy("20140305010203", "BBB")];
        assert_eq!(newest(copies), expected);
        assert_eq!(old_pages::read_index(b"[]"), Some(Vec::new()));
        for wrong in ["<html>busy</html>", r#"{"error":"timeout"}"#, "[["] {
            assert_eq!(old_pages::read_index(wrong.as_bytes()), None, "{wrong}");
        }

        let many = (0..50).map(|n| copy(&format!("201301010000{n:02}"), &n.to_string()));
        let kept = newest(many.collect());
        assert_eq!(kept.len(), MOST_COPIES);
        assert_eq!(kept[0].time, "20130101000049");
    }

    #[test]
    fn the_picture_link_comes_from_the_preview_tags() {
        let link =
            |html: &str| picture_link(html, "http://example.org/people/me").map(String::from);
        let twitter = r#"<meta name="twitter:image" content="https://example.org/t.jpg">"#;
        let og = |to: &str| format!(r#"<head>{twitter}<meta property="og:image" content="{to}">"#);
        for (html, expected) in [
            (
                og("https://cdn.example.org/a.jpg?s=1&amp;v=2"),
                "https://cdn.example.org/a.jpg?s=1&v=2",
            ),
            (og("/a.jpg"), "http://example.org/a.jpg"),
            (og("a.jpg"), "http://example.org/people/a.jpg"),
            (
                og("//cdn.example.org/a.jpg"),
                "http://cdn.example.org/a.jpg",
            ),
            (og(" "), "https://example.org/t.jpg"),
            (
                og("data:image/png;base64,AAAA"),
                "https://example.org/t.jpg",
            ),
            (twitter.to_owned(), "https://example.org/t.jpg"),
        ] {
            assert_eq!(link(&html).as_deref(), Some(expected), "{html}");
        }
        assert_eq!(link(r#"<meta property="og:title" content="Me">"#), None);
        assert_eq!(link(""), None);
    }

    #[test]
    fn addresses_ask_for_the_raw_page_and_picture() {
        let copy = copy("20130305010203", "");
        assert_eq!(
            page_address(&copy),
            "https://web.archive.org/web/20130305010203id_/http://example.org/me"
        );
        let picture = Url::parse("https://example.org/a.jpg?s=1").unwrap();
        assert_eq!(
            picture_address(&copy.time, &picture),
            "https://web.archive.org/web/20130305010203im_/https://example.org/a.jpg?s=1"
        );
    }

    #[test]
    fn packed_pages_are_unpacked_up_to_the_limit() {
        let mut packer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        packer.write_all(&[b'a'; 1000]).unwrap();
        let packed = packer.finish().unwrap();
        assert_eq!(unpack(packed.clone(), 5000), [b'a'; 1000]);
        assert_eq!(unpack(packed, 99).len(), 100);
        assert_eq!(unpack(b"<html>".to_vec(), 99), b"<html>");
    }

    #[test]
    fn only_pictures_that_look_new_are_saved() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("me");
        let mut list = Vec::new();
        let current = (String::new(), picture::sample(1).0);
        let mut keep = |time: &str, picture: &Loaded| {
            store(&folder, Some(&current), &mut list, &copy(time, ""), picture).unwrap()
        };
        assert!(!keep("20150101000000", &loaded(1, 96, ImageFormat::Jpeg)));
        assert!(keep("20140102030405", &loaded(2, 200, ImageFormat::Png)));
        assert!(!keep("20130101000000", &loaded(2, 96, ImageFormat::Jpeg)));
        // Another one from the same day, in another file format.
        assert!(keep("20140102010203", &loaded(3, 200, ImageFormat::WebP)));

        let files: Vec<_> = list.iter().map(|entry| entry.file.as_str()).collect();
        assert_eq!(files, ["2014-01-02.png", "2014-01-02-010203.webp"]);
        assert_eq!(entries(&folder), list);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);
        // A deleted picture is no longer known.
        std::fs::remove_file(folder.join("2014-01-02.png")).unwrap();
        assert_eq!(entries(&folder), list[1..]);
    }

    #[test]
    fn a_run_counts_and_a_second_run_saves_nothing_twice() {
        let root = tempfile::tempdir().unwrap();
        let list = |url: &Url| {
            let copies = match url.path() {
                "/never-copied" => Vec::new(),
                _ => ["2016", "2015", "2014", "2013"]
                    .map(|year| copy(&format!("{year}0101000000"), year))
                    .to_vec(),
            };
            Ok((copies, None))
        };
        let opened = Cell::new(0);
        let open = |copy: &Copy| {
            opened.set(opened.get() + 1);
            match &copy.time[..4] {
                "2016" => Ok(Some(loaded(1, 200, ImageFormat::Png))),
                "2015" => Ok(Some(loaded(1, 96, ImageFormat::Jpeg))),
                "2014" => Ok(None),
                _ => Err("Slow.".to_owned()),
            }
        };
        let lines = RefCell::new(Vec::new());
        let tell = |step| lines.borrow_mut().push(describe(&step));
        let go = AtomicBool::new(false);
        let all = [account("never-copied"), account("me")];
        let run = || save(&all, root.path(), &go, &tell, &list, &open).unwrap();

        let first = run();
        assert_eq!(
            counts(&first),
            "Saved 1 old picture, 1 already had, 1 archived page had none, \
             1 page could not be opened. Not everything could be checked: Slow."
        );
        assert_eq!(
            lines.borrow()[2],
            "Checked 1/4 archived pages, saved 1 old picture"
        );
        assert!(root.path().join("_old/github/me/2016-01-01.png").is_file());
        assert!(!root.path().join("_old/github/never-copied").exists());

        opened.set(0);
        let second = run();
        assert_eq!((second.new, second.already), (0, 2));
        // The page behind the saved picture is not opened again.
        assert_eq!(opened.get(), 3);

        let stop = AtomicBool::new(true);
        let stopped = save(&all, root.path(), &stop, &tell, &list, &open).unwrap();
        assert_eq!((stopped.new, stopped.already), (0, 0));
    }

    #[test]
    fn an_archive_that_keeps_failing_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let go = AtomicBool::new(false);
        let asked = Cell::new(0);
        let fail = || {
            asked.set(asked.get() + 1);
            Err("Busy.".to_owned())
        };
        let all: Vec<_> = (0..9).map(|n| account(&n.to_string())).collect();
        let result = save(
            &all,
            root.path(),
            &go,
            &|_| {},
            &|_| fail().map(|()| (vec![], None)),
            &|_| Ok(None),
        );
        assert_eq!((result, asked.get()), (Err("Busy.".into()), MOST_FAILURES));

        asked.set(0);
        let list = |_: &Url| {
            let copies = (0..9).map(|n| copy(&format!("2013010100000{n}"), &n.to_string()));
            Ok((copies.collect(), None))
        };
        let open = |_: &Copy| fail().map(|()| None);
        let summary = save(&all[..1], root.path(), &go, &|_| {}, &list, &open).unwrap();
        assert_eq!((summary.failed, asked.get()), (9, MOST_FAILURES));
    }

    #[test]
    fn hidden_matches_and_ones_without_a_link_are_left_out() {
        let row = |url: Value, removed: bool| {
            json!({"removed": removed,
                "profile": {"platform": "github", "username": "fixture", "url": url}})
        };
        let link = json!("https://github.com/fixture");
        assert!(has_link(&row(link.clone(), false)));
        let rows = [
            row(link, true),
            row(Value::Null, false),
            row(json!(""), false),
        ];
        assert!(profiles(&rows).is_empty());
    }

    #[test]
    #[ignore = "asks the real archive"]
    fn live_archive_has_the_picture_of_a_public_page() {
        let archive = Archive::new().unwrap();
        let (copies, problem) = archive
            .list(&Url::parse("https://github.com/github").unwrap())
            .unwrap();
        assert!(!newest(copies).is_empty(), "{problem:?}");
        let old = Copy {
            time: "20190531113305".into(),
            page: "https://github.com/github".into(),
            digest: String::new(),
        };
        let loaded = archive.open(&old).unwrap().unwrap();
        assert_eq!(loaded.found_at.host_str(), Some("web.archive.org"));
    }
}
