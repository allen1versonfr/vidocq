//! Saves one picture from a video on the web, at a moment the user gives.
//!
//! yt-dlp downloads a few seconds around the moment and ffmpeg takes the picture out of them.
//! Both are programs of their own that have to be on the computer.

use std::{
    io::Read,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{app_log, clips, clock, media, picture, worker};

const FOLDER: &str = "_video";
const MANIFEST: &str = "manifest.json";
/// Seconds to download before and after the moment.
const BEFORE: f64 = 1.0;
const AFTER: f64 = 3.0;
/// Clips are often a few frames longer than asked for.
const SLACK: f64 = 0.25;
/// Up to this many seconds a whole video is downloaded when a part can't be.
const SHORT: f64 = 60.0 * 60.0;
/// A few seconds never take this much, so the site is sending the whole video.
const LARGEST_PART: u64 = 200 * 1024 * 1024;
const LARGEST_TIME: f64 = 100.0 * 3600.0;
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(600);
const PICTURE_LIMIT: Duration = Duration::from_secs(60);
const FORMAT: &str = "bv*[height<=1080][ext=mp4]/bv*[height<=1080]/b";

pub(crate) const STOPPED: &str = "You stopped it";
const UNSURE: &str = "Vidocq can't tell which part of the video the site sent, so it saved nothing";
/// What comes after this can name the video.
pub(crate) const SAYS: &str = " yt-dlp says: ";

/// Where the programs can be when PATH doesn't name them, inside %LOCALAPPDATA%. A part that
/// ends with * stands for every folder that starts like that.
const YT_DLP_PLACES: [&str; 2] = [
    r"Programs\Python\Python*\Scripts",
    r"Microsoft\WinGet\Links",
];
const FFMPEG_PLACES: [&str; 2] = [r"hermes\tools\ffmpeg*\bin", r"Microsoft\WinGet\Links"];

/// Reads "SS", "MM:SS" or "HH:MM:SS" as seconds. The seconds can have decimals.
pub fn parse_time(text: &str) -> Result<f64, String> {
    const WRONG: &str = "Type the time as 48:40 or 1:02:03. Decimals such as 48:40.5 work too";
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let text = text.trim();
    if text.is_empty() {
        return Err("Type the time in the video first, such as 48:40".into());
    }
    let parts: Vec<&str> = text.split(':').map(str::trim).collect();
    if parts.len() > 3 {
        return Err(WRONG.into());
    }
    let mut total = 0.0;
    for (index, part) in parts.iter().enumerate() {
        let valid = match part.split_once('.') {
            Some((whole, decimals)) => {
                index + 1 == parts.len() && digits(whole) && digits(decimals)
            }
            None => digits(part),
        };
        let number: f64 = part.parse().ok().filter(|_| valid).ok_or(WRONG)?;
        // Only the first part can be 60 or more, as in 90:00.
        if index > 0 && number >= 60.0 {
            return Err("Minutes and seconds after a colon must be below 60".into());
        }
        total = total * 60.0 + number;
    }
    if total >= LARGEST_TIME {
        return Err("That time is too long for a video".into());
    }
    Ok(total)
}

/// Hours, minutes, seconds and thousandths.
fn split(seconds: f64) -> (u64, u64, u64, u64) {
    let all = (seconds * 1000.0).round() as u64;
    (
        all / 3_600_000,
        all / 60_000 % 60,
        all / 1000 % 60,
        all % 1000,
    )
}

/// The time as it is read, such as "0:48:40.500".
pub fn time_text(seconds: f64) -> String {
    let (hours, minutes, seconds, rest) = split(seconds);
    let text = format!("{hours}:{minutes:02}:{seconds:02}");
    if rest == 0 {
        text
    } else {
        format!("{text}.{rest:03}")
    }
}

/// The time in a file name: "004840", or "004840-500" with a part of a second.
fn stamp(seconds: f64) -> String {
    let (hours, minutes, seconds, rest) = split(seconds);
    let text = format!("{hours:02}{minutes:02}{seconds:02}");
    if rest == 0 {
        text
    } else {
        format!("{text}-{rest:03}")
    }
}

/// The part of the video to download, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Window {
    start: f64,
    end: f64,
}

impl Window {
    fn around(seconds: f64) -> Self {
        Self {
            start: (seconds - BEFORE).max(0.0),
            end: seconds + AFTER,
        }
    }

    fn argument(self) -> String {
        format!("*{:.3}-{:.3}", self.start, self.end)
    }
}

/// How far into the downloaded clip the moment is.
///
/// Some kinds of video can only be cut at certain pictures. Their clip starts earlier than
/// asked for and is longer by just as much.
fn offset(seconds: f64, window: Window, clip: f64, total: Option<f64>) -> Result<f64, String> {
    let end = total.map_or(window.end, |total| window.end.min(total));
    let extra = clip - (end - window.start);
    let inside = seconds - window.start;
    if extra <= SLACK {
        return Ok(inside);
    }
    // Without the length, a clip from the very end looks the same as one that starts early.
    if total.is_none() || extra > window.start + SLACK {
        return Err(UNSURE.into());
    }
    Ok(inside + extra)
}

fn too_late(seconds: f64, total: f64) -> String {
    format!(
        "The video is only {} long, so it has no picture at {}",
        time_text(total.floor()),
        time_text(seconds)
    )
}

/// The first length that ffmpeg names, in seconds.
fn length(text: &str) -> Option<f64> {
    let (_, rest) = text.split_once("Duration: ")?;
    parse_time(rest.split(',').next()?).ok()
}

struct Tools {
    yt_dlp: PathBuf,
    ffmpeg: PathBuf,
}

/// The folders that fit a place such as `hermes\tools\ffmpeg*\bin`.
fn expand(base: &Path, place: &str) -> Vec<PathBuf> {
    let mut found = vec![base.to_owned()];
    for part in place.split('\\') {
        found = match part.strip_suffix('*') {
            None => found.iter().map(|folder| folder.join(part)).collect(),
            Some(start) => {
                let mut inside: Vec<PathBuf> = found
                    .iter()
                    .filter_map(|folder| std::fs::read_dir(folder).ok())
                    .flat_map(|entries| entries.flatten())
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with(start))
                    .map(|entry| entry.path())
                    .collect();
                inside.sort();
                inside
            }
        };
    }
    found
}

fn find(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    folders
        .iter()
        // A place that depends on the current folder could hold anything.
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(&file))
        .find(|path| path.is_file())
}

/// PATH first, then the folder next to another program, then the known places. `data` is
/// %LOCALAPPDATA%.
fn folders(
    path: &[PathBuf],
    beside: Option<&Path>,
    data: Option<&Path>,
    places: &[&str],
) -> Vec<PathBuf> {
    let mut folders = path.to_vec();
    folders.extend(beside.map(Path::to_owned));
    if let Some(data) = data {
        folders.extend(places.iter().flat_map(|place| expand(data, place)));
    }
    folders
}

fn missing(name: &str, places: &[&str], also: &str) -> String {
    let places: Vec<_> = places
        .iter()
        .map(|place| format!(r"%LOCALAPPDATA%\{place}"))
        .collect();
    format!(
        "{name} is missing on this computer. Vidocq looked in the folders of PATH{also}, {}",
        places.join(" and ")
    )
}

fn find_yt_dlp(path: &[PathBuf], data: Option<&Path>) -> Result<PathBuf, String> {
    find("yt-dlp", &folders(path, None, data, &YT_DLP_PLACES))
        .ok_or_else(|| missing("yt-dlp", &YT_DLP_PLACES, ""))
}

fn find_tools(path: &[PathBuf], data: Option<&Path>) -> Result<Tools, String> {
    let yt_dlp = find_yt_dlp(path, data);
    let beside = yt_dlp.as_deref().ok().and_then(Path::parent);
    let ffmpeg = find("ffmpeg", &folders(path, beside, data, &FFMPEG_PLACES)).ok_or_else(|| {
        let also = beside.map_or("", |_| ", next to yt-dlp");
        missing("ffmpeg", &FFMPEG_PLACES, also)
    });
    match (yt_dlp, ffmpeg) {
        (Ok(yt_dlp), Ok(ffmpeg)) => Ok(Tools { yt_dlp, ffmpeg }),
        (Err(first), Err(second)) => Err(format!("{first}. {second}")),
        (Err(problem), _) | (_, Err(problem)) => Err(problem),
    }
}

/// The folders of PATH, and %LOCALAPPDATA%.
fn places() -> (Vec<PathBuf>, Option<PathBuf>) {
    let path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    (path, std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
}

fn tools() -> Result<Tools, String> {
    let (path, data) = places();
    find_tools(&path, data.as_deref())
}

pub(crate) fn yt_dlp() -> Result<PathBuf, String> {
    let (path, data) = places();
    find_yt_dlp(&path, data.as_deref())
}

/// What a program wrote, and whether it ended well.
pub(crate) struct Output {
    pub(crate) good: bool,
    out: String,
    pub(crate) err: String,
}

type Collected = Arc<Mutex<Vec<u8>>>;

/// Collects what a program writes, so that it never has to wait for Vidocq.
fn collect(mut from: impl Read + Send + 'static) -> (Collected, thread::JoinHandle<()>) {
    let all = Collected::default();
    let into = Arc::clone(&all);
    let reader = thread::spawn(move || {
        let mut part = [0; 4096];
        while let Ok(count @ 1..) = from.read(&mut part) {
            into.lock().unwrap().extend_from_slice(&part[..count]);
        }
    });
    (all, reader)
}

/// Runs a program without a window. `check` sees what it wrote so far and can end it.
pub(crate) fn run(
    command: &mut Command,
    limit: Duration,
    cancel: &AtomicBool,
    check: &mut dyn FnMut(&str) -> Result<(), String>,
) -> Result<Output, String> {
    let mut child = command
        .creation_flags(worker::HIDDEN)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("A program Vidocq needs could not be started ({error})"))?;
    let (out, out_reader) = collect(child.stdout.take().unwrap());
    let (err, err_reader) = collect(child.stderr.take().unwrap());
    let text = |bytes: &Collected| String::from_utf8_lossy(&bytes.lock().unwrap()).into_owned();
    let started = Instant::now();
    let good = loop {
        let problem = match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Err(error) => Some(format!("A program Vidocq needs was lost ({error})")),
            Ok(None) if cancel.load(Ordering::Relaxed) => Some(STOPPED.into()),
            Ok(None) if started.elapsed() >= limit => Some(format!(
                "It took longer than {} seconds, so Vidocq gave up",
                limit.as_secs()
            )),
            Ok(None) => check(&text(&out)).err(),
        };
        if let Some(problem) = problem {
            worker::kill_tree(&mut child);
            return Err(problem);
        }
        thread::sleep(Duration::from_millis(100));
    };
    let _ = out_reader.join();
    let _ = err_reader.join();
    Ok(Output {
        good,
        out: text(&out),
        err: text(&err),
    })
}

/// What yt-dlp knows about the video. Not every site gives all of it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Info {
    id: String,
    title: String,
    seconds: Option<f64>,
    live: bool,
}

/// Finds the line with the details between yt-dlp's other lines.
fn info(out: &str) -> Option<Info> {
    let details: Value = out
        .lines()
        .filter(|line| line.starts_with('{'))
        .find_map(|line| serde_json::from_str(line).ok())?;
    let text = |key: &str| details[key].as_str().unwrap_or_default().trim().to_owned();
    Some(Info {
        id: text("id"),
        title: text("title"),
        seconds: details["duration"].as_f64().filter(|length| *length > 0.0),
        live: details["live_status"] == "is_live",
    })
}

/// yt-dlp's own reason, without its advice on reporting bugs.
pub(crate) fn reason(err: &str) -> String {
    let line = err
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("ERROR: "));
    let Some(line) = line else {
        return "The video could not be downloaded".into();
    };
    let line = ["; please report", " (caused by"]
        .iter()
        .fold(line, |line, end| line.split(end).next().unwrap_or(line));
    let line: String = line.chars().take(200).collect();
    format!(
        "The video could not be downloaded.{SAYS}{}",
        line.trim().trim_end_matches('.')
    )
}

/// How much is in a folder that is being filled.
fn size(folder: &Path) -> u64 {
    std::fs::read_dir(folder)
        .into_iter()
        .flat_map(|entries| entries.flatten())
        // Asking the file itself, because the folder's list lags behind.
        .filter_map(|entry| std::fs::metadata(entry.path()).ok())
        .map(|about| about.len())
        .sum()
}

/// Why one way of getting the picture didn't work.
#[derive(Debug)]
struct Failed {
    why: String,
    /// The details, when another way could still work.
    info: Option<Info>,
}

impl From<String> for Failed {
    fn from(why: String) -> Self {
        Self { why, info: None }
    }
}

/// Everything that one search for a picture needs.
struct Work<'a> {
    tools: &'a Tools,
    url: &'a Url,
    seconds: f64,
    cancel: &'a AtomicBool,
    tell: &'a dyn Fn(Step),
}

impl Work<'_> {
    /// Stops a download that can't give the picture.
    fn fits(&self, info: &Info) -> Result<(), String> {
        if info.live {
            return Err("This is still live. Try again when the stream is over".into());
        }
        match info.seconds {
            // Sites round the length, so leave a second.
            Some(total) if self.seconds >= total + 1.0 => Err(too_late(self.seconds, total)),
            _ => Ok(()),
        }
    }

    /// Downloads a part of the video, or all of it, and takes the picture.
    fn attempt(&self, folder: &Path, window: Option<Window>) -> Result<(Info, Vec<u8>), Failed> {
        std::fs::create_dir(folder)
            .map_err(|error| format!("The folder for the download could not be made ({error})"))?;
        let mut command = Command::new(&self.tools.yt_dlp);
        command
            .current_dir(folder)
            .env("PYTHONUTF8", "1")
            // The user's own settings could save the file somewhere else.
            .args(["--ignore-config", "--no-warnings"])
            // Some links are lists. Only the first video of one is used.
            .args(["--no-playlist", "--playlist-items", "1"])
            // Printing alone would make it quiet and hide the length that ffmpeg reads.
            .args(["--no-simulate", "--no-quiet"])
            .args(["--print", "video:%(.{id,title,duration,live_status})j"])
            .args(["-f", FORMAT, "-o", "clip.%(ext)s"])
            .arg("--ffmpeg-location")
            .arg(&self.tools.ffmpeg);
        if let Some(window) = window {
            command.args(["--download-sections", &window.argument()]);
        }
        command.args(["--", self.url.as_str()]);

        let mut known = None;
        let mut hopeless = false;
        let mut told = String::new();
        let result = run(&mut command, DOWNLOAD_LIMIT, self.cancel, &mut |out| {
            if known.is_none() {
                known = info(out);
                if let Some(info) = &known {
                    self.fits(info).inspect_err(|_| hopeless = true)?;
                }
            }
            let bytes = size(folder);
            if window.is_some() && bytes > LARGEST_PART {
                return Err("The site sends the whole video instead of a part".into());
            }
            if bytes > 0 {
                let line = format!("Downloading {:.1} MB…", bytes as f64 / 1_000_000.0);
                if line != told {
                    told.clone_from(&line);
                    (self.tell)(Step::Line(line));
                }
            }
            Ok(())
        });
        let output = match result {
            Ok(output) => output,
            Err(why) => {
                let info = known.filter(|_| !hopeless);
                return Err(Failed { why, info });
            }
        };
        // A quick download can end before its details were looked at.
        let info = info(&output.out);
        if let Some(info) = &info {
            self.fits(info)?;
        }
        let failed = |why| Failed {
            why,
            info: info.clone(),
        };
        let clip = std::fs::read_dir(folder)
            .into_iter()
            .flat_map(|entries| entries.flatten())
            .map(|entry| entry.path())
            .find(|path| {
                path.extension()
                    .is_none_or(|end| end != "part" && end != "ytdl")
            });
        let Some(clip) = clip.filter(|_| output.good) else {
            return Err(failed(reason(&output.err)));
        };

        (self.tell)(Step::Line("Taking the frame…".into()));
        // Only ffmpeg can cut out a part. Without it yt-dlp quietly loads the whole video.
        let cut = window.filter(|_| output.err.contains("Input #0"));
        let at = match cut {
            None => self.seconds,
            Some(window) => {
                let total = length(&output.err).or(info.as_ref().and_then(|info| info.seconds));
                if let Some(total) = total.filter(|total| self.seconds >= *total) {
                    return Err(too_late(self.seconds, total).into());
                }
                // Without a file to write, ffmpeg only describes the clip and reports an error.
                let mut ask = Command::new(&self.tools.ffmpeg);
                ask.args(["-hide_banner", "-nostdin", "-i"]).arg(&clip);
                let about = run(&mut ask, PICTURE_LIMIT, self.cancel, &mut |_| Ok(()))?;
                let clip = length(&about.err).ok_or_else(|| failed(UNSURE.into()))?;
                offset(self.seconds, window, clip, total).map_err(failed)?
            }
        };
        let frame = folder.join("frame.jpg");
        let mut take = Command::new(&self.tools.ffmpeg);
        take.args(["-hide_banner", "-nostdin", "-y", "-ss", &format!("{at:.3}")])
            .arg("-i")
            .arg(&clip)
            .args(["-map", "0:v:0", "-frames:v", "1", "-q:v", "2"])
            .arg(&frame);
        run(&mut take, PICTURE_LIMIT, self.cancel, &mut |_| Ok(()))?;
        let bytes = std::fs::read(&frame)
            .ok()
            .filter(|bytes| media::ending(bytes) == Some("jpg"))
            .ok_or_else(|| {
                failed(format!(
                    "ffmpeg found no picture at {}. The video may end before that",
                    time_text(self.seconds)
                ))
            })?;
        Ok((info.unwrap_or_default(), bytes))
    }

    /// Tries a few seconds first, then the whole video if it is short.
    fn picture(&self, temp: &Path) -> Result<(Info, Vec<u8>), String> {
        let failed = match self.attempt(&temp.join("part"), Some(Window::around(self.seconds))) {
            Ok(found) => return Ok(found),
            Err(failed) => failed,
        };
        if self.cancel.load(Ordering::Relaxed) {
            return Err(STOPPED.into());
        }
        let Some(info) = failed.info else {
            return Err(failed.why);
        };
        match info.seconds {
            Some(total) if total <= SHORT => {}
            Some(_) => {
                return Err(format!(
                    "{}. The whole video is longer than 60 minutes, so Vidocq didn't download it",
                    failed.why
                ));
            }
            None => {
                return Err(format!(
                    "{}. The site doesn't say how long the whole video is, so Vidocq didn't download it",
                    failed.why
                ));
            }
        }
        app_log::note("Video frame: a part didn't work, trying the whole video");
        (self.tell)(Step::Line("Downloading the whole video…".into()));
        self.attempt(&temp.join("whole"), None)
            .map_err(|failed| failed.why)
    }
}

/// What is known about a saved frame.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
struct Entry {
    video_url: String,
    video_id: String,
    title: String,
    /// The moment in the video.
    seconds: f64,
    time: String,
    /// UTC.
    fetched_at: String,
    file: String,
    sha256: String,
    /// The look fingerprint. Empty for a blank picture, which has none.
    look: String,
}

impl Entry {
    /// One video can have several addresses, and sites can use the same numbers.
    fn same_video(&self, url: &str, id: &str) -> bool {
        self.video_url == url || !id.is_empty() && self.video_id == id
    }
}

/// The file for this frame. Another video with the same title keeps its own file.
fn file_name(entries: &[Entry], url: &str, info: &Info, seconds: f64) -> String {
    let named = |name: &str| format!("{}-{}.jpg", media::safe_name(name), stamp(seconds));
    let name = [&info.title, &info.id]
        .into_iter()
        .find(|name| !name.is_empty())
        .map_or("video", String::as_str);
    let file = named(name);
    let taken = entries
        .iter()
        .any(|entry| entry.file.eq_ignore_ascii_case(&file) && !entry.same_video(url, &info.id));
    if !taken {
        return file;
    }
    let code = format!("{:x}", Sha256::digest(url.as_bytes()));
    // The code goes first, because long names are cut off at the end.
    named(&format!("{} {name}", &code[..8]))
}

/// The saved frame.
#[derive(Debug)]
pub struct Saved {
    pub path: PathBuf,
    pub title: String,
    pub time: String,
    /// Size and pixels of a smaller copy, for showing it on screen.
    pub small: Option<([usize; 2], Vec<u8>)>,
}

fn store(
    folder: &Path,
    url: &str,
    info: &Info,
    seconds: f64,
    bytes: &[u8],
) -> Result<Saved, String> {
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("The folder could not be made ({error})"))?;
    let mut entries: Vec<Entry> = clips::read_list(folder, MANIFEST);
    let entry = Entry {
        video_url: url.to_owned(),
        video_id: info.id.clone(),
        title: info.title.clone(),
        seconds,
        time: time_text(seconds),
        fetched_at: clock::now(),
        file: file_name(&entries, url, info, seconds),
        sha256: format!("{:x}", Sha256::digest(bytes)),
        look: picture::look(bytes).unwrap_or_default(),
    };
    media::write(folder, &entry.file, bytes)?;
    let saved = Saved {
        path: folder.join(&entry.file),
        title: entry.title.clone(),
        time: entry.time.clone(),
        small: picture::decode(bytes).map(|picture| {
            let small = picture.thumbnail(640, 480).to_rgba8();
            let size = [small.width() as usize, small.height() as usize];
            (size, small.into_raw())
        }),
    };
    entries.retain(|old| old.file != entry.file);
    entries.push(entry);
    clips::write_list(folder, MANIFEST, &entries)?;
    Ok(saved)
}

/// Removes the downloads. Windows can hold on to a file for a moment after its program ended.
pub(crate) fn clear(temp: &Path) {
    for _ in 0..20 {
        if std::fs::remove_dir_all(temp).is_ok() || !temp.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    app_log::note("Video: the temporary files could not be removed");
}

/// Gets the picture at this moment and saves it in the folder.
fn grab(
    url: &Url,
    seconds: f64,
    folder: &Path,
    cancel: &AtomicBool,
    tell: &dyn Fn(Step),
) -> Result<Saved, String> {
    let tools = tools()?;
    let temp = tempfile::Builder::new()
        .prefix("vidocq-video-")
        .tempdir()
        .map_err(|error| format!("The folder for the download could not be made ({error})"))?;
    let work = Work {
        tools: &tools,
        url,
        seconds,
        cancel,
        tell,
    };
    let result = work.picture(temp.path());
    clear(temp.path());
    let (info, bytes) = result?;
    if cancel.load(Ordering::Relaxed) {
        return Err(STOPPED.into());
    }
    store(folder, url.as_str(), &info, seconds, &bytes)
}

pub enum Step {
    /// What it is doing now.
    Line(String),
    Done(Result<Saved, String>),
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

/// The log must not name the video, and yt-dlp's own words can.
fn write_down(step: &Step) {
    match step {
        Step::Line(_) => {}
        Step::Done(Ok(_)) => app_log::note("Video frame saved"),
        Step::Done(Err(problem)) => {
            let ours = problem.split(SAYS).next().unwrap_or_default();
            app_log::note(format!("Video frame ended: {ours}"));
        }
    }
}

/// Saves the frame in the background. `root` is the folder of all pictures.
pub fn start(url: Url, seconds: f64, root: PathBuf, repaint: impl Fn() + Send + 'static) -> Run {
    let (sender, steps) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    thread::spawn(move || {
        let tell = |step| {
            write_down(&step);
            let _ = sender.send(step);
            repaint();
        };
        let result = grab(&url, seconds, &root.join(FOLDER), &stop, &tell);
        tell(Step::Done(result));
    });
    Run { steps, cancel }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_the_way_people_write_them() {
        for (text, expected) in [
            ("0", 0.0),
            ("7.25", 7.25),
            ("2920", 2920.0),
            ("48:40", 2920.0),
            (" 48:40.5 ", 2920.5),
            ("90:00", 5400.0),
            ("1:02:03.5", 3723.5),
            ("01:02:03", 3723.0),
            ("1 : 02", 62.0),
        ] {
            assert_eq!(parse_time(text), Ok(expected), "{text}");
        }
        for text in [
            "",
            "  ",
            "abc",
            "-5",
            "+5",
            "1e3",
            "inf",
            "NaN",
            ".5",
            "5.",
            "1:",
            ":30",
            "1:60",
            "1:75:00",
            "1.5:00",
            "1:2:3:4",
            "48,5",
            "48m40s",
            "999999999",
        ] {
            assert!(parse_time(text).is_err(), "{text}");
        }
    }

    #[test]
    fn times_are_written_for_people_and_for_files() {
        assert_eq!(time_text(2920.0), "0:48:40");
        assert_eq!(time_text(3723.5), "1:02:03.500");
        assert_eq!(stamp(2920.0), "004840");
        assert_eq!(stamp(3723.5), "010203-500");
        // Rounding must not give a second 60.
        assert_eq!(stamp(59.9999), "000100");
    }

    #[test]
    fn the_window_starts_a_second_early_but_never_before_the_video() {
        let window = Window::around(2920.0);
        assert_eq!(window.argument(), "*2919.000-2923.000");
        assert_eq!(offset(2920.0, window, 4.02, Some(6000.0)), Ok(1.0));
        assert_eq!(offset(2920.0, window, 4.0, None), Ok(1.0));

        let window = Window::around(0.5);
        assert_eq!(window.argument(), "*0.000-3.500");
        assert_eq!(offset(0.5, window, 3.5, Some(60.0)), Ok(0.5));
    }

    #[test]
    fn a_clip_that_starts_too_early_moves_the_moment() {
        // A webm that could only be cut at 600: 8.5 seconds instead of 4.
        let window = Window::around(605.5);
        assert_eq!(offset(605.5, window, 8.5, Some(700.0)), Ok(5.5));
        // The same near the end, where the video stops before the window does.
        let window = Window::around(698.5);
        assert_eq!(offset(698.5, window, 4.0, Some(700.0)), Ok(2.5));
        assert_eq!(offset(698.5, window, 2.5, Some(700.0)), Ok(1.0));
    }

    #[test]
    fn a_clip_that_cannot_be_placed_is_refused() {
        let window = Window::around(605.5);
        assert!(offset(605.5, window, 8.5, None).is_err());
        assert!(offset(605.5, window, 700.0, Some(700.0)).is_err());
    }

    #[test]
    fn the_first_length_that_ffmpeg_names_is_read() {
        let text = "Input #0, mov\n  Duration: 00:20:00.50, start: 0.0\n  Duration: 00:00:04.00,";
        assert_eq!(length(text), Some(1200.5));
        assert_eq!(length("  Duration: N/A, start: 0.0"), None);
        assert_eq!(length(""), None);
    }

    #[test]
    fn details_are_found_between_other_lines() {
        let out = "[info] a: Downloading 1 format(s)\n\
            {\"id\": \"a\", \"title\": \" Caf\\u00e9 \", \"duration\": 19, \"live_status\": \"not_live\"}\n\
            [download] 100%";
        let expected = Info {
            id: "a".into(),
            title: "Café".into(),
            seconds: Some(19.0),
            live: false,
        };
        assert_eq!(info(out), Some(expected));
        let bare = info(r#"{"id": "a", "live_status": "is_live"}"#).unwrap();
        assert_eq!((bare.seconds, bare.live), (None, true));
        assert_eq!(info("[download] 100%"), None);
        // Half a line, while yt-dlp is still writing it.
        assert_eq!(info("{\"id\": \"a\", \"ti"), None);
    }

    #[test]
    fn reasons_are_short() {
        assert_eq!(
            reason(
                "frame= 1\nERROR: [site] a: Video unavailable. (caused by <X>); please report it\n"
            ),
            "The video could not be downloaded. yt-dlp says: [site] a: Video unavailable"
        );
        assert_eq!(reason("noise"), "The video could not be downloaded");
    }

    fn about(id: &str, title: &str) -> Info {
        Info {
            id: id.into(),
            title: title.into(),
            ..Info::default()
        }
    }

    const PAGE: &str = "https://example.org/watch?v=1";

    #[test]
    fn files_are_named_after_the_video_and_the_time() {
        let name = |info: &Info| file_name(&[], PAGE, info, 2920.0);
        assert_eq!(name(&about("1", "Graduation")), "Graduation-004840.jpg");
        assert_eq!(name(&about("1", "")), "1-004840.jpg");
        assert_eq!(name(&about("", "")), "video-004840.jpg");
        let safe = name(&about("1", r"..\up: a/b?"));
        assert!(!safe.contains(['/', '\\', ':', '?']), "{safe}");
        assert!(safe.ends_with("-004840.jpg"), "{safe}");
    }

    #[test]
    fn the_manifest_is_read_back() {
        let root = tempfile::tempdir().unwrap();
        let bytes = picture::drawing(1, 200, image::ImageFormat::Jpeg);
        let info = about("1", "Graduation");
        let saved = store(root.path(), PAGE, &info, 2920.0, &bytes).unwrap();
        assert_eq!(saved.path, root.path().join("Graduation-004840.jpg"));
        assert_eq!(std::fs::read(&saved.path).unwrap(), bytes);
        assert!(saved.small.is_some());

        let entries: Vec<Entry> = clips::read_list(root.path(), MANIFEST);
        assert_eq!(
            entries,
            [Entry {
                video_url: PAGE.into(),
                video_id: "1".into(),
                title: "Graduation".into(),
                seconds: 2920.0,
                time: "0:48:40".into(),
                fetched_at: entries[0].fetched_at.clone(),
                file: "Graduation-004840.jpg".into(),
                sha256: format!("{:x}", Sha256::digest(&bytes)),
                look: picture::look(&bytes).unwrap(),
            }]
        );

        // The same moment again replaces its entry, another one is added.
        store(root.path(), PAGE, &info, 2920.0, &bytes).unwrap();
        store(root.path(), PAGE, &info, 2921.0, &bytes).unwrap();
        assert_eq!(clips::read_list::<Entry>(root.path(), MANIFEST).len(), 2);
        // Two pictures and the manifest, and no half-written files.
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 3);
    }

    #[test]
    fn videos_with_the_same_title_keep_their_own_files() {
        let root = tempfile::tempdir().unwrap();
        let bytes = picture::drawing(1, 200, image::ImageFormat::Jpeg);
        let keep = |url: &str, id: &str| {
            store(root.path(), url, &about(id, "Graduation"), 5.0, &bytes)
                .unwrap()
                .path
        };
        let first = keep(PAGE, "1");
        assert_eq!(keep("https://example.org/short/1", "1"), first);
        let other = keep("https://example.org/watch?v=2", "2");
        assert_ne!(other, first);
        assert_eq!(keep("https://example.org/watch?v=2", "2"), other);
    }

    /// Makes an empty program in this folder.
    fn program(folder: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(folder).unwrap();
        let path = folder.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&path, "").unwrap();
        path
    }

    #[test]
    fn programs_are_found_on_path_first_and_then_in_known_places() {
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("data");
        let bin = base.path().join("bin");
        let scripts = data.join(r"Programs\Python\Python312\Scripts");
        let listed = program(&scripts, "yt-dlp");
        let kept = program(
            &data.join(r"hermes\tools\ffmpeg-9.0.1-win32-x64\bin"),
            "ffmpeg",
        );
        let path = [PathBuf::from("."), bin.clone()];

        let tools = find_tools(&path, Some(&data)).unwrap();
        assert_eq!((tools.yt_dlp, tools.ffmpeg), (listed, kept));

        // Next to yt-dlp comes before the other places, and PATH before everything.
        let beside = program(&scripts, "ffmpeg");
        assert_eq!(find_tools(&path, Some(&data)).unwrap().ffmpeg, beside);
        let first = program(&bin, "ffmpeg");
        assert_eq!(find_tools(&path, Some(&data)).unwrap().ffmpeg, first);
    }

    #[test]
    fn missing_programs_are_named_with_the_places() {
        let base = tempfile::tempdir().unwrap();
        let problem = find_tools(&[], Some(base.path())).err().unwrap();
        for part in [
            "yt-dlp is missing",
            "ffmpeg is missing",
            "PATH",
            r"hermes\tools",
        ] {
            assert!(problem.contains(part), "{problem}");
        }
        let bin = base.path().join("bin");
        program(&bin, "yt-dlp");
        let problem = find_tools(&[bin], Some(base.path())).err().unwrap();
        assert!(!problem.contains("yt-dlp is missing"), "{problem}");
        assert!(problem.contains("next to yt-dlp"), "{problem}");
    }

    /// Downloads for real. Set VIDOCQ_VIDEO_URL and VIDOCQ_VIDEO_TIME, and VIDOCQ_VIDEO_FOLDER
    /// to keep the picture.
    #[test]
    #[ignore = "needs yt-dlp, ffmpeg and a video"]
    fn live_frame() {
        let setting = |name: &str| std::env::var(name).ok();
        let url = Url::parse(&setting("VIDOCQ_VIDEO_URL").unwrap()).unwrap();
        let seconds = parse_time(&setting("VIDOCQ_VIDEO_TIME").unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let folder =
            setting("VIDOCQ_VIDEO_FOLDER").map_or_else(|| temp.path().to_owned(), PathBuf::from);
        let tell = |step| {
            if let Step::Line(line) = step {
                println!("{line}");
            }
        };
        let saved = grab(&url, seconds, &folder, &AtomicBool::new(false), &tell).unwrap();
        println!(
            "{} | {} | {}",
            saved.title,
            saved.time,
            saved.path.display()
        );
    }

    /// Stops a real download after two seconds. The video must take longer than that.
    #[test]
    #[ignore = "needs yt-dlp, ffmpeg and a slow video"]
    fn live_stop() {
        let url = Url::parse(&std::env::var("VIDOCQ_VIDEO_URL").unwrap()).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_secs(2));
                cancel.store(true, Ordering::Relaxed);
            });
            let problem = grab(&url, 5.0, folder.path(), &cancel, &|_| {}).unwrap_err();
            assert_eq!(problem, STOPPED);
        });
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }
}
