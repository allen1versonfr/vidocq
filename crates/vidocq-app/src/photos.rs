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

use crate::{clock, report, web::Window};

/// Enough for nearly every profile, and it keeps a mistake from filling the disk.
const MOST: usize = 3_000;
const LARGEST: usize = 60 * 1024 * 1024;
/// The page counts as finished when nothing new shows up for this long.
/// Long enough for a slow connection. The made-up site in the tests answers at once.
const QUIET: Duration = Duration::from_secs(if cfg!(test) { 8 } else { 29 });

pub enum Step {
    NeedsPerson,
    /// The user has to sign in to the site.
    NeedsLogin,
    /// Photos seen on the page so far.
    Found(usize),
    /// Photos done, out of all.
    Saved(usize, usize),
    Done(Result<Summary, String>),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub folder: PathBuf,
    pub new: usize,
    /// Saved by an earlier run.
    pub already: usize,
    pub failed: usize,
    pub stopped: bool,
    /// The site had more, but didn't show it.
    pub held_back: bool,
}

impl Summary {
    /// `noun` is what was saved, such as "photos".
    pub fn describe(&self, noun: &str) -> String {
        let mut line = match (self.new, self.already) {
            (0, 0) if self.failed == 0 => return format!("No {noun} were found on this page."),
            (0, 0) => String::new(),
            (0, _) => format!("No new {noun}. You already have {}.", self.already),
            (new, 0) => format!("Saved {new} {noun}."),
            (new, old) => format!("Saved {new} new {noun}. You already had {old}."),
        };
        if self.failed > 0 {
            line += &format!(" {} could not be saved.", self.failed);
        }
        if self.stopped {
            line += " You stopped early, so there may be more.";
        } else if self.held_back {
            line += " The site stopped showing more. Try again tomorrow to get the rest.";
        }
        line.trim().to_owned()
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
    urls.push(plain.clone());
    if shown != plain {
        urls.push(shown);
    }
    Some(Photo {
        key: path.to_owned(),
        urls,
    })
}

/// VSCO numbers photos with 24 digits that begin with the upload time.
fn uploaded(key: &str) -> Option<String> {
    let folder = key.rsplit('/').nth(1)?;
    if folder.len() != 24 || !folder.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let seconds = i64::from_str_radix(&folder[..8], 16).ok()?;
    // VSCO opened in 2011.
    (seconds > 1_293_840_000 && seconds.unsigned_abs() <= clock::unix())
        .then(|| clock::date(seconds))
}

fn extension(bytes: &[u8]) -> Option<&'static str> {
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
    const found = [...new Set(page.match(new RegExp({}, "g")) || [])];
    const more = [...document.querySelectorAll("button")]
        .find(button => /^(load|show|see|view) more/i.test(button.innerText.trim()) && !button.disabled);
    if (more) more.click();
    window.scrollTo(0, document.documentElement.scrollHeight);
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
    let state = window.settle(cancel, &|| tell(Step::NeedsPerson))?;
    if state.code == 404 {
        return Err("This profile doesn't exist any more".into());
    }
    if state.code >= 400 {
        return Err(format!("The site answered with error {}", state.code));
    }
    let (mut keys, mut photos) = (HashSet::new(), Vec::new());
    let mut last_new = Instant::now();
    let script = look(pattern);
    while last_new.elapsed() < QUIET
        && photos.len() < MOST
        && !enough.load(Ordering::Relaxed)
        && !cancel.load(Ordering::Relaxed)
    {
        let found = window.eval(&script)?;
        let before = photos.len();
        for url in found.as_array().into_iter().flatten() {
            if let Some(photo) = url.as_str().and_then(photo)
                && keys.insert(photo.key.clone())
            {
                photos.push(photo);
            }
        }
        if photos.len() > before {
            last_new = Instant::now();
            tell(Step::Found(photos.len()));
        }
        thread::sleep(Duration::from_millis(900));
    }
    let mut summary = Summary {
        folder: folder.to_owned(),
        stopped: enough.load(Ordering::Relaxed) || photos.len() >= MOST,
        ..Summary::default()
    };
    if photos.is_empty() {
        return Ok(summary);
    }
    let files = photos.into_iter().map(|photo| File {
        stem: file_stem(&photo.key),
        urls: photo.urls,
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
    write_index(title, page, about, folder)?;
    Ok(summary)
}

pub struct File {
    /// The name without an ending. The same file always gets the same name.
    pub stem: String,
    /// The best one first.
    pub urls: Vec<String>,
}

/// Saves the files that are not in the folder yet.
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
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let all = files.len();
    for (index, File { stem, urls }) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            summary.stopped = true;
            break;
        }
        if existing(folder, stem).is_some() {
            summary.already += 1;
        } else {
            let loaded = urls.iter().find_map(|url| {
                let bytes = window.load(url, largest)?;
                extension(&bytes).map(|end| (bytes, end))
            });
            match loaded {
                Some((bytes, end)) => {
                    // A half-written file must never look like a saved photo.
                    let part = folder.join(format!("{stem}.part"));
                    std::fs::write(&part, bytes)
                        .and_then(|()| std::fs::rename(&part, folder.join(format!("{stem}.{end}"))))
                        .map_err(|error| format!("A file could not be written ({error})"))?;
                    summary.new += 1;
                }
                None => summary.failed += 1,
            }
            thread::sleep(pause);
        }
        tell(Step::Saved(index + 1, all));
    }
    Ok(())
}

/// A page with all photos in the folder, their fingerprints and where they came from.
pub fn write_index(title: &str, page: &str, about: &str, folder: &Path) -> Result<(), String> {
    index(title, page, about, folder)
        .map_err(|error| format!("The files are saved, but not their list ({error})"))
}

fn index(title: &str, page: &str, about: &str, folder: &Path) -> std::io::Result<()> {
    let mut names = BTreeSet::new();
    for entry in std::fs::read_dir(folder)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let ours = name.starts_with("photo ") || name.starts_with("20");
        if ours && existing(folder, name.rsplit_once('.').map_or("", |parts| parts.0)).is_some() {
            names.insert(name);
        }
    }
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
        let name = report::escape(name);
        let shown = if name.ends_with(".mp4") {
            format!("<video controls preload=\"none\" src=\"{name}\"></video>")
        } else {
            format!("<a href=\"{name}\"><img loading=\"lazy\" src=\"{name}\"></a>")
        };
        out += &format!("<figure>{shown}<figcaption>{name}<br>{hash}</figcaption></figure>");
    }
    std::fs::write(folder.join("All photos.html"), out)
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
    fn the_result_is_told_in_plain_words() {
        let summary = |new, already, failed| Summary {
            new,
            already,
            failed,
            ..Summary::default()
        };
        assert_eq!(
            summary(0, 0, 0).describe("photos"),
            "No photos were found on this page."
        );
        assert_eq!(
            summary(0, 4, 0).describe("photos"),
            "No new photos. You already have 4."
        );
        assert_eq!(
            summary(2, 4, 1).describe("photos"),
            "Saved 2 new photos. You already had 4. 1 could not be saved."
        );
        assert_eq!(summary(0, 0, 3).describe("photos"), "3 could not be saved.");
    }

    /// A made-up site on this computer: first a question, then photos that load in parts.
    fn made_up_site() -> u16 {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in server.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 4096];
                let size = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..size]).into_owned();
                let path = request.split(' ').nth(1).unwrap_or("/").to_owned();
                let (status, kind, body) = if path.starts_with("/photo/") {
                    let number = path.bytes().map(u32::from).sum::<u32>() as u8;
                    let mut bytes = std::io::Cursor::new(Vec::new());
                    image::RgbImage::from_pixel(8, 8, image::Rgb([number; 3]))
                        .write_to(&mut bytes, image::ImageFormat::Png)
                        .unwrap();
                    ("200 OK", "image/png", bytes.into_inner())
                } else if path == "/profile" {
                    let body = "<title>Just a moment...</title><script>\
                        setTimeout(() => location = '/profile?person', 2500)</script>";
                    ("403 Forbidden", "text/html", body.into())
                } else if path == "/profile?person" {
                    let body = format!(
                        "<title>Fixture</title><div id=a></div><button>Load more</button><script>\
                         let n = 0; const add = () => {{ if (n < 9) for (let i = 0; i < 3; i++) \
                         a.innerHTML += `<img src=\"http://127.0.0.1:{port}/photo/${{n++}}.png?w=10\">` }};\
                         add(); document.querySelector('button').onclick = add;</script>"
                    );
                    ("200 OK", "text/html", body.into_bytes())
                } else {
                    ("404 Not Found", "text/plain", Vec::new())
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        port
    }

    #[test]
    #[ignore = "opens a browser window on a made-up site on this computer"]
    fn live_window_saves_every_photo_once() {
        let port = made_up_site();
        let folder = tempfile::tempdir().unwrap();
        let target = folder.path().join("Fixture");
        let run = |cancel: &AtomicBool| {
            let asked = std::cell::Cell::new(false);
            let result = save(
                "Fixture",
                &format!("http://127.0.0.1:{port}/profile"),
                &format!(r"http://127\.0\.0\.1:{port}/photo/\d+\.png"),
                &target,
                cancel,
                &AtomicBool::new(false),
                &|step| {
                    if matches!(step, Step::NeedsPerson) {
                        asked.set(true);
                    }
                },
            )
            .unwrap();
            assert!(asked.get(), "the question was not noticed");
            result
        };
        let first = run(&AtomicBool::new(false));
        assert_eq!((first.new, first.already, first.failed), (9, 0, 0));
        let second = run(&AtomicBool::new(false));
        assert_eq!((second.new, second.already, second.failed), (0, 9, 0));
        let list = std::fs::read_to_string(target.join("All photos.html")).unwrap();
        assert_eq!(list.matches("<figure>").count(), 9);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 10);
    }
}
