//! Lists the public clips of a Twitch channel and saves their thumbnails.
//!
//! Twitch's website asks the same address for them. It needs no login.

use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use reqwest::{Url, blocking::Client, header::CONTENT_TYPE, redirect::Policy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    app_log, clock,
    media::{self, Loaded},
    picture,
};

const PLATFORM: &str = "Twitch";
pub const ADDRESS: &str = "https://gql.twitch.tv/gql";
/// The public name of Twitch's own website. It is the same for every visitor.
pub const CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
/// The most clips that are listed for one channel.
pub const MOST: usize = 500;
/// The most clips that Twitch lists in one answer.
const PAGE: usize = 100;
/// A hundred clips take about 60 KB.
const LARGEST_ANSWER: u64 = 4 * 1024 * 1024;
const FOLDER: &str = "clips";
/// The titles and other details of the clips.
pub const CLIPS: &str = "clips.json";
const MANIFEST: &str = "manifest.json";

const QUESTION: &str = "query($login: String!, $first: Int!, $after: Cursor) { \
    user(login: $login) { \
    clips(first: $first, after: $after, criteria: {period: ALL_TIME, sort: VIEWS_DESC}) { \
    edges { cursor node { slug title viewCount createdAt thumbnailURL durationSeconds } } \
    pageInfo { hasNextPage } } } }";

const UNREADABLE: &str = "Twitch gave an answer Vidocq doesn't understand";
const NO_CLIPS: &str = "No clips found. Twitch lists none for this channel";
const STOPPED: &str = "You stopped it";

/// Whether this is the site that has clips.
pub fn has_clips(platform: &str) -> bool {
    platform.eq_ignore_ascii_case(PLATFORM)
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Clip {
    /// Twitch's own name for the clip. It is also the end of its address.
    pub slug: String,
    pub title: String,
    pub views: u64,
    /// UTC.
    pub created: String,
    pub seconds: u64,
    /// Not every clip has one.
    pub thumbnail_url: Option<String>,
    pub url: String,
}

impl Clip {
    pub fn day(&self) -> &str {
        self.created.get(..10).unwrap_or(&self.created)
    }

    /// Such as "0:59".
    pub fn length(&self) -> String {
        format!("{}:{:02}", self.seconds / 60, self.seconds % 60)
    }
}

/// What Twitch lists for a channel.
#[derive(Debug, PartialEq, Eq)]
pub struct Listing {
    pub clips: Vec<Clip>,
    /// Twitch has more clips than it listed.
    pub more: bool,
}

/// One answer of Twitch.
#[derive(Debug)]
struct Page {
    listing: Listing,
    /// Where the next answer goes on.
    cursor: Option<String>,
}

fn question(login: &str, after: Option<&str>) -> String {
    let variables = json!({"login": login, "first": PAGE, "after": after});
    json!({"query": QUESTION, "variables": variables}).to_string()
}

/// The page of a clip. A strange slug can't lead to another site.
fn clip_url(slug: &str) -> String {
    let mut url = Url::parse("https://clips.twitch.tv/").expect("a fixed address");
    url.path_segments_mut()
        .expect("web addresses have a path")
        .push(slug);
    url.into()
}

fn clip(node: &Value) -> Option<Clip> {
    let text = |key: &str| node[key].as_str().unwrap_or_default().trim().to_owned();
    let slug = text("slug");
    if matches!(slug.as_str(), "" | "." | "..") {
        return None;
    }
    let thumbnail = Url::parse(&text("thumbnailURL")).ok();
    Some(Clip {
        title: text("title"),
        views: node["viewCount"].as_u64().unwrap_or_default(),
        created: text("createdAt"),
        seconds: node["durationSeconds"].as_u64().unwrap_or_default(),
        thumbnail_url: thumbnail
            .filter(|url| url.scheme() == "https")
            .map(Into::into),
        url: clip_url(&slug),
        slug,
    })
}

/// Reads Twitch's answer. Each clip is listed once.
fn parse(answer: &[u8]) -> Result<Page, String> {
    let answer: Value = serde_json::from_slice(answer).map_err(|_| UNREADABLE)?;
    let user = &answer["data"]["user"];
    let clips = &user["clips"];
    let edges = clips["edges"].as_array();
    // An answer can hold clips and a complaint about something else.
    if edges.is_none_or(Vec::is_empty)
        && let Some(error) = answer["errors"]
            .as_array()
            .and_then(|errors| errors.first())
    {
        let message: String = error["message"]
            .as_str()
            .unwrap_or("no reason given")
            .chars()
            .take(120)
            .collect();
        return Err(format!("Twitch turned the question down ({message})"));
    }
    if answer["data"].get("user").is_some_and(Value::is_null) {
        return Err("Twitch has no such channel. Check the spelling".into());
    }
    let edges = edges.ok_or(UNREADABLE)?;
    if edges.is_empty() {
        return Err(NO_CLIPS.into());
    }
    let mut seen = HashSet::new();
    let found: Vec<_> = edges
        .iter()
        .filter_map(|edge| clip(&edge["node"]))
        .filter(|clip| seen.insert(clip.slug.clone()))
        .collect();
    if found.is_empty() {
        return Err(UNREADABLE.into());
    }
    let last = edges.last().and_then(|edge| edge["cursor"].as_str());
    Ok(Page {
        listing: Listing {
            clips: found,
            more: clips["pageInfo"]["hasNextPage"] == true,
        },
        cursor: last.filter(|cursor| !cursor.is_empty()).map(str::to_owned),
    })
}

/// Asks for one page after another, up to the limit. Twitch often refuses later pages to
/// visitors without a login, and then the clips it did list are kept.
fn collect(
    cancel: &AtomicBool,
    mut ask: impl FnMut(Option<&str>) -> Result<Page, String>,
) -> Result<Listing, String> {
    let Page {
        mut listing,
        mut cursor,
    } = ask(None)?;
    let mut seen: HashSet<_> = listing.clips.iter().map(|clip| clip.slug.clone()).collect();
    while listing.more && listing.clips.len() < MOST {
        if cancel.load(Ordering::Relaxed) {
            return Err(STOPPED.into());
        }
        let Some(after) = cursor.take() else {
            break;
        };
        let page = match ask(Some(&after)) {
            Ok(page) => page,
            Err(why) => {
                listing.more = why != NO_CLIPS;
                if listing.more {
                    app_log::note(format!("Clips: Twitch gave no further page. {why}"));
                }
                break;
            }
        };
        let before = listing.clips.len();
        let new = page.listing.clips.into_iter();
        listing
            .clips
            .extend(new.filter(|clip| seen.insert(clip.slug.clone())));
        listing.more = page.listing.more;
        // The same clips again would go on forever.
        if listing.clips.len() == before {
            break;
        }
        cursor = page.cursor;
    }
    listing.more |= listing.clips.len() > MOST;
    listing.clips.truncate(MOST);
    Ok(listing)
}

fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(concat!("Vidocq/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .https_only(true)
        .redirect(Policy::none())
        .build()
        .map_err(|error| error.to_string())
}

fn ask(client: &Client, login: &str, after: Option<&str>) -> Result<Page, String> {
    let response = client
        .post(ADDRESS)
        .header("Client-Id", CLIENT_ID)
        .header(CONTENT_TYPE, "application/json")
        .body(question(login, after))
        .send()
        .map_err(|error| {
            if error.is_timeout() {
                "Twitch took too long to answer"
            } else {
                "Twitch could not be reached"
            }
        })?;
    match response.status().as_u16() {
        200 => {}
        429 | 503 | 504 => return Err("Twitch is too busy right now. Try again later".into()),
        code => return Err(format!("Twitch answered with error {code}")),
    }
    let mut answer = Vec::new();
    response
        .take(LARGEST_ANSWER)
        .read_to_end(&mut answer)
        .map_err(|_| "Twitch's answer was cut off")?;
    parse(&answer)
}

/// The folder for the clips of one channel, next to its profile picture.
fn folder(root: &Path, login: &str) -> PathBuf {
    media::folder(root, &PLATFORM.to_lowercase(), &login.to_lowercase()).join(FOLDER)
}

/// A clip as it is kept in the list.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Record {
    #[serde(flatten)]
    clip: Clip,
    /// When Twitch last listed it, in UTC.
    fetched_at: String,
}

/// What is known about a saved thumbnail.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Entry {
    slug: String,
    clip_url: String,
    image_url: String,
    /// UTC.
    fetched_at: String,
    file: String,
    sha256: String,
    /// The look fingerprint. Empty for a blank picture, which has none.
    look: String,
}

/// A saved list. A damaged one counts as none.
pub fn read_list<T: DeserializeOwned>(folder: &Path, name: &str) -> Vec<T> {
    let Ok(bytes) = std::fs::read(folder.join(name)) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        app_log::note(format!("The list {name} from last time is damaged"));
        Vec::new()
    })
}

pub fn write_list<T: Serialize>(folder: &Path, name: &str, list: &[T]) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(list).map_err(|error| error.to_string())?;
    media::write(folder, name, &text)
}

/// Brings the kept details up to date. A clip that Twitch no longer lists stays, because it
/// may be deleted or no longer among the most watched.
fn merge(old: Vec<Record>, clips: &[Clip], now: &str) -> Vec<Record> {
    let fresh: Vec<Record> = clips
        .iter()
        .map(|clip| Record {
            clip: clip.clone(),
            fetched_at: now.to_owned(),
        })
        .collect();
    let listed: HashSet<&str> = clips.iter().map(|clip| clip.slug.as_str()).collect();
    let kept = old
        .into_iter()
        .filter(|record| !listed.contains(record.clip.slug.as_str()));
    fresh.into_iter().chain(kept).collect()
}

/// Whether the saved file is still there and unchanged.
fn intact(folder: &Path, entry: &Entry) -> bool {
    std::fs::read(folder.join(&entry.file))
        .is_ok_and(|bytes| format!("{:x}", Sha256::digest(bytes)) == entry.sha256)
}

/// Whether this thumbnail is saved already, so it doesn't have to be loaded again.
fn is_saved(folder: &Path, entries: &[Entry], clip: &Clip, image_url: &str) -> bool {
    entries.iter().any(|entry| {
        entry.slug == clip.slug && entry.image_url == image_url && intact(folder, entry)
    })
}

/// Returns false when the same thumbnail was already there under another address.
fn store(
    folder: &Path,
    entries: &mut Vec<Entry>,
    clip: &Clip,
    loaded: &Loaded,
) -> Result<bool, String> {
    let entry = Entry {
        slug: clip.slug.clone(),
        clip_url: clip.url.clone(),
        image_url: loaded.url.to_string(),
        fetched_at: clock::now(),
        file: format!("{}.{}", media::safe_name(&clip.slug), loaded.ending),
        sha256: format!("{:x}", Sha256::digest(&loaded.bytes)),
        look: picture::look(&loaded.bytes).unwrap_or_default(),
    };
    let place = entries.iter().position(|old| old.slug == clip.slug);
    let same = place.is_some_and(|place| {
        entries[place].sha256 == entry.sha256 && intact(folder, &entries[place])
    });
    if !same {
        media::write(folder, &entry.file, &loaded.bytes)?;
    }
    match place {
        Some(place) => {
            let old = std::mem::replace(&mut entries[place], entry);
            // The thumbnail before this one can have another ending.
            if old.file != entries[place].file {
                let _ = std::fs::remove_file(folder.join(media::safe_name(&old.file)));
            }
        }
        None => entries.push(entry),
    }
    write_list(folder, MANIFEST, entries)?;
    Ok(!same)
}

/// A clip whose thumbnail was not saved.
#[derive(Debug, PartialEq, Eq)]
pub struct Missed {
    pub title: String,
    pub link: String,
    pub why: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub folder: PathBuf,
    pub new: usize,
    /// Saved by an earlier run.
    pub already: usize,
    pub missed: Vec<Missed>,
}

impl Summary {
    pub fn describe(&self) -> String {
        let noun = if self.new == 1 {
            "thumbnail"
        } else {
            "thumbnails"
        };
        let mut line = format!("Saved {} {noun}, {} already had", self.new, self.already);
        if !self.missed.is_empty() {
            line += &format!(", {} missed", self.missed.len());
        }
        line + "."
    }
}

pub enum Step {
    /// The clips are known. Their thumbnails come next.
    Listed(Listing),
    /// Thumbnails done, out of all.
    Saved(usize, usize),
    Done(Result<Summary, String>),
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

/// The log must not name the channel or its clips, so it only gets counts and reasons.
fn write_down(step: &Step) {
    match step {
        Step::Listed(listing) => {
            app_log::note(format!("Clips: Twitch lists {}", listing.clips.len()));
        }
        Step::Saved(..) => {}
        Step::Done(Ok(summary)) => {
            app_log::note(format!("Clips done: {}", summary.describe()));
            for missed in summary.missed.iter().take(20) {
                app_log::note(format!("Thumbnail not saved: {}", missed.why));
            }
        }
        Step::Done(Err(problem)) => app_log::note(format!("Clips ended: {problem}")),
    }
}

/// Lists the clips and saves their thumbnails in the background.
pub fn start(login: String, root: PathBuf, repaint: impl Fn() + Send + 'static) -> Run {
    let (sender, steps) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    thread::spawn(move || {
        let tell = |step| {
            write_down(&step);
            let _ = sender.send(step);
            repaint();
        };
        let result = fetch(&login, &root, &stop, &tell);
        tell(Step::Done(result));
    });
    Run { steps, cancel }
}

fn fetch(
    login: &str,
    root: &Path,
    cancel: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<Summary, String> {
    let client = client()?;
    let listing = collect(cancel, |after| ask(&client, login, after))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(STOPPED.into());
    }
    let clips = listing.clips.clone();
    tell(Step::Listed(listing));
    save(&folder(root, login), &clips, cancel, tell, |url| {
        media::download(&client, url)
    })
}

/// Writes down the details first, so they are kept even when a thumbnail fails.
fn save(
    folder: &Path,
    clips: &[Clip],
    cancel: &AtomicBool,
    tell: &dyn Fn(Step),
    download: impl Fn(Url) -> Result<Loaded, String>,
) -> Result<Summary, String> {
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let records = merge(read_list(folder, CLIPS), clips, &clock::now());
    write_list(folder, CLIPS, &records)?;
    let mut entries: Vec<Entry> = read_list(folder, MANIFEST);
    let mut summary = Summary {
        folder: folder.to_owned(),
        ..Summary::default()
    };
    tell(Step::Saved(0, clips.len()));
    for (index, clip) in clips.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(STOPPED.into());
        }
        let url = clip.thumbnail_url.as_deref();
        let result = match url.and_then(|url| Url::parse(url).ok()) {
            None => Err("Twitch has no thumbnail for it".into()),
            Some(url) if is_saved(folder, &entries, clip, url.as_str()) => Ok(false),
            Some(url) => download(url).and_then(|loaded| {
                // A new run may work in this folder by now.
                if cancel.load(Ordering::Relaxed) {
                    return Err(STOPPED.into());
                }
                store(folder, &mut entries, clip, &loaded)
            }),
        };
        match result {
            Ok(true) => summary.new += 1,
            Ok(false) => summary.already += 1,
            Err(why) => summary.missed.push(Missed {
                title: clip.title.clone(),
                link: clip.url.clone(),
                why,
            }),
        }
        tell(Step::Saved(index + 1, clips.len()));
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use image::ImageFormat;

    use super::*;

    const ANSWER: &str = r#"{"data":{"user":{"clips":{"edges":[
        {"node":{"slug":"FixtureOne-a_B1","title":" First clip ","viewCount":4754869,
            "createdAt":"2023-07-12T01:07:36Z","durationSeconds":59,
            "thumbnailURL":"https://static-cdn.jtvnw.net/one-1920x1080.jpg"}},
        {"node":{"slug":"FixtureTwo","title":"Second","viewCount":2,
            "createdAt":"2019-10-14T20:51:08Z","durationSeconds":60,"thumbnailURL":null}},
        {"node":{"slug":"FixtureOne-a_B1","title":"Again","viewCount":1,
            "createdAt":"","durationSeconds":1,"thumbnailURL":""}},
        {"node":null}
        ],"pageInfo":{"hasNextPage":true}}}}}"#;

    fn listed() -> Vec<Clip> {
        parse(ANSWER.as_bytes()).unwrap().listing.clips
    }

    fn loaded(url: Url, seed: u32, format: ImageFormat) -> Loaded {
        let bytes = picture::drawing(seed, 100, format);
        Loaded {
            url,
            ending: media::ending(&bytes).unwrap(),
            bytes,
        }
    }

    /// Saves with made-up pictures. Returns how many were loaded, too.
    fn run(folder: &Path, clips: &[Clip], seed: u32) -> (Summary, usize) {
        let count = Cell::new(0);
        let summary = save(folder, clips, &AtomicBool::new(false), &|_| {}, |url| {
            count.set(count.get() + 1);
            Ok(loaded(url, seed, ImageFormat::Jpeg))
        });
        (summary.unwrap(), count.get())
    }

    #[test]
    fn clips_are_read_once_each() {
        let listing = parse(ANSWER.as_bytes()).unwrap().listing;
        assert!(listing.more);
        assert_eq!(listing.clips.len(), 2);
        let first = &listing.clips[0];
        assert_eq!(
            first,
            &Clip {
                slug: "FixtureOne-a_B1".into(),
                title: "First clip".into(),
                views: 4_754_869,
                created: "2023-07-12T01:07:36Z".into(),
                seconds: 59,
                thumbnail_url: Some("https://static-cdn.jtvnw.net/one-1920x1080.jpg".into()),
                url: "https://clips.twitch.tv/FixtureOne-a_B1".into(),
            }
        );
        assert_eq!(
            (first.day(), first.length().as_str()),
            ("2023-07-12", "0:59")
        );
        assert_eq!(listing.clips[1].thumbnail_url, None);
        assert_eq!(listing.clips[1].length(), "1:00");
    }

    /// A page of clips with these numbers, as Twitch sends it.
    fn page(numbers: std::ops::Range<usize>, more: bool) -> Result<Page, String> {
        let cursor = numbers.end.to_string();
        let edges: Vec<_> = numbers
            .map(|number| json!({"cursor": cursor, "node": {"slug": format!("Clip{number}")}}))
            .collect();
        let clips = json!({"edges": edges, "pageInfo": {"hasNextPage": more}});
        parse(
            json!({"data": {"user": {"clips": clips}}})
                .to_string()
                .as_bytes(),
        )
    }

    /// Asks a made-up Twitch. Returns the listing and after which clips it was asked.
    fn paged(answer: impl Fn(usize) -> Result<Page, String>) -> (Listing, Vec<usize>) {
        let mut asked = Vec::new();
        let listing = collect(&AtomicBool::new(false), |after| {
            let start = after.map_or(0, |after| after.parse().unwrap());
            asked.push(start);
            answer(start)
        });
        (listing.unwrap(), asked)
    }

    #[test]
    fn pages_are_read_up_to_the_limit() {
        let (listing, asked) = paged(|start| page(start..start + PAGE, true));
        assert_eq!(asked, [0, 100, 200, 300, 400]);
        assert_eq!((listing.clips.len(), listing.more), (MOST, true));
        assert_eq!(listing.clips[MOST - 1].slug, "Clip499");

        // Twitch has no more after the second page.
        let (listing, asked) = paged(|start| page(start..start + 60, start == 0));
        assert_eq!(
            (listing.clips.len(), listing.more, asked.len()),
            (120, false, 2)
        );
        let (listing, _) = paged(|start| page(start..60, true));
        assert_eq!((listing.clips.len(), listing.more), (60, false));
        // Pages that overlap fill up to the limit too, and the same page again ends it.
        let (listing, _) = paged(|start| page(start.saturating_sub(30)..start + 70, true));
        assert_eq!((listing.clips.len(), listing.more), (MOST, true));
        let (listing, asked) = paged(|_| page(0..PAGE, true));
        assert_eq!((listing.clips.len(), asked.len()), (PAGE, 2));
    }

    #[test]
    fn a_refused_page_keeps_the_clips_before_it() {
        let refused = r#"{"errors":[{"message":"failed integrity check"}],
            "data":{"user":{"clips":null}}}"#;
        let (listing, _) = paged(|start| match start {
            0 => page(0..PAGE, true),
            _ => parse(refused.as_bytes()),
        });
        assert_eq!((listing.clips.len(), listing.more), (PAGE, true));
        let first = collect(&AtomicBool::new(false), |_| parse(refused.as_bytes()));
        assert!(first.unwrap_err().contains("failed integrity check"));

        let stopped = collect(&AtomicBool::new(true), |_| page(0..PAGE, true));
        assert_eq!(stopped, Err(STOPPED.into()));
    }

    #[test]
    fn answers_without_clips_say_why() {
        for (answer, expected) in [
            ("<html>Not JSON</html>", UNREADABLE),
            ("{}", UNREADABLE),
            (r#"{"data":{"user":{"clips":null}}}"#, UNREADABLE),
            (
                r#"{"data":{"user":{"clips":{"edges":[{"node":null}]}}}}"#,
                UNREADABLE,
            ),
            (r#"{"data":{"user":null}}"#, "no such channel"),
            (
                r#"{"data":{"user":{"clips":{"edges":[]}}}}"#,
                "No clips found",
            ),
            (
                r#"{"errors":[{"message":"Unknown argument \"orderBy\"."}]}"#,
                "turned the question down (Unknown argument",
            ),
            // A channel only counts as missing when nothing went wrong.
            (
                r#"{"errors":[{"message":"service timeout"}],"data":{"user":null}}"#,
                "service timeout",
            ),
        ] {
            let problem = parse(answer.as_bytes()).unwrap_err();
            assert!(problem.contains(expected), "{answer}: {problem}");
        }
    }

    #[test]
    fn the_question_and_the_addresses_are_built_safely() {
        let question: Value =
            serde_json::from_str(&question(r#"a") { id } #"#, Some("MTAw"))).unwrap();
        assert_eq!(question["query"], QUESTION);
        assert_eq!(question["variables"]["login"], r#"a") { id } #"#);
        assert_eq!(question["variables"]["first"], PAGE);
        assert_eq!(question["variables"]["after"], "MTAw");
        assert_eq!(
            clip_url("Fixture-a_B1"),
            "https://clips.twitch.tv/Fixture-a_B1"
        );
        assert_eq!(
            clip_url("../a?b#c"),
            "https://clips.twitch.tv/..%2Fa%3Fb%23c"
        );
    }

    #[test]
    fn files_stay_inside_their_folder() {
        let root = Path::new("pictures");
        let channel = root.join("twitch").join("fixture").join("clips");
        assert_eq!(folder(root, "Fixture"), channel);

        let root = tempfile::tempdir().unwrap();
        let mut clip = listed().remove(0);
        clip.slug = r"..\..\up".into();
        assert_eq!(run(root.path(), &[clip], 1).0.new, 1);
        let entry = &read_list::<Entry>(root.path(), MANIFEST)[0];
        assert!(entry.file.starts_with('_') && !entry.file.contains(['/', '\\']));
        assert!(root.path().join(&entry.file).is_file());
    }

    #[test]
    fn the_manifest_and_the_details_are_read_back() {
        let root = tempfile::tempdir().unwrap();
        let clips = listed();
        let (summary, _) = run(root.path(), &clips, 1);
        assert_eq!(
            summary.describe(),
            "Saved 1 thumbnail, 0 already had, 1 missed."
        );
        assert_eq!(summary.missed[0].link, clips[1].url);
        assert_eq!(summary.missed[0].why, "Twitch has no thumbnail for it");

        let bytes = std::fs::read(root.path().join("FixtureOne-a_B1.jpg")).unwrap();
        let entries: Vec<Entry> = read_list(root.path(), MANIFEST);
        assert_eq!(
            entries,
            [Entry {
                slug: clips[0].slug.clone(),
                clip_url: clips[0].url.clone(),
                image_url: clips[0].thumbnail_url.clone().unwrap(),
                fetched_at: entries[0].fetched_at.clone(),
                file: "FixtureOne-a_B1.jpg".into(),
                sha256: format!("{:x}", Sha256::digest(&bytes)),
                look: picture::look(&bytes).unwrap(),
            }]
        );
        assert!(entries[0].fetched_at.ends_with('Z'));
        let records: Vec<Record> = read_list(root.path(), CLIPS);
        let kept: Vec<_> = records.into_iter().map(|record| record.clip).collect();
        assert_eq!(kept, clips);
    }

    #[test]
    fn saved_thumbnails_are_not_loaded_again() {
        let root = tempfile::tempdir().unwrap();
        let mut clips = listed();
        clips.truncate(1);
        assert_eq!(run(root.path(), &clips, 1).1, 1);
        clips[0].views += 1;
        let (summary, loads) = run(root.path(), &clips, 1);
        assert_eq!((summary.new, summary.already, loads), (0, 1, 0));
        // The details are still brought up to date.
        let records: Vec<Record> = read_list(root.path(), CLIPS);
        assert_eq!(records[0].clip.views, clips[0].views);
    }

    #[test]
    fn damaged_and_changed_thumbnails_are_loaded_again() {
        let root = tempfile::tempdir().unwrap();
        let mut clips = listed();
        clips.truncate(1);
        run(root.path(), &clips, 1);
        std::fs::write(root.path().join("FixtureOne-a_B1.jpg"), "damaged").unwrap();
        let (summary, loads) = run(root.path(), &clips, 1);
        assert_eq!((summary.new, loads), (1, 1));

        // The same picture at a new address, then another picture.
        clips[0].thumbnail_url = Some("https://static-cdn.jtvnw.net/two.jpg".into());
        let (summary, loads) = run(root.path(), &clips, 1);
        assert_eq!((summary.already, loads), (1, 1));
        clips[0].thumbnail_url = Some("https://static-cdn.jtvnw.net/three.jpg".into());
        let (summary, loads) = run(root.path(), &clips, 2);
        assert_eq!((summary.new, loads), (1, 1));
        assert_eq!(read_list::<Entry>(root.path(), MANIFEST).len(), 1);
    }

    #[test]
    fn a_thumbnail_with_another_ending_replaces_the_old_file() {
        let root = tempfile::tempdir().unwrap();
        let clip = &listed()[0];
        let url = Url::parse("https://static-cdn.jtvnw.net/one.jpg").unwrap();
        let mut entries = Vec::new();
        for format in [ImageFormat::Jpeg, ImageFormat::Png] {
            let picture = loaded(url.clone(), 1, format);
            assert!(store(root.path(), &mut entries, clip, &picture).unwrap());
        }
        assert_eq!(entries.len(), 1);
        assert!(root.path().join("FixtureOne-a_B1.png").is_file());
        assert!(!root.path().join("FixtureOne-a_B1.jpg").exists());
    }

    #[test]
    fn clips_that_are_no_longer_listed_stay_in_the_details() {
        let clips = listed();
        let old = merge(Vec::new(), &clips, "2026-01-01T00:00:00Z");
        let new = merge(old, &clips[1..], "2026-02-01T00:00:00Z");
        let times: Vec<_> = new
            .iter()
            .map(|record| (record.clip.slug.as_str(), record.fetched_at.as_str()))
            .collect();
        assert_eq!(
            times,
            [
                ("FixtureTwo", "2026-02-01T00:00:00Z"),
                ("FixtureOne-a_B1", "2026-01-01T00:00:00Z")
            ]
        );
    }

    #[test]
    fn a_stopped_run_keeps_the_details_and_loads_nothing_more() {
        let root = tempfile::tempdir().unwrap();
        let stopped = AtomicBool::new(true);
        let result = save(root.path(), &listed(), &stopped, &|_| {}, |_| {
            panic!("nothing may be loaded")
        });
        assert_eq!(result, Err(STOPPED.into()));
        assert_eq!(read_list::<Record>(root.path(), CLIPS).len(), 2);
    }

    #[test]
    fn only_twitch_has_clips() {
        assert!(has_clips("Twitch") && has_clips("twitch"));
        assert!(!has_clips("Kick") && !has_clips(""));
    }
}
