//! Saves the photos in the story highlights of an Instagram profile.
//!
//! It works like saving posts: the user signs in to the site in a browser window, and
//! Vidocq opens one highlight after another like a visitor. Highlights of private
//! accounts are only saved when the site shows them to the user. Videos are listed, but not
//! saved.
//!
//! `watch` is the one-shot check that also archives stories and videos.

pub mod watch;

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use regex::Regex;
use reqwest::Url;
use scraper::{Html, Selector};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    clock, dialogs,
    location_trail::Place,
    media,
    photos::{self, Highlights, Missed, Step, Summary, Unread},
    picture,
    posts::{self, Site, text},
    web::Window,
};

/// The most highlights that are opened in one run.
const MOST: usize = 50;
/// The most photos and videos that are clicked through in one highlight. Instagram itself
/// allows 100.
const MOST_ITEMS: usize = 200;
const LARGEST: usize = 60 * 1024 * 1024;
/// Going slower than a person keeps the load on the site low.
const PAUSE: Duration = Duration::from_millis(2_000);
const PHOTO_PAUSE: Duration = Duration::from_millis(400);
/// How long to wait for the first highlight, or for the data of an opened one.
/// The made-up site in the tests answers at once.
const OPENING: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 8 });
/// The list of highlights counts as finished when nothing new shows up for this long.
const QUIET: Duration = Duration::from_secs(3);
/// How long the next photo may take to show up before "next" is pressed again.
const TURNING: Duration = Duration::from_millis(2_500);
/// After pressing "next" this often without anything new, the highlight is over.
const MOST_PRESSES: usize = 3;

const INSTAGRAM: &str = "https://www.instagram.com";
const STOPPED: &str = "You stopped it";
const TOO_FAST: &str = "The site says you are too fast. Try again tomorrow";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Highlight {
    id: String,
    /// What the owner called it. Can be empty.
    title: String,
}

/// One photo or video of a highlight.
#[derive(Clone, Debug, PartialEq)]
struct Item {
    /// The site's number for it. Empty when it was only seen by clicking through.
    id: String,
    /// The day it was put online, if that is known.
    date: Option<String>,
    video: bool,
    /// Where the photo or video is. A video that was only clicked through has none.
    url: Option<String>,
    /// The location sticker. Only known from the data of the page.
    place: Option<Place>,
}

/// The number in "highlight:17900000000000000" or in the address of a highlight.
fn id(text: &str) -> Option<&str> {
    let text = text.strip_prefix("highlight:").unwrap_or(text);
    (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())).then_some(text)
}

/// Adds highlights that are not in the list yet. A known one may get its missing title.
fn merge(list: &mut Vec<Highlight>, new: impl IntoIterator<Item = Highlight>) {
    for highlight in new {
        match list.iter_mut().find(|known| known.id == highlight.id) {
            Some(known) if known.title.is_empty() => known.title = highlight.title,
            Some(_) => {}
            None => list.push(highlight),
        }
    }
}

/// The highlights that a profile page links to.
fn linked(html: &str) -> Vec<Highlight> {
    let links = Selector::parse(r#"a[href*="/stories/highlights/"]"#).unwrap();
    let mut found = Vec::new();
    for link in Html::parse_fragment(html).select(&links) {
        let address = link.value().attr("href").unwrap_or_default();
        let rest = address.split("/stories/highlights/").nth(1);
        let Some(id) = rest.and_then(|rest| id(rest.split(['/', '?', '#']).next()?)) else {
            continue;
        };
        let label = |name| link.value().attr(name).map(str::to_owned);
        let title = [
            label("aria-label"),
            label("title"),
            Some(link.text().collect::<Vec<_>>().join(" ")),
        ]
        .into_iter()
        .flatten()
        .find(|title| !title.trim().is_empty())
        .unwrap_or_default();
        let title = title.trim();
        // Written for people who can't see the page: "View Summer highlight".
        let title = title
            .strip_prefix("View ")
            .and_then(|title| title.strip_suffix(" highlight"))
            .unwrap_or(title);
        let highlight = Highlight {
            id: id.to_owned(),
            title: title.to_owned(),
        };
        merge(&mut found, [highlight]);
    }
    found
}

/// The highlights in the data of a profile page, in the newer or the older format.
fn listed(profile: &str, value: &Value, found: &mut Vec<Highlight>) {
    let marked = text(value, "id").starts_with("highlight:")
        || text(value, "__typename") == "GraphHighlightReel";
    if marked && let Some(id) = id(text(value, "id")) {
        let owner = [&value["user"], &value["owner"]]
            .into_iter()
            .map(|owner| text(owner, "username"))
            .find(|name| !name.is_empty());
        if owner.is_none_or(|name| name.eq_ignore_ascii_case(profile)) {
            let highlight = Highlight {
                id: id.to_owned(),
                title: text(value, "title").trim().to_owned(),
            };
            merge(found, [highlight]);
        }
        return;
    }
    for inner in inside(value) {
        listed(profile, inner, found);
    }
}

/// The values in a list or in the fields of an object.
pub(crate) fn inside(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(fields) => fields.values().collect(),
        _ => Vec::new(),
    }
}

/// The photos and videos of this highlight, if the data has them. The same data can hold
/// other highlights too.
fn items(wanted: &str, value: &Value) -> Option<Vec<Item>> {
    if id(text(value, "id")) == Some(wanted)
        && let Some(items) = value["items"].as_array().filter(|items| !items.is_empty())
    {
        return Some(items.iter().map(item).collect());
    }
    inside(value)
        .into_iter()
        .filter_map(|inner| items(wanted, inner))
        .max_by_key(Vec::len)
}

fn item(value: &Value) -> Item {
    let video = value["is_video"] == true
        || value["media_type"] == 2
        || !text(value, "video_url").is_empty()
        || value["video_versions"]
            .as_array()
            .is_some_and(|versions| !versions.is_empty());
    let time = [&value["taken_at"], &value["taken_at_timestamp"]]
        .into_iter()
        .map(posts::number)
        .find(|time| *time > 0);
    // Without an address of its own, a video would get the one of its cover picture.
    let playable = !text(value, "video_url").is_empty()
        || value["video_versions"]
            .as_array()
            .is_some_and(|versions| !versions.is_empty());
    let url = (!video || playable).then(|| posts::instagram_file(value).into_iter().next());
    Item {
        id: text(value, "id")
            .split('_')
            .next()
            .unwrap_or_default()
            .into(),
        date: time.map(clock::date),
        video,
        url: url.flatten(),
        place: Place::read(value),
    }
}

/// Whether this is a picture that somebody put on Instagram. The site keeps profile
/// pictures in folders whose name ends in "-19".
fn is_story_picture(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    // The made-up site in the tests is on this computer.
    let made_up = cfg!(test) && host == "127.0.0.1";
    let kept = url.scheme() == "https"
        && (host.ends_with(".cdninstagram.com") || host.ends_with(".fbcdn.net"));
    (kept || made_up) && !url.path().contains("-19/")
}

/// The name of the file. It is the same for every size of one picture.
fn file_key(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    path.rsplit('/').next().unwrap_or_default()
}

/// The addresses of the pictures in a part of the story page, each picture once.
fn pictures(html: &str) -> Vec<String> {
    let parts = Selector::parse(r#"img, [style*="background-image"]"#).unwrap();
    let background = Regex::new(r#"background-image:\s*url\(\s*["']?([^"')]+)"#).unwrap();
    let mut found: Vec<String> = Vec::new();
    for part in Html::parse_fragment(html).select(&parts) {
        let attribute = |name| part.value().attr(name).unwrap_or_default();
        // "https://…/a.jpg 1080w, https://…/b.jpg 640w"
        let widest = attribute("srcset")
            .split(", ")
            .filter_map(|version| version.trim().rsplit_once(' '))
            .filter_map(|(url, width)| {
                let width: u32 = width.trim_end_matches('w').parse().ok()?;
                Some((width, url))
            })
            .max_by_key(|(width, _)| *width)
            .map(|(_, url)| url);
        let behind = background
            .captures(attribute("style"))
            .and_then(|found| found.get(1))
            .map(|url| url.as_str());
        let url = [widest, Some(attribute("src")), behind]
            .into_iter()
            .flatten()
            .find(|url| is_story_picture(url));
        if let Some(url) = url
            && !found.iter().any(|known| file_key(known) == file_key(url))
        {
            found.push(url.to_owned());
        }
    }
    found
}

/// A folder name for every highlight. Titles without a usable letter, and names that
/// Windows keeps for itself, become "highlight-" and the number. When two highlights have
/// the same title, both get their number, so the names don't depend on their order.
fn folder_names(highlights: &[Highlight]) -> Vec<String> {
    let names: Vec<_> = highlights
        .iter()
        .map(|highlight| {
            let name = dialogs::folder_name(&highlight.title);
            if name.is_empty() || media::safe_name(&name) != name {
                format!("highlight-{}", highlight.id)
            } else {
                name
            }
        })
        .collect();
    let mut taken: HashMap<String, usize> = HashMap::new();
    for name in &names {
        *taken.entry(name.to_lowercase()).or_default() += 1;
    }
    names
        .into_iter()
        .zip(highlights)
        .map(|(name, highlight)| {
            if taken[&name.to_lowercase()] > 1 {
                format!("{name} - {}", highlight.id)
            } else {
                name
            }
        })
        .collect()
}

/// The SHA-256 and look fingerprints of a photo. Blank photos have no look.
struct Print {
    sha256: String,
    look: Option<String>,
}

impl Print {
    fn of(bytes: &[u8]) -> Self {
        Self {
            sha256: format!("{:x}", Sha256::digest(bytes)),
            look: picture::look(bytes),
        }
    }

    /// The site can pack the same photo anew, so the same look is enough. Photos that only
    /// look similar are kept: people often post several of one moment.
    fn same(&self, other: &Self) -> bool {
        self.sha256 == other.sha256 || self.look.is_some() && self.look == other.look
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Added {
    New,
    /// Saved by an earlier run.
    Old,
    /// The highlight shows it more than once.
    Twice,
}

/// The photos of one highlight.
struct Album {
    folder: PathBuf,
    known: Vec<Print>,
    /// How many of the known ones an earlier run saved. They come first.
    old: usize,
    /// The known ones that showed up in this run.
    met: HashSet<usize>,
    /// The number of the next photo.
    next: usize,
}

impl Album {
    fn open(folder: PathBuf) -> Self {
        let mut album = Self {
            folder,
            known: Vec::new(),
            old: 0,
            met: HashSet::new(),
            next: 1,
        };
        for entry in std::fs::read_dir(&album.folder)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let number = path
                .file_stem()
                .and_then(|stem| stem.to_str()?.parse::<usize>().ok());
            if let Some(number) = number
                && let Ok(bytes) = std::fs::read(&path)
            {
                album.next = album.next.max(number.saturating_add(1));
                album.known.push(Print::of(&bytes));
            }
        }
        album.old = album.known.len();
        album
    }

    /// Keeps the photo unless the same one is already there.
    fn add(&mut self, bytes: &[u8], ending: &str) -> Result<Added, String> {
        let print = Print::of(bytes);
        if let Some(place) = self.known.iter().position(|known| known.same(&print)) {
            return Ok(if place < self.old && self.met.insert(place) {
                Added::Old
            } else {
                Added::Twice
            });
        }
        std::fs::create_dir_all(&self.folder)
            .map_err(|error| format!("The folder could not be made ({error})"))?;
        let name = format!("{:02}.{ending}", self.next);
        media::write(&self.folder, &name, bytes)?;
        self.known.push(print);
        self.next += 1;
        Ok(Added::New)
    }
}

/// Only the links to highlights, because the whole page is big.
const LINKS: &str = r#"[...document.querySelectorAll('a[href*="/stories/highlights/"]')]
    .map(link => link.outerHTML).join("")"#;

/// What the viewer shows in the middle of the window. Previews of other highlights are at
/// its sides. Instagram first asks whether to go on under the user's name.
const SHOWN: &str = r#"(() => {
    const start = [...document.querySelectorAll('button, [role="button"]')]
        .find(button => /^view story$/i.test(button.innerText.trim()));
    if (start) start.click();
    const [x, y] = [innerWidth / 2, innerHeight / 2];
    const shown = list => start ? [] : [...document.querySelectorAll(list)].filter(part => {
        const box = part.getBoundingClientRect();
        return box.left < x && box.right > x && box.top < y && box.bottom > y
            && box.height > innerHeight / 3;
    });
    const video = shown("video")[0];
    return {
        path: location.pathname,
        video: video ? video.currentSrc || video.src || "video" : "",
        html: shown('img, [style*="background-image"]')
            .map(part => part.cloneNode(false).outerHTML).join(""),
    };
})()"#;

/// The arrow key does the same as the button, whose name depends on the language.
const NEXT: &str = r#"(() => {
    const next = document.querySelector('button[aria-label="Next"]')
        || document.querySelector('svg[aria-label="Next"]')?.closest('button, [role="button"]');
    if (next) next.click();
    else (document.activeElement || document.body).dispatchEvent(new KeyboardEvent("keydown",
        { key: "ArrowRight", code: "ArrowRight", keyCode: 39, which: 39, bubbles: true }));
})()"#;

/// Why something could not be read.
enum Trouble {
    /// Only this highlight. The others may still work.
    This(String),
    /// The site or the window doesn't go on. What was found until then is saved.
    Rest(String),
    /// The run failed. Photos that are in the folder stay there.
    All(String),
    /// The user stopped it. What was saved until then stays.
    Stop,
}

/// Problems of the window itself come as plain text.
impl From<String> for Trouble {
    fn from(why: String) -> Self {
        Self::Rest(why)
    }
}

impl Trouble {
    fn why(self) -> String {
        match self {
            Self::This(why) | Self::Rest(why) | Self::All(why) => why,
            Self::Stop => STOPPED.into(),
        }
    }
}

/// What reading highlights needs all the time.
struct Reader<'a> {
    window: &'a mut Window,
    /// The start of every address.
    base: &'a str,
    profile: &'a str,
    /// The site refused to load something.
    refused: bool,
    /// The site says that the profile is private. The user may see it all the same.
    private: bool,
    cancel: &'a AtomicBool,
    enough: &'a AtomicBool,
    tell: &'a dyn Fn(Step),
}

impl Reader<'_> {
    fn link(&self, id: &str) -> String {
        format!("{}/stories/highlights/{id}/", self.base)
    }

    fn enough(&self) -> bool {
        self.enough.load(Ordering::Relaxed)
    }

    fn check_stop(&self) -> Result<(), Trouble> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Trouble::Stop);
        }
        Ok(())
    }

    fn wait(&self, time: Duration) -> Result<(), Trouble> {
        self.check_stop()?;
        thread::sleep(time);
        self.check_stop()
    }

    /// `gone` is what it means when there is no such page.
    fn visit(&mut self, page: &str, gone: &str) -> Result<(), Trouble> {
        self.refused = false;
        self.window.go(page)?;
        let asked = Cell::new(false);
        let tell = self.tell;
        let visit = self.window.settle(self.cancel, &|| {
            asked.set(true);
            tell(Step::NeedsPerson);
        });
        self.check_stop()?;
        let visit = visit.map_err(|why| {
            // Asking the same question again for every highlight would help nobody.
            if asked.get() {
                Trouble::Rest(why)
            } else {
                Trouble::This(why)
            }
        })?;
        match visit.code {
            404 => return Err(Trouble::This(gone.into())),
            429 => return Err(Trouble::Rest(TOO_FAST.into())),
            code if code >= 400 => {
                return Err(Trouble::This(format!(
                    "The site answered with error {code}"
                )));
            }
            _ => {}
        }
        let place = self.window.eval("location.pathname")?;
        if place.as_str().is_some_and(|path| path.contains("/login")) {
            return Err(Trouble::Rest(posts::LOGIN_AGAIN.into()));
        }
        Ok(())
    }

    /// The data that came with the page, and what it has loaded since the last time.
    fn answers(&mut self) -> Result<Vec<Value>, Trouble> {
        let built_in = self.window.eval(posts::BUILT_IN)?;
        let scripts = built_in.as_array().into_iter().flatten();
        let mut texts: Vec<_> = scripts
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        for reply in self.window.heard()? {
            self.refused |= reply.code == 429;
            texts.push(reply.text);
        }
        self.private |= texts
            .iter()
            .any(|text| posts::is_private(Site::Instagram, self.profile, text));
        Ok(texts.iter().flat_map(|text| posts::values(text)).collect())
    }

    /// Every highlight on the profile page.
    fn find(&mut self) -> Result<Vec<Highlight>, Trouble> {
        let page = format!("{}/{}/", self.base, self.profile);
        self.visit(&page, "There is no such profile. Check the spelling")?;
        // The data has the exact titles, so it comes before the links.
        let (mut data, mut links) = (Vec::new(), Vec::new());
        let (mut before, mut last_new) = (0, Instant::now());
        while last_new.elapsed() < if before > 0 { QUIET } else { OPENING } {
            for answer in self.answers()? {
                listed(self.profile, &answer, &mut data);
            }
            let html = self.window.eval(LINKS)?;
            merge(&mut links, linked(html.as_str().unwrap_or_default()));
            if data.len() + links.len() > before {
                before = data.len() + links.len();
                last_new = Instant::now();
            }
            self.wait(Duration::from_millis(500))?;
        }
        merge(&mut data, links);
        if data.is_empty() && self.refused {
            return Err(Trouble::Rest(TOO_FAST.into()));
        }
        if data.is_empty() && self.private {
            return Err(Trouble::All(posts::HIDDEN.into()));
        }
        Ok(data)
    }

    /// The photos and videos of one highlight, from the data of its page. Where that has
    /// none, Vidocq clicks through the highlight.
    fn read(&mut self, id: &str) -> Result<Vec<Item>, Trouble> {
        let page = self.link(id);
        self.play(&page, id, &|answer| items(id, answer))
    }

    /// What plays on this page. `part` is in its address for as long as it plays.
    fn play(
        &mut self,
        page: &str,
        part: &str,
        items: &dyn Fn(&Value) -> Option<Vec<Item>>,
    ) -> Result<Vec<Item>, Trouble> {
        const GONE: &str = "The site doesn't have it any more";
        self.visit(page, GONE)?;
        let end = Instant::now() + OPENING;
        while Instant::now() < end && !self.enough() {
            let answers = self.answers()?;
            let found = answers.iter().filter_map(items);
            if let Some(items) = found.max_by_key(Vec::len) {
                return Ok(items);
            }
            if self.refused {
                return Err(Trouble::Rest(TOO_FAST.into()));
            }
            // Some of the data only comes once the highlight is playing.
            self.window.eval(SHOWN)?;
            self.wait(Duration::from_millis(500))?;
        }
        // It plays by itself, so start again at its first photo.
        self.visit(page, GONE)?;
        let items = self.click_through(part)?;
        if items.is_empty() {
            return Err(Trouble::This("The site didn't show what is in it".into()));
        }
        Ok(items)
    }

    fn click_through(&mut self, part: &str) -> Result<Vec<Item>, Trouble> {
        let (mut items, mut seen) = (Vec::new(), HashSet::new());
        let (mut presses, mut pressed) = (0, Instant::now());
        while items.len() < MOST_ITEMS && presses <= MOST_PRESSES && !self.enough() {
            let state = self.window.eval(SHOWN)?;
            // After its end comes the next highlight, or the profile.
            if state["path"]
                .as_str()
                .is_some_and(|path| !path.contains(part))
            {
                break;
            }
            let mut new = false;
            let video = text(&state, "video");
            if video.is_empty() {
                for url in pictures(text(&state, "html")) {
                    if seen.insert(file_key(&url).to_owned()) {
                        new = true;
                        items.push(Item {
                            id: String::new(),
                            date: None,
                            video: false,
                            url: Some(url),
                            place: None,
                        });
                    }
                }
            } else if seen.insert(video.to_owned()) {
                new = true;
                items.push(Item {
                    id: String::new(),
                    date: None,
                    video: true,
                    url: None,
                    place: None,
                });
            }
            if new {
                presses = 0;
            }
            // Pressing again while a photo still loads would skip it.
            if new || pressed.elapsed() > TURNING {
                self.window.eval(NEXT)?;
                presses += 1;
                pressed = Instant::now();
            }
            self.wait(Duration::from_millis(300))?;
        }
        Ok(items)
    }

    /// Loads one photo, with a second chance after a pause.
    fn load(&mut self, url: &str) -> Result<Result<(Vec<u8>, &'static str), String>, Trouble> {
        let mut load = || {
            let bytes = self.window.load(url, LARGEST)?;
            let ending =
                media::ending(&bytes).ok_or("The site sent something that isn't a photo")?;
            Ok((bytes, ending))
        };
        let first: Result<_, String> = load();
        if first.is_ok() {
            return Ok(first);
        }
        thread::sleep(PHOTO_PAUSE);
        let second = load();
        self.check_stop()?;
        Ok(second)
    }

    /// Saves the photos of all highlights. After Stop, the result tells what was saved.
    fn save(&mut self, folder: &Path) -> Result<Summary, Trouble> {
        let mut highlights = self.find()?;
        let mut summary = Summary {
            folder: folder.to_owned(),
            ..Summary::default()
        };
        if highlights.len() > MOST {
            summary.unseen = Some(format!("It opens at most {MOST} highlights in one run"));
        }
        let names = folder_names(&highlights);
        highlights.truncate(MOST);
        let mut done = Highlights::default();
        let result = self.save_all(folder, &highlights, &names, &mut summary, &mut done);
        // Whatever ended the run, what was saved gets listed.
        let listed = photos::write_highlight_index(
            &posts::title(Site::Instagram, self.profile, false),
            &format!("{}/{}/", self.base, self.profile),
            folder,
            &summary,
        );
        match result {
            Err(Trouble::Stop) => summary.stopped = true,
            result => result?,
        }
        listed.map_err(Trouble::All)?;
        summary.highlights = Some(done);
        Ok(summary)
    }

    fn save_all(
        &mut self,
        folder: &Path,
        highlights: &[Highlight],
        names: &[String],
        summary: &mut Summary,
        done: &mut Highlights,
    ) -> Result<(), Trouble> {
        let all = highlights.len();
        for (index, highlight) in highlights.iter().enumerate() {
            if self.enough() {
                summary.stopped = true;
                break;
            }
            let tell = self.tell;
            let step = |photo| {
                tell(Step::Highlight {
                    number: index + 1,
                    all,
                    photo,
                });
            };
            step(0);
            let unread = |highlight: &Highlight, link: String, why: &str| Unread {
                title: match highlight.title.as_str() {
                    "" => "Highlight without a title".into(),
                    title => title.to_owned(),
                },
                link,
                why: why.to_owned(),
            };
            let items = match self.read(&highlight.id) {
                Ok(items) => items,
                Err(Trouble::This(why)) => {
                    let link = self.link(&highlight.id);
                    done.unread.push(unread(highlight, link, &why));
                    self.wait(PAUSE)?;
                    continue;
                }
                Err(Trouble::Rest(why)) => {
                    self.check_stop()?;
                    for highlight in &highlights[index..] {
                        let link = self.link(&highlight.id);
                        done.unread.push(unread(highlight, link, &why));
                    }
                    break;
                }
                Err(all) => return Err(all),
            };
            done.read += 1;
            let mut album = Album::open(folder.join(&names[index]));
            let mut photo = 0;
            for (position, item) in items.iter().enumerate() {
                if self.enough() {
                    summary.stopped = true;
                    break;
                }
                // Items have no page of their own. The end says which one it is.
                let link = format!("{}#{}", self.link(&highlight.id), position + 1);
                if item.video {
                    summary.videos.push(link);
                    continue;
                }
                photo += 1;
                step(photo);
                let loaded = match &item.url {
                    Some(url) => self.load(url)?,
                    None => Err("The site didn't say where the photo is".into()),
                };
                // A new run may work in this folder by now.
                self.check_stop()?;
                match loaded {
                    Ok((bytes, ending)) => {
                        match album.add(&bytes, ending).map_err(Trouble::All)? {
                            Added::New => summary.new += 1,
                            Added::Old => summary.already += 1,
                            Added::Twice => {}
                        }
                    }
                    Err(why) => summary.missed.push(Missed {
                        date: item.date.clone(),
                        link,
                        why,
                    }),
                }
                self.wait(PHOTO_PAUSE)?;
            }
            self.wait(PAUSE)?;
        }
        Ok(())
    }
}

pub fn save(
    profile: &str,
    folder: &Path,
    logins: &Path,
    cancel: &AtomicBool,
    enough: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<Summary, String> {
    let page = format!("{INSTAGRAM}/{profile}/");
    let mut window = Window::open_kept(logins, &page, cancel)?;
    posts::sign_in(&mut window, Site::Instagram, cancel, tell)?;
    collect(
        &mut window,
        INSTAGRAM,
        profile,
        folder,
        cancel,
        enough,
        tell,
    )
}

fn collect(
    window: &mut Window,
    base: &str,
    profile: &str,
    folder: &Path,
    cancel: &AtomicBool,
    enough: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<Summary, String> {
    tell(Step::Found(0));
    window.listen(Site::Instagram.loads())?;
    let mut reader = Reader {
        window,
        base,
        profile,
        refused: false,
        private: false,
        cancel,
        enough,
        tell,
    };
    reader.save(folder).map_err(Trouble::why)
}

#[cfg(test)]
pub(crate) mod tests {
    use image::ImageFormat;
    use serde_json::json;

    use super::*;

    fn highlight(id: &str, title: &str) -> Highlight {
        Highlight {
            id: id.into(),
            title: title.into(),
        }
    }

    #[test]
    fn highlights_are_read_from_links() {
        let html = r##"<a href="/fixture/"><img></a>
            <a href="/stories/highlights/111/" aria-label="View Summer &amp; sun highlight"></a>
            <a href="https://www.instagram.com/stories/highlights/222/?hl=en" title="Food"></a>
            <a href="/stories/highlights/333/"><div><img></div><span> Dogs </span></a>
            <a href="/stories/highlights/111/">Again</a>
            <a href="/stories/highlights/444/"></a>
            <a href="/stories/highlights/none/" title="Not a number"></a>
            <a href="/stories/fixture/555/" title="A story"></a>"##;
        assert_eq!(
            linked(html),
            [
                highlight("111", "Summer & sun"),
                highlight("222", "Food"),
                highlight("333", "Dogs"),
                highlight("444", ""),
            ]
        );
    }

    #[test]
    fn highlights_are_read_from_the_data_of_the_page() {
        let node = |id: &str, title: &str, user: &str| {
            json!({"node": {"id": id, "title": title, "user": {"username": user},
                "cover_media": {"id": "9"}}})
        };
        let newer = json!({"data": {"highlights": {"edges": [
            node("highlight:111", "Summer", "Fixture"),
            node("highlight:222", "", "fixture"),
            node("highlight:999", "Other", "stranger"),
            node("333", "A post", "fixture")]}}});
        let older = json!({"edge_highlight_reels": {"edges": [
            {"node": {"__typename": "GraphHighlightReel", "id": "222", "title": "Food"}}]}});
        let mut found = Vec::new();
        listed("fixture", &newer, &mut found);
        listed("fixture", &older, &mut found);
        assert_eq!(
            found,
            [highlight("111", "Summer"), highlight("222", "Food")]
        );
    }

    #[test]
    fn photos_and_videos_are_read_from_the_data_of_a_highlight() {
        let picture = |name: &str| {
            json!({"candidates": [
                {"width": 640, "url": format!("https://x/{name}-small")},
                {"width": 1080, "url": format!("https://x/{name}")}]})
        };
        let answer = json!({"data": {"reels": {"edges": [
            {"node": {"id": "highlight:222", "items": [{"display_url": "https://x/other"}]}},
            {"node": {"id": "highlight:111", "title": "Summer", "items": [
                {"id": "1", "taken_at": 1_700_000_000, "media_type": 1, "video_versions": null,
                 "image_versions2": picture("a")},
                {"id": "2", "taken_at": 1_700_000_000, "image_versions2": picture("cover"),
                 "video_versions": [{"width": 720, "url": "https://x/b.mp4"}]},
                {"id": "3", "is_video": false, "display_url": "https://x/c"},
                {"id": "4"}]}}]}}});
        let photo = |id: &str, date: Option<&str>, url: Option<&str>| Item {
            id: id.into(),
            date: date.map(str::to_owned),
            video: false,
            url: url.map(str::to_owned),
            place: None,
        };
        let day = Some("2023-11-14");
        assert_eq!(
            items("111", &answer).unwrap(),
            [
                photo("1", day, Some("https://x/a")),
                Item {
                    video: true,
                    ..photo("2", day, Some("https://x/b.mp4"))
                },
                photo("3", None, Some("https://x/c")),
                photo("4", None, None),
            ]
        );
        assert_eq!(items("333", &answer), None);
        assert_eq!(items("1", &json!({"id": "highlight:1", "items": []})), None);
    }

    #[test]
    fn pictures_are_read_from_a_story_page() {
        let cdn = "https://scontent-abc1-1.cdninstagram.com/v";
        let html = format!(
            r#"<img src="{cdn}/t51.2885-19/me_n.jpg?a=1">
            <img src="{cdn}/t51.2885-15/one_n.jpg?w=640"
                srcset="{cdn}/t51.2885-15/one_n.jpg?w=640&amp;b=2 640w, {cdn}/t51.2885-15/one_n.jpg?w=1080&amp;b=2 1080w">
            <div style="color: red; background-image: url(&quot;{cdn}/t51.2885-15/one_n.jpg?w=20&quot;)"></div>
            <div style='background-image:url(https://scontent.xx.fbcdn.net/v/two_n.jpg)'></div>
            <img src="https://static.cdninstagram.com.example.org/three.jpg">
            <img src="data:image/png;base64,AAAA"><img>
            <div style="background-image: none"></div>"#
        );
        assert_eq!(
            pictures(&html),
            [
                format!("{cdn}/t51.2885-15/one_n.jpg?w=1080&b=2"),
                "https://scontent.xx.fbcdn.net/v/two_n.jpg".to_owned(),
            ]
        );
    }

    #[test]
    fn folder_names_are_safe_and_differ() {
        let names = |titles: &[&str]| {
            let all: Vec<_> = titles
                .iter()
                .enumerate()
                .map(|(index, title)| highlight(&index.to_string(), title))
                .collect();
            folder_names(&all)
        };
        assert_eq!(
            names(&["Summer ☀️ 2024", "a/b: c?", "Été"]),
            ["Summer 2024", "a b c", "Été"]
        );
        assert_eq!(
            names(&["", "❤️", "..", "con", ". .", r"..\..\up"]),
            [
                "highlight-0",
                "highlight-1",
                "highlight-2",
                "highlight-3",
                "highlight-4",
                ".. .. up"
            ]
        );
        assert_eq!(
            names(&["Food", "food ❤️", "Dogs"]),
            ["Food - 0", "food - 1", "Dogs"]
        );
    }

    fn files(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn only_new_photos_are_saved_and_numbers_go_on() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("Summer");
        let open = || Album::open(folder.clone());
        let drawing = |seed, format| picture::drawing(seed, 200, format);

        let mut first = open();
        let add = |album: &mut Album, seed, format, ending| {
            album.add(&drawing(seed, format), ending).unwrap()
        };
        assert_eq!(add(&mut first, 1, ImageFormat::Png, "png"), Added::New);
        assert_eq!(add(&mut first, 1, ImageFormat::Png, "png"), Added::Twice);
        // The same photo in another file format.
        assert_eq!(add(&mut first, 1, ImageFormat::WebP, "webp"), Added::Twice);
        assert_eq!(add(&mut first, 2, ImageFormat::Jpeg, "jpg"), Added::New);
        // They are there at once, so Stop keeps them.
        assert_eq!(files(&folder), ["01.png", "02.jpg"]);

        // A lost photo leaves a gap, and other files don't count.
        std::fs::remove_file(folder.join("01.png")).unwrap();
        std::fs::write(folder.join("notes.txt"), "mine").unwrap();
        let mut second = open();
        assert_eq!(add(&mut second, 2, ImageFormat::Jpeg, "jpg"), Added::Old);
        assert_eq!(add(&mut second, 2, ImageFormat::Jpeg, "jpg"), Added::Twice);
        assert_eq!(add(&mut second, 3, ImageFormat::Png, "png"), Added::New);
        assert_eq!(files(&folder), ["02.jpg", "03.png", "notes.txt"]);
    }

    /// A made-up site on this computer. Highlight 111 has data, 222 can only be clicked
    /// through and 333 is gone.
    pub(super) fn made_up_site() -> String {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let address = base.clone();
        thread::spawn(move || {
            for stream in server.incoming() {
                let (mut stream, base) = (stream.unwrap(), base.clone());
                thread::spawn(move || {
                    let mut request = [0; 4096];
                    let size = stream.read(&mut request).unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..size]).into_owned();
                    let path = request.split(' ').nth(1).unwrap_or("/").to_owned();
                    let seed = path
                        .strip_prefix("/photo/")
                        .and_then(|name| name.strip_suffix(".png")?.parse().ok());
                    let (status, kind, body) = if let Some(seed) = seed {
                        let bytes = picture::drawing(seed, 200, ImageFormat::Png);
                        ("200 OK", "image/png", bytes)
                    } else {
                        let page = match path.as_str() {
                            "/fixture/" => r#"<a href="/stories/highlights/111/" title="Summer"></a>
                                <a href="/stories/highlights/222/" title="Food"></a>
                                <a href="/stories/highlights/333/" title="Gone"></a>"#
                                .to_owned(),
                            "/hidden/" => r#"<a href="/stories/highlights/111/"></a>
                                <script type="application/json">
                                {"user": {"username": "hidden", "is_private": true}}</script>"#
                                .to_owned(),
                            "/closed/" => r#"<script type="application/json">
                                {"user": {"username": "closed", "is_private": true}}</script>"#
                                .to_owned(),
                            "/stories/fixture/" => {
                                let data = json!({"reels_media": [{"id": "7",
                                    "user": {"username": "fixture"}, "items": [
                                    {"id": "70_7", "display_url": format!("{base}/photo/7.png")}]}]});
                                format!("<script type='application/json'>{data}</script>")
                            }
                            "/stories/highlights/111/" => {
                                let data = json!({"id": "highlight:111", "items": [
                                    {"display_url": format!("{base}/photo/1.png")},
                                    {"is_video": true, "display_url": format!("{base}/photo/9.png")},
                                    {"display_url": format!("{base}/photo/1.png")},
                                    {"display_url": format!("{base}/photo/none.png")},
                                    {"display_url": format!("{base}/photo/2.png")}]});
                                format!("<script type='application/json'>{data}</script>")
                            }
                            "/stories/highlights/222/" => format!(
                                "<body style='margin:0'><button id=b>View story</button><script>
                                 let n = 2;
                                 const show = () => {{
                                     document.body.innerHTML = ++n > 5 ? '' : n === 4
                                         ? '<video src=\"/none.mp4\" style=\"width:100vw;height:95vh\"></video>'
                                         : `<img src=\"{base}/photo/${{n}}.png\" style=\"width:100vw;height:95vh\">`;
                                     if (n > 5) history.replaceState(0, '', '/fixture/');
                                 }};
                                 b.onclick = show;
                                 onkeydown = event => event.key === 'ArrowRight' && show();
                                 </script>"
                            ),
                            _ => String::new(),
                        };
                        let status = if page.is_empty() {
                            "404 Not Found"
                        } else {
                            "200 OK"
                        };
                        let page = format!("<!doctype html><title>Fixture</title>{page}");
                        (status, "text/html", page.into_bytes())
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                });
            }
        });
        address
    }

    /// `stop_at` presses Stop when this highlight begins.
    fn run(base: &str, profile: &str, folder: &Path, stop_at: usize) -> Result<Summary, String> {
        let (cancel, enough) = (AtomicBool::new(false), AtomicBool::new(false));
        let page = format!("{base}/{profile}/");
        let mut window = Window::open(&page, &cancel).unwrap();
        collect(
            &mut window,
            base,
            profile,
            folder,
            &cancel,
            &enough,
            &|step| {
                if matches!(step, Step::Highlight { number, .. } if number == stop_at) {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        )
    }

    #[test]
    #[ignore = "opens browser windows on a made-up site on this computer"]
    fn live_window_keeps_photos_after_stop_and_tries_private_profiles() {
        let base = made_up_site();
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("Fixture");
        assert_eq!(
            run(&base, "closed", &folder, 0),
            Err(posts::HIDDEN.to_owned())
        );
        assert!(!folder.exists());
        let stopped = run(&base, "fixture", &folder, 2).unwrap();
        assert!(stopped.stopped);
        assert_eq!((stopped.new, stopped.highlights.unwrap().read), (2, 1));
        assert_eq!(files(&folder), ["All highlights.html", "Summer"]);
        assert_eq!(files(&folder.join("Summer")), ["01.png", "02.png"]);

        // Private, but the site shows the highlight to this user.
        let folder = root.path().join("Hidden");
        assert_eq!(run(&base, "hidden", &folder, 0).unwrap().new, 2);
        assert_eq!(files(&folder), ["All highlights.html", "highlight-111"]);
    }

    #[test]
    #[ignore = "opens browser windows on a made-up site on this computer"]
    fn live_window_saves_highlights() {
        let base = made_up_site();
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("Fixture");
        let first = run(&base, "fixture", &folder, 0).unwrap();
        assert_eq!((first.new, first.already), (4, 0), "{first:?}");
        assert_eq!(files(&folder), ["All highlights.html", "Food", "Summer"]);
        assert_eq!(files(&folder.join("Summer")), ["01.png", "02.png"]);
        assert_eq!(files(&folder.join("Food")), ["01.png", "02.png"]);
        assert_eq!(first.missed.len(), 1);
        assert_eq!(
            first.videos,
            [
                format!("{base}/stories/highlights/111/#2"),
                format!("{base}/stories/highlights/222/#2"),
            ]
        );
        let highlights = first.highlights.as_ref().unwrap();
        assert_eq!(highlights.read, 2);
        assert_eq!(highlights.unread.len(), 1);
        assert_eq!(highlights.unread[0].title, "Gone");

        let second = run(&base, "fixture", &folder, 0).unwrap();
        assert_eq!((second.new, second.already), (0, 4));
    }
}
