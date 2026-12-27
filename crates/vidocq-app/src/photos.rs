//! Saves the public photos of a profile, by looking through its page in a browser window.
//!
//! The window shows the page the way any visitor sees it. Nothing here signs in, uses a
//! key or answers a question about being a person: that is up to the user.

use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use regex::Regex;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{app_log, clock, gallery, report, web::Window};

/// Enough for nearly every profile, and it keeps a mistake from filling the disk.
const MOST: usize = 3_000;
const LARGEST: usize = 60 * 1024 * 1024;
/// The page counts as finished when nothing new shows up for this long.
/// Long enough for a slow connection.
const QUIET: Duration = Duration::from_secs(29);
/// The same, once the site says that this was all.
const ALL_SEEN: Duration = Duration::from_secs(8);

pub enum Step {
    NeedsPerson,
    /// The user has to sign in to the site.
    NeedsLogin,
    /// Photos seen on the page so far.
    Found(usize),
    /// Photos done, out of all.
    Saved(usize, usize),
    /// The story highlight that is being read, out of all, and which photo of it. The
    /// photo is 0 while the highlight opens.
    Highlight {
        number: usize,
        all: usize,
        photo: usize,
    },
    /// Photos that are tried a second time.
    Again(usize),
    Done(Result<Summary, String>),
}

/// A file that was seen but not saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missed {
    /// The day it was put online, if that is known.
    pub date: Option<String>,
    /// Where it can be looked at.
    pub link: String,
    pub why: String,
}

/// A story highlight that could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    pub title: String,
    pub link: String,
    pub why: String,
}

/// How reading story highlights went.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Highlights {
    pub read: usize,
    pub unread: Vec<Unread>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub folder: PathBuf,
    pub new: usize,
    /// Saved by an earlier run.
    pub already: usize,
    pub missed: Vec<Missed>,
    /// Pages of videos, which are not saved.
    pub videos: Vec<String>,
    /// Why the list of photos ended too early.
    pub unseen: Option<String>,
    pub stopped: bool,
    /// The site had more, but didn't show it.
    pub held_back: bool,
    /// Only when the photos come from story highlights.
    pub highlights: Option<Highlights>,
}

impl Summary {
    pub fn complete(&self) -> bool {
        self.missed.is_empty()
            && self.unseen.is_none()
            && !self.held_back
            && self.unread().is_empty()
    }

    pub fn unread(&self) -> &[Unread] {
        self.highlights
            .as_ref()
            .map_or(&[], |highlights| &highlights.unread)
    }

    /// `noun` is what was saved, such as "photos".
    pub fn describe(&self, noun: &str) -> String {
        let photos = |count: usize, kind: &str| match count {
            1 => format!("1 {kind}{}", noun.trim_end_matches('s')),
            _ => format!("{count} {kind}{noun}"),
        };
        let mut line = match (self.new, self.already) {
            (0, 0) if self.missed.is_empty() => format!("No {noun} were found on this page."),
            (0, 0) => format!("No {noun} were saved."),
            (0, _) => format!("No new {noun}. You already have {}.", self.already),
            (new, 0) => format!("Saved {}.", photos(new, "")),
            (new, old) => format!("Saved {}. You already had {old}.", photos(new, "new ")),
        };
        if let Some(highlights) = &self.highlights {
            line = highlights.describe(&photos(self.new, ""), self.already);
        }
        if !self.missed.is_empty() {
            line += &format!(" Missed {}.", photos(self.missed.len(), ""));
        }
        if let Some(why) = &self.unseen {
            line += &format!(" There are more that Vidocq couldn't see. {why}.");
        }
        if self.stopped && self.unseen.is_none() {
            line += " You stopped early, so there may be more.";
        } else if self.held_back {
            line += " The site stopped showing more. Try again tomorrow to get the rest.";
        }
        line
    }
}

impl Highlights {
    /// `saved` is what was saved, such as "3 photos".
    fn describe(&self, saved: &str, already: usize) -> String {
        let count = |count: usize| match count {
            1 => "1 highlight".to_owned(),
            _ => format!("{count} highlights"),
        };
        if self.read == 0 && self.unread.is_empty() {
            return "No highlights were found on this profile.".into();
        }
        let mut line = format!("Saved {saved} from {}", count(self.read));
        if !self.unread.is_empty() {
            line += &format!("; {} couldn't be read", count(self.unread.len()));
        }
        line += ".";
        if already > 0 {
            line += &format!(" You already had {already}.");
        }
        line
    }
}

/// Dropping it closes the window.
pub struct Run {
    pub steps: mpsc::Receiver<Step>,
    cancel: Arc<AtomicBool>,
    enough: Arc<AtomicBool>,
}

impl Run {
    /// Stops looking for more photos and saves the ones found.
    pub fn enough(&self) {
        self.enough.store(true, Ordering::Relaxed);
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// `pattern` describes the addresses of the site's photos.
pub fn start(
    title: String,
    page: String,
    pattern: String,
    folder: PathBuf,
    repaint: impl Fn() + Send + 'static,
) -> Run {
    run(repaint, move |stop, done, tell| {
        save(&title, &page, &pattern, &folder, stop, done, tell)
    })
}

fn write_down(step: &Step) {
    match step {
        Step::NeedsPerson => app_log::note("Saving: the site asks whether a person is there"),
        Step::NeedsLogin => app_log::note("Saving: waiting for the login"),
        Step::Found(count) => app_log::note(format!("Saving: {count} found so far")),
        Step::Saved(..) => {}
        Step::Highlight { number, all, photo } => {
            if *photo == 0 {
                app_log::note(format!("Saving: highlight {number} of {all}"));
            }
        }
        Step::Again(count) => app_log::note(format!("Saving: {count} once more")),
        Step::Done(Ok(summary)) => {
            app_log::note(format!("Saving done: {}", summary.describe("files")));
            for missed in summary.missed.iter().take(20) {
                app_log::note(format!("Not saved: {}", missed.why));
            }
            // The log must not name anybody, so the titles are left out.
            for unread in summary.unread().iter().take(20) {
                app_log::note(format!("Highlight not read: {}", unread.why));
            }
        }
        Step::Done(Err(problem)) => app_log::note(format!("Saving ended: {problem}")),
    }
}

/// Runs the work in the background. It is given the signs to stop and to look no further.
pub fn run(
    repaint: impl Fn() + Send + 'static,
    work: impl FnOnce(&AtomicBool, &AtomicBool, &dyn Fn(Step)) -> Result<Summary, String>
    + Send
    + 'static,
) -> Run {
    let (sender, steps) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let enough = Arc::new(AtomicBool::new(false));
    let (stop, done) = (Arc::clone(&cancel), Arc::clone(&enough));
    thread::spawn(move || {
        let tell = |step| {
            write_down(&step);
            let _ = sender.send(step);
            repaint();
        };
        let result = work(&stop, &done, &tell);
        tell(Step::Done(result));
    });
    Run {
        steps,
        cancel,
        enough,
    }
}

struct Photo {
    /// The same photo in other sizes has the same key.
    key: String,
    /// The original first, then the size on the page.
    urls: Vec<String>,
    /// The page of this one photo.
    link: Option<String>,
}

/// Everything seen so far, each photo once.
#[derive(Default)]
struct Seen {
    ids: HashSet<String>,
    photos: Vec<Photo>,
    /// Posts that came without the address of their photo.
    bare: Vec<gallery::Post>,
    videos: Vec<String>,
    /// Whether the site says that there is more. Not every page tells.
    more: Option<bool>,
}

impl Seen {
    fn add(&mut self, photo: Photo) {
        let id = number(&photo.key).unwrap_or(&photo.key).to_owned();
        if self.ids.insert(id) {
            self.photos.push(photo);
        } else if photo.link.is_some()
            && let Some(known) = self.photos.iter_mut().find(|other| other.key == photo.key)
        {
            known.link = photo.link;
        }
    }

    fn add_part(&mut self, part: gallery::Part) {
        self.more = Some(part.more);
        for post in part.posts {
            if post.video
                && let Some(link) = &post.link
                && !self.videos.contains(link)
            {
                self.videos.push(link.clone());
            }
            match post.photo.as_deref().and_then(photo) {
                Some(photo) => self.add(Photo {
                    link: post.link,
                    ..photo
                }),
                None if !post.video && !self.bare.iter().any(|other| other.id == post.id) => {
                    self.bare.push(post);
                }
                None => {}
            }
        }
    }
}

/// Sites resize photos with a prefix or a query. The last part of the path stays the same.
fn photo(url: &str) -> Option<Photo> {
    // Pages may leave out the "https:".
    let shown = match url.strip_prefix("//") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_owned(),
    };
    let plain = shown.split('?').next()?.to_owned();
    let (host, path) = plain.split_once("://")?.1.split_once('/')?;
    let mut urls = Vec::new();
    // "img.vsco.co/cdn-cgi/image/width=480/aws-…/photo.jpg" is a small copy of
    // "im.vsco.co/aws-…/photo.jpg".
    let path = match path.strip_prefix("cdn-cgi/image/") {
        Some(resized) => {
            let (_, original) = resized.split_once('/')?;
            if host == "img.vsco.co" {
                urls.push(format!("https://im.vsco.co/{original}"));
            }
            original
        }
        None => path,
    };
    // Pictures of the site itself, such as the ones in its menu.
    if path.starts_with("static-assets/") {
        return None;
    }
    urls.push(plain.clone());
    if shown != plain {
        urls.push(shown);
    }
    Some(Photo {
        key: path.to_owned(),
        urls,
        link: None,
    })
}

/// VSCO numbers photos with 24 digits.
fn number(key: &str) -> Option<&str> {
    key.rsplit('/')
        .nth(1)
        .filter(|part| part.len() == 24 && part.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// The number begins with the upload time.
fn uploaded(key: &str) -> Option<String> {
    let folder = number(key)?;
    let seconds = i64::from_str_radix(&folder[..8], 16).ok()?;
    // VSCO opened in 2011.
    (seconds > 1_293_840_000 && seconds.unsigned_abs() <= clock::unix())
        .then(|| clock::date(seconds))
}

pub fn extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.get(4..8) == Some(b"ftyp") && !matches!(bytes.get(8..11), Some(b"hei" | b"avi")) {
        return Some("mp4");
    }
    match image::guess_format(bytes).ok()? {
        image::ImageFormat::Jpeg => Some("jpg"),
        image::ImageFormat::Png => Some("png"),
        image::ImageFormat::WebP => Some("webp"),
        image::ImageFormat::Gif => Some("gif"),
        _ => None,
    }
}

/// The name without an ending. The same photo always gets the same name.
fn file_stem(key: &str) -> String {
    let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
    match uploaded(key) {
        Some(date) => format!("{date} {}", &hash[..12]),
        None => format!("photo {}", &hash[..12]),
    }
}

fn existing(folder: &Path, stem: &str) -> Option<String> {
    ["jpg", "png", "webp", "gif", "mp4"]
        .iter()
        .map(|end| format!("{stem}.{end}"))
        .find(|name| folder.join(name).is_file())
}

/// Collects addresses, presses "Load more" and scrolls on.
fn look(pattern: &str) -> String {
    format!(
        r#"(() => {{
    const page = document.documentElement.outerHTML
        .replace(/\\u002F/gi, "/").replace(/\\\//g, "/").replace(/&amp;/g, "&");
    const found = [...new Set(page.match(new RegExp({}, "gi")) || [])];
    const more = [...document.querySelectorAll("button")]
        .find(button => /^(load|show|see|view) more/i.test(button.innerText.trim()) && !button.disabled);
    if (more) more.click();
    // Pages notice the end only when it comes into view, so leave it and come back.
    window.scrollBy(0, -600);
    setTimeout(() => window.scrollTo(0, document.documentElement.scrollHeight), 250);
    return found;
}})()"#,
        json!(pattern)
    )
}

fn save(
    title: &str,
    page: &str,
    pattern: &str,
    folder: &Path,
    cancel: &AtomicBool,
    enough: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<Summary, String> {
    Regex::new(pattern).map_err(|error| error.to_string())?;
    let mut window = Window::open(page, cancel)?;
    window.listen(gallery::LIST)?;
    let mut asked = false;
    let state = window.settle(cancel, &|| tell(Step::NeedsPerson))?;
    if state.code == 404 {
        return Err("This profile doesn't exist any more".into());
    }
    if state.code >= 400 {
        return Err(format!("The site answered with error {}", state.code));
    }
    let mut seen = Seen::default();
    if let Some(part) = gallery::from_page(&state.html) {
        seen.add_part(part);
        tell(Step::Found(seen.photos.len()));
    }
    let mut last_new = Instant::now();
    let mut blocked = false;
    let mut told = 0;
    let mut left = false;
    let script = look(pattern);
    let stop = || enough.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed);
    'looking: while seen.photos.len() < MOST && !stop() {
        let quiet = if seen.more == Some(false) {
            ALL_SEEN
        } else {
            QUIET
        };
        if last_new.elapsed() > quiet {
            break;
        }
        for url in window.eval(&script)?.as_array().into_iter().flatten() {
            if let Some(photo) = url.as_str().and_then(photo) {
                seen.add(photo);
            }
        }
        for reply in window.heard()? {
            if let Some(part) = gallery::from_answer(&reply.text) {
                blocked = false;
                seen.add_part(part);
            } else if matches!(reply.code, 403 | 429 | 503) && !blocked {
                blocked = true;
                // The site may want to know that a person is there. That question only
                // shows when its answer is opened as a page, so the user can answer it.
                if !asked {
                    if !answer_question(&mut window, &reply.url, page, enough, tell)? {
                        // Save what was found.
                        left = true;
                        break 'looking;
                    }
                    last_new = Instant::now();
                }
                asked = true;
            }
        }
        if seen.photos.len() > told {
            told = seen.photos.len();
            last_new = Instant::now();
            tell(Step::Found(told));
        }
        thread::sleep(Duration::from_millis(900));
    }
    let stopped = stop() || seen.photos.len() >= MOST;
    let unseen = (blocked || !stopped && seen.more == Some(true)).then(|| {
        if blocked {
            "The site stopped showing its list. Wait a while and try again"
        } else {
            "The page stopped loading before the end. Try again"
        }
        .to_owned()
    });
    let missed = seen
        .bare
        .iter()
        .filter(|post| !seen.ids.contains(&post.id))
        .map(|post| Missed {
            date: None,
            link: post.link.clone().unwrap_or_else(|| page.to_owned()),
            why: "The site didn't say where the photo is".into(),
        })
        .collect();
    let mut summary = Summary {
        folder: folder.to_owned(),
        missed,
        videos: seen.videos,
        unseen,
        stopped,
        ..Summary::default()
    };
    if seen.photos.is_empty() {
        return Ok(summary);
    }
    if left {
        // The page with the question lets nothing else load. An empty one does.
        // Browsers keep an empty page away from this computer, where the made-up site is.
        let empty = match page.strip_suffix("/profile") {
            Some(site) if cfg!(test) => format!("{site}/empty"),
            _ => "about:blank".to_owned(),
        };
        window.go(&empty)?;
        for _ in 0..20 {
            if window.eval("location.href")? == empty.as_str() {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
    let files = seen.photos.into_iter().map(|photo| File {
        stem: file_stem(&photo.key),
        date: uploaded(&photo.key),
        urls: photo.urls,
        link: photo.link,
    });
    store(
        &mut window,
        &files.collect::<Vec<_>>(),
        folder,
        LARGEST,
        Duration::ZERO,
        cancel,
        tell,
        &mut summary,
    )?;
    let about =
        "A date in a name is worked out from the photo's number on the site and can be wrong.";
    write_index(title, page, about, folder, &summary)?;
    Ok(summary)
}

pub struct File {
    /// The name without an ending. The same file always gets the same name.
    pub stem: String,
    /// The best one first.
    pub urls: Vec<String>,
    /// The day it was put online, if that is known.
    pub date: Option<String>,
    /// The page of this one file.
    pub link: Option<String>,
}

/// Saves the files that are not in the folder yet, and notes the ones it can't get.
#[allow(clippy::too_many_arguments)]
pub fn store(
    window: &mut Window,
    files: &[File],
    folder: &Path,
    largest: usize,
    pause: Duration,
    cancel: &AtomicBool,
    tell: &dyn Fn(Step),
    summary: &mut Summary,
) -> Result<(), String> {
    let made = !folder.exists();
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let all = files.len();
    let mut failed = Vec::new();
    for (index, file) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            summary.stopped = true;
            break;
        }
        if existing(folder, &file.stem).is_some() {
            summary.already += 1;
        } else {
            if fetch(window, file, folder, largest)?.is_ok() {
                summary.new += 1;
            } else {
                failed.push(file);
            }
            thread::sleep(pause);
        }
        tell(Step::Saved(index + 1, all));
    }
    if !failed.is_empty() && !cancel.load(Ordering::Relaxed) {
        // One more chance, after a pause for a site that is busy.
        tell(Step::Again(failed.len()));
        thread::sleep(Duration::from_secs(3));
    }
    for file in failed {
        let result = if cancel.load(Ordering::Relaxed) {
            Err("You stopped it".into())
        } else {
            thread::sleep(pause);
            fetch(window, file, folder, largest)?
        };
        match result {
            Ok(()) => summary.new += 1,
            Err(why) => summary.missed.push(Missed {
                date: file.date.clone(),
                link: file
                    .link
                    .clone()
                    .or_else(|| file.urls.first().cloned())
                    .unwrap_or_default(),
                why,
            }),
        }
    }
    if made && summary.new + summary.already == 0 {
        // Only removes an empty folder.
        let _ = std::fs::remove_dir(folder);
    }
    Ok(())
}

/// Opens an answer that was refused, so the user can answer the site's question, and goes
/// back to the profile. Returns whether that worked.
fn answer_question(
    window: &mut Window,
    refused: &str,
    page: &str,
    stop: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<bool, String> {
    window.go(refused)?;
    if window.settle(stop, &|| tell(Step::NeedsPerson)).is_err() {
        return Ok(false);
    }
    window.go(page)?;
    Ok(window.settle(stop, &|| tell(Step::NeedsPerson)).is_ok())
}

/// Loads one file and writes it. The inner error says why the site didn't give it.
fn fetch(
    window: &mut Window,
    file: &File,
    folder: &Path,
    largest: usize,
) -> Result<Result<(), String>, String> {
    let mut problem = None;
    for url in &file.urls {
        let loaded = window.load(url, largest).and_then(|bytes| {
            let end = extension(&bytes).ok_or("The site sent something that isn't a photo")?;
            Ok((bytes, end))
        });
        match loaded {
            Ok((bytes, end)) => {
                let stem = &file.stem;
                // A half-written file must never look like a saved photo.
                let part = folder.join(format!("{stem}.part"));
                std::fs::write(&part, bytes)
                    .and_then(|()| std::fs::rename(&part, folder.join(format!("{stem}.{end}"))))
                    .map_err(|error| format!("A file could not be written ({error})"))?;
                return Ok(Ok(()));
            }
            // The first address is the best one, so its problem says the most.
            Err(why) => problem = problem.or(Some(why)),
        }
    }
    Ok(Err(problem.unwrap_or_else(|| "It has no address".into())))
}

/// A page with all files in the folder, their fingerprints and where they came from. An
/// empty folder gets none.
pub fn write_index(
    title: &str,
    page: &str,
    about: &str,
    folder: &Path,
    summary: &Summary,
) -> Result<(), String> {
    if summary.new + summary.already == 0 {
        return Ok(());
    }
    index(title, page, about, folder, summary)
        .map_err(|error| format!("The files are saved, but not their list ({error})"))
}

/// The list of all highlight files, which lie in one folder for each highlight. It has its own
/// name, because saved posts of the same profile share the folder.
pub fn write_highlight_index(
    title: &str,
    page: &str,
    folder: &Path,
    summary: &Summary,
) -> Result<(), String> {
    if summary.new + summary.already == 0 {
        return Ok(());
    }
    let list = || -> std::io::Result<()> {
        let mut names = BTreeSet::new();
        for album in std::fs::read_dir(folder)? {
            let album = album?;
            if !album.file_type()?.is_dir() {
                continue;
            }
            let title = album.file_name().to_string_lossy().into_owned();
            for file in std::fs::read_dir(album.path())? {
                let name = file?.file_name().to_string_lossy().into_owned();
                let numbered = name.split_once('.').is_some_and(|(stem, _)| {
                    stem.parse::<usize>().is_ok() && existing(&album.path(), stem).is_some()
                });
                if numbered {
                    names.insert(format!("{title}/{name}"));
                }
            }
        }
        let about = "Each folder is one highlight.";
        write_list(
            "All highlights.html",
            &names,
            title,
            page,
            about,
            folder,
            summary,
        )
    };
    list().map_err(|error| format!("The files are saved, but not their list ({error})"))
}

fn index(
    title: &str,
    page: &str,
    about: &str,
    folder: &Path,
    summary: &Summary,
) -> std::io::Result<()> {
    let mut names = BTreeSet::new();
    for entry in std::fs::read_dir(folder)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let ours = name.starts_with("photo ") || name.starts_with("20");
        if ours && existing(folder, name.rsplit_once('.').map_or("", |parts| parts.0)).is_some() {
            names.insert(name);
        }
    }
    write_list(
        "All photos.html",
        &names,
        title,
        page,
        about,
        folder,
        summary,
    )
}

fn write_list(
    file: &str,
    names: &BTreeSet<String>,
    title: &str,
    page: &str,
    about: &str,
    folder: &Path,
    summary: &Summary,
) -> std::io::Result<()> {
    let mut out = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{0}</title><style>body{{font:16px sans-serif;\
         margin:24px}}figure{{display:inline-block;width:240px;margin:8px;vertical-align:top}}\
         img,video{{width:240px}}figcaption{{font-size:12px;overflow-wrap:anywhere}}</style><h1>{0}</h1>\
         <p>{1} files. List made on {2} from {3}</p><p>{4} The long code is the file's fingerprint: \
         it changes if the file is changed.</p>",
        report::escape(title),
        names.len(),
        report::escape(&clock::now().replace('T', " ").replace('Z', " UTC")),
        report::escape(page),
        report::escape(about)
    );
    for name in names.iter().rev() {
        let hash = format!("{:x}", Sha256::digest(std::fs::read(folder.join(name))?));
        // In an address, these would end the name of the file.
        let address = report::escape(&name.replace('%', "%25").replace('#', "%23"));
        let name = report::escape(name);
        let shown = if name.ends_with(".mp4") {
            format!("<video controls preload=\"none\" src=\"{address}\"></video>")
        } else {
            format!("<a href=\"{address}\"><img loading=\"lazy\" src=\"{address}\"></a>")
        };
        out += &format!("<figure>{shown}<figcaption>{name}<br>{hash}</figcaption></figure>");
    }
    out += &not_saved(summary);
    std::fs::write(folder.join(file), out)
}

/// What the last run could not save, with links to look at it on the site.
fn not_saved(summary: &Summary) -> String {
    let link = |url: &str, text: &str| {
        format!(
            "<a href=\"{0}\">{1}</a>",
            report::escape(url),
            report::escape(text)
        )
    };
    let mut out = String::new();
    if !summary.missed.is_empty() {
        out += &format!("<h2>Missed: {}</h2><ul>", summary.missed.len());
        for missed in &summary.missed {
            let date = missed.date.as_deref().unwrap_or("Unknown date");
            out += &format!(
                "<li>{}: {}</li>",
                link(&missed.link, date),
                report::escape(&missed.why)
            );
        }
        out += "</ul>";
    }
    if let Some(why) = &summary.unseen {
        out += &format!(
            "<p>There are more photos that Vidocq couldn't see. {}.</p>",
            report::escape(why)
        );
    }
    if !summary.videos.is_empty() {
        out += &format!(
            "<h2>Videos, which are not saved: {}</h2><ul>",
            summary.videos.len()
        );
        for video in &summary.videos {
            out += &format!("<li>{}</li>", link(video, video));
        }
        out += "</ul>";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_of_one_photo_are_the_same_photo() {
        let path = "aws-us-west-2/abc123/1/5d34b93ef632433030707ce2/vsco5d34b9400ff1c.jpg";
        let small = photo(&format!("//im.vsco.co/{path}?w=480&dpr=2")).unwrap();
        let resized = photo(&format!(
            "https://img.vsco.co/cdn-cgi/image/width=480,height=360/{path}"
        ))
        .unwrap();
        assert_eq!(small.key, resized.key);
        assert_eq!(small.urls[0], format!("https://im.vsco.co/{path}"));
        assert_eq!(resized.urls[0], small.urls[0]);
        assert_eq!(uploaded(&small.key).as_deref(), Some("2019-07-21"));
        assert!(file_stem(&small.key).starts_with("2019-07-21 "));
        assert!(photo("https://img.vsco.co/static-assets/ai-lab/info/restore.png").is_none());
        assert_eq!(uploaded("a/zzz/photo.jpg"), None);
        assert_eq!(uploaded("a/ffffffffffffffffffffffff/photo.jpg"), None);
    }

    #[test]
    fn the_site_list_pattern_finds_photos_and_nothing_else() {
        let pattern = crate::sites::find("VSCO").unwrap().photos.as_deref();
        let pattern = Regex::new(pattern.unwrap()).unwrap();
        let page = r#"<img src="//im.vsco.co/aws-us-west-2/a/1/b/vsco1.jpg?w=300">
            "https://img.vsco.co/cdn-cgi/image/width=480/aws-us-west-2/a/1/c/vsco2.jpg"
            <img src="https://vsco.co/logo.png"> <img src="https://example.org/im.vsco.co.jpg">"#;
        assert_eq!(pattern.find_iter(page).count(), 2);
    }

    #[test]
    fn highlight_files_are_listed_with_their_folders() {
        let root = tempfile::tempdir().unwrap();
        let album = root.path().join("Trip #1");
        std::fs::create_dir(&album).unwrap();
        std::fs::write(album.join("01.jpg"), b"photo").unwrap();
        std::fs::write(album.join("notes.txt"), b"other").unwrap();
        let summary = Summary {
            new: 1,
            stopped: true,
            ..Summary::default()
        };
        write_highlight_index("Instagram - fixture", "page", root.path(), &summary).unwrap();
        let list = std::fs::read_to_string(root.path().join("All highlights.html")).unwrap();
        assert!(list.contains("1 files") && list.contains("src=\"Trip %231/01.jpg\""));
        assert!(!list.contains("notes.txt"));
    }

    fn missed(date: Option<&str>) -> Missed {
        Missed {
            date: date.map(str::to_owned),
            link: "https://vsco.co/fixture/media/1?a=1&b=2".into(),
            why: "The site refused to give it (error 403)".into(),
        }
    }

    #[test]
    fn the_result_is_told_in_plain_words() {
        let summary = |new, already, failed| Summary {
            new,
            already,
            missed: vec![missed(None); failed],
            ..Summary::default()
        };
        for ((new, already, failed), line) in [
            ((0, 0, 0), "No photos were found on this page."),
            ((0, 4, 0), "No new photos. You already have 4."),
            ((1, 0, 0), "Saved 1 photo."),
            (
                (2, 4, 1),
                "Saved 2 new photos. You already had 4. Missed 1 photo.",
            ),
            ((0, 0, 3), "No photos were saved. Missed 3 photos."),
        ] {
            assert_eq!(summary(new, already, failed).describe("photos"), line);
        }
        let cut = Summary {
            new: 14,
            unseen: Some("The fixture stopped".into()),
            ..Summary::default()
        };
        assert!(!cut.complete());
        assert_eq!(
            cut.describe("photos"),
            "Saved 14 photos. There are more that Vidocq couldn't see. The fixture stopped."
        );
    }

    #[test]
    fn posts_are_told_the_same_way() {
        let held = Summary {
            new: 1,
            held_back: true,
            ..Summary::default()
        };
        assert!(!held.complete());
        assert_eq!(
            held.describe("posts"),
            "Saved 1 post. The site stopped showing more. Try again tomorrow to get the rest."
        );
        assert_eq!(extension(b"\0\0\0\x20ftypisom\0\0"), Some("mp4"));
        assert_eq!(extension(b"\0\0\0\x20ftypheic\0\0"), None);
    }

    #[test]
    fn highlights_are_counted_in_the_result() {
        let unread = Unread {
            title: "Fixture".into(),
            link: "https://www.instagram.com/stories/highlights/1/".into(),
            why: "The site doesn't have it any more".into(),
        };
        let summary = |new, already, read, unread| Summary {
            new,
            already,
            highlights: Some(Highlights { read, unread }),
            ..Summary::default()
        };
        let whole = summary(12, 0, 3, Vec::new());
        assert!(whole.complete());
        assert_eq!(
            whole.describe("photos"),
            "Saved 12 photos from 3 highlights."
        );
        let part = summary(1, 4, 1, vec![unread.clone(), unread]);
        assert!(!part.complete());
        assert_eq!(
            part.describe("photos"),
            "Saved 1 photo from 1 highlight; 2 highlights couldn't be read. You already had 4."
        );
        assert_eq!(
            summary(0, 0, 0, Vec::new()).describe("photos"),
            "No highlights were found on this profile."
        );
    }

    #[test]
    fn the_list_of_photos_names_what_is_missing() {
        assert_eq!(not_saved(&Summary::default()), "");
        let list = not_saved(&Summary {
            missed: vec![missed(Some("2019-07-21"))],
            videos: vec!["https://vsco.co/fixture/media/2".into()],
            ..Summary::default()
        });
        assert!(list.contains("Missed: 1"));
        assert!(list.contains("2019-07-21"));
        assert!(list.contains("a=1&amp;b=2"));
        assert!(list.contains("not saved: 1"));
    }

    /// The number of a made-up post.
    fn post(number: usize) -> String {
        format!("5d34b93ef6324330307{number:05x}")
    }

    /// Eight posts at a time, the way VSCO lists them. Post 3 is a video without a still,
    /// post 5 is gone and post 6 has no address.
    fn part_of_list(port: u16, from: usize) -> String {
        let posts: Vec<_> = (from..from + 8)
            .map(|number| {
                let id = post(number);
                let link = format!("http://vsco.co/fixture/media/{id}");
                if number == 3 {
                    return json!({"type": "video", "video": {"_id": id, "permalink": link}});
                }
                let name = if number == 5 { "gone" } else { "photo" };
                let photo = match number {
                    6 => serde_json::Value::Null,
                    _ => json!(format!("127.0.0.1:{port}/photo/{id}/{name}.png")),
                };
                json!({"type": "image", "image": {"_id": id, "permalink": link,
                    "responsive_url": photo}})
            })
            .collect();
        let cursor = if from < 16 { "more" } else { "" };
        json!({"media": posts, "next_cursor": cursor}).to_string()
    }

    /// A made-up site on this computer that works like VSCO: first a question, then photos
    /// that load in parts from a list. Its photos may be used by every site, but not
    /// together with cookies. `limit` is how much of the list it gives before it refuses.
    fn made_up_site(limit: usize) -> u16 {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in server.incoming() {
                let mut stream = stream.unwrap();
                thread::spawn(move || {
                    let mut request = [0; 4096];
                    let size = stream.read(&mut request).unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..size]).into_owned();
                    let path = request.split(' ').nth(1).unwrap_or("/").to_owned();
                    let from = path
                        .rsplit_once("from=")
                        .and_then(|(_, from)| from.parse::<usize>().ok());
                    let (status, kind, body) = if path.starts_with("/photo/")
                        && !path.contains("gone")
                    {
                        let number = path.bytes().map(u32::from).sum::<u32>() as u8;
                        let mut bytes = std::io::Cursor::new(Vec::new());
                        image::RgbImage::from_pixel(8, 8, image::Rgb([number; 3]))
                            .write_to(&mut bytes, image::ImageFormat::Png)
                            .unwrap();
                        ("200 OK", "image/png", bytes.into_inner())
                    } else if path == "/profile" {
                        // It goes away by itself, but not before Vidocq has looked at it.
                        let body = "<title>Just a moment...</title><script>let gone;\
                            Object.defineProperty(document, 'title', {get() {\
                            gone ??= setTimeout(() => location = '/profile?person', 1500);\
                            return 'Just a moment...' }})</script>";
                        ("403 Forbidden", "text/html", body.into())
                    } else if path == "/profile?person" {
                        // The page only draws the photos of the list it has.
                        let body = format!(
                            "<title>Fixture</title><body style='height:3000px'><div id=a></div>\
                             <script>let n = 0, busy = false; const add = async () => {{\
                             if (busy || n > 16) return; busy = true;\
                             const r = await fetch('/api/3.0/medias/profile?from=' + n);\
                             if (r.ok) {{ n += 8; for (const m of (await r.json()).media)\
                             if (m.image?.responsive_url) a.innerHTML += \
                             `<img src=\"http://${{m.image.responsive_url}}?w=10\">` }}\
                             busy = false }}; add(); onscroll = add;</script>\
                             <!-- {port} -->"
                        );
                        ("200 OK", "text/html", body.into_bytes())
                    } else if path == "/gone" {
                        let base = format!("http://127.0.0.1:{port}/nothing");
                        let body = format!(
                            "<title>Fixture</title><script>window.__PRELOADED_STATE__ = \
                             {{\"medias\":{{\"bySiteId\":{{\"1\":{{\"medias\":[\
                             {{\"type\":\"image\",\"image\":\"a\"}},{{\"type\":\"image\",\"image\":\"b\"}}],\
                             \"nextCursor\":\"\"}}}}}},\"entities\":{{\"images\":{{\
                             \"a\":{{\"responsiveUrl\":\"{base}/a.png\"}},\
                             \"b\":{{\"responsiveUrl\":\"{base}/b.png\"}}}}}}}}</script>"
                        );
                        ("200 OK", "text/html", body.into_bytes())
                    } else if let Some(from) = from {
                        if from < limit {
                            let body = part_of_list(port, from);
                            ("200 OK", "application/json", body.into_bytes())
                        } else {
                            // Like the real question, it lets nothing else load.
                            let body = "<meta http-equiv='Content-Security-Policy' \
                                content=\"default-src 'none'\"><title>Just a moment...</title>"
                                .into();
                            ("403 Forbidden", "text/html", body)
                        }
                    } else {
                        ("404 Not Found", "text/plain", Vec::new())
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
                         Access-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                });
            }
        });
        port
    }

    /// The page is "localhost" and its photos are on "127.0.0.1", so they are two sites.
    /// Once photos were found, nobody answers any more.
    fn run(port: u16, target: &Path) -> Summary {
        let (asked, found) = (std::cell::Cell::new(false), std::cell::Cell::new(false));
        let enough = AtomicBool::new(false);
        let result = save(
            "Fixture",
            &format!("http://localhost:{port}/profile"),
            &format!(r"http://127\.0\.0\.1:{port}/photo/[0-9a-f]+/[a-z]+\.png"),
            target,
            &AtomicBool::new(false),
            &enough,
            &|step| match step {
                Step::NeedsPerson if found.get() => enough.store(true, Ordering::Relaxed),
                Step::NeedsPerson => asked.set(true),
                Step::Found(_) => found.set(true),
                _ => {}
            },
        )
        .unwrap();
        assert!(asked.get(), "the question was not noticed");
        result
    }

    #[test]
    #[ignore = "opens a browser window on a made-up site on this computer"]
    fn live_window_saves_every_photo_once_and_names_the_missing_ones() {
        let port = made_up_site(99);
        let folder = tempfile::tempdir().unwrap();
        let target = folder.path().join("Fixture");
        // 24 posts: 21 photos, one video, one photo that is gone and one without address.
        let first = run(port, &target);
        assert_eq!((first.new, first.already), (21, 0));
        assert_eq!(first.unseen, None);
        assert_eq!(
            first.videos,
            [format!("https://vsco.co/fixture/media/{}", post(3))]
        );
        let links: Vec<_> = first.missed.iter().map(|missed| &missed.link).collect();
        assert_eq!(links.len(), 2);
        assert!(links[0].ends_with(&post(6)), "{links:?}");
        assert!(links[1].contains(&post(5)), "{links:?}");
        assert!(
            first.missed[1].why.contains("any more"),
            "{:?}",
            first.missed
        );
        let second = run(port, &target);
        assert_eq!(second.unseen, None);
        assert_eq!((second.new, second.already), (0, 21));
        let list = std::fs::read_to_string(target.join("All photos.html")).unwrap();
        assert_eq!(list.matches("<figure>").count(), 21);
        assert!(list.contains("Missed: 2"));
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 22);
    }

    #[test]
    #[ignore = "opens a browser window on a made-up site on this computer"]
    fn live_window_says_when_the_list_was_cut_off() {
        let folder = tempfile::tempdir().unwrap();
        let result = run(made_up_site(8), &folder.path().join("Fixture"));
        assert_eq!(result.new, 5, "{result:?}");
        assert!(result.unseen.is_some(), "{result:?}");
        assert!(!result.complete());
    }

    #[test]
    #[ignore = "opens a browser window on a made-up site on this computer"]
    fn live_window_leaves_nothing_behind_when_no_photo_could_be_saved() {
        let folder = tempfile::tempdir().unwrap();
        let target = folder.path().join("Fixture");
        let (never, enough) = (AtomicBool::new(false), AtomicBool::new(false));
        let port = made_up_site(99);
        // Every address leads to a file that isn't there.
        let result = save(
            "Fixture",
            &format!("http://localhost:{port}/gone"),
            r"http://nowhere/[a-z]+\.png",
            &target,
            &never,
            &enough,
            &|_| {},
        )
        .unwrap();
        assert_eq!((result.new, result.missed.len()), (0, 2), "{result:?}");
        assert!(!target.exists());
    }

    #[test]
    #[ignore = "opens a browser window on the real VSCO, on the public gallery of NASA"]
    fn live_vsco_saves_a_public_gallery() {
        let site = crate::sites::find("VSCO").unwrap();
        let folder = tempfile::tempdir().unwrap();
        let (never, enough) = (AtomicBool::new(false), AtomicBool::new(false));
        let (found, began) = (std::cell::Cell::new(0), Instant::now());
        let summary = save(
            "VSCO - nasa",
            &site.profile("nasa"),
            site.photos.as_deref().unwrap(),
            &folder.path().join("nasa"),
            &never,
            &enough,
            &|step| {
                let at = began.elapsed().as_secs_f32();
                match step {
                    Step::Found(count) => {
                        found.set(count);
                        println!("{at:.1} s: {count} found");
                    }
                    Step::NeedsPerson => {
                        println!("{at:.1} s: needs a person");
                        // Nobody may be there to answer, so save what the page itself lists.
                        enough.store(found.get() > 0, Ordering::Relaxed);
                    }
                    Step::Saved(count, all) => println!("{at:.1} s: {count} of {all} done"),
                    Step::Again(count) => println!("{at:.1} s: {count} once more"),
                    Step::NeedsLogin | Step::Highlight { .. } | Step::Done(_) => {}
                }
            },
        )
        .unwrap();
        println!("{} {:#?}", summary.describe("photos"), summary.missed);
        assert!(summary.new > 0);
        assert!(summary.missed.is_empty());
    }
}
