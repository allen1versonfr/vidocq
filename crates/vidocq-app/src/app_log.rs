//! What Vidocq did, step by step, to copy and paste when something goes wrong.
//!
//! It stays on this computer. It says which sites and files gave trouble, but never who
//! or what was looked up.

use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use engine::activity;

use crate::clock;

/// Lines that are kept.
const LINES: usize = 3_000;
/// The file starts over with the newest lines when it gets this big.
const LARGEST: u64 = 2 * 1024 * 1024;
/// A pasted text can only be so long.
const COPIED: usize = 60_000;
const FROZEN: Duration = Duration::from_secs(3);

struct Log {
    path: Option<PathBuf>,
    file: Option<File>,
    size: u64,
    lines: VecDeque<String>,
    /// The user's own folder, which carries their name.
    home: Option<String>,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);
/// The page that is being drawn, and since when.
static DRAWING: Mutex<Option<(&'static str, Instant)>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|broken| broken.into_inner())
}

impl Log {
    fn open(folder: Option<&Path>, home: Option<String>) -> Self {
        let path = folder.map(|folder| folder.join("log.txt"));
        let old = path.as_ref().and_then(|path| fs::read(path).ok());
        let old = String::from_utf8_lossy(&old.unwrap_or_default()).into_owned();
        // The last lines before a crash are the ones that matter, so they stay.
        let mut lines: VecDeque<_> = old.lines().map(str::to_owned).collect();
        lines.drain(..lines.len().saturating_sub(LINES));
        let mut log = Self {
            path,
            file: None,
            size: 0,
            lines,
            home,
        };
        log.rewrite();
        log
    }

    fn rewrite(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        let mut text = String::new();
        for line in &self.lines {
            text += line;
            text.push('\n');
        }
        self.size = text.len() as u64;
        self.file = fs::write(path, text)
            .and_then(|()| OpenOptions::new().append(true).open(path))
            .ok();
    }

    fn add(&mut self, line: &str) {
        let mut line = line.replace(['\r', '\n'], " ");
        if let Some(home) = &self.home {
            line = line.replace(home, "~");
        }
        let line = format!("{} {line}", clock::now());
        // Written right away: a crash leaves no time for it.
        if let Some(file) = &mut self.file {
            let _ = writeln!(file, "{line}");
            self.size += line.len() as u64 + 1;
        }
        self.lines.push_back(line);
        if self.lines.len() > LINES {
            self.lines.pop_front();
        }
        if self.size > LARGEST {
            // Leave room, or it would start over at every line.
            let mut kept = 0;
            let newest = self.lines.iter().rev().take_while(|line| {
                kept += line.len() as u64 + 1;
                kept < LARGEST / 2
            });
            let newest = newest.count();
            self.lines.drain(..self.lines.len() - newest);
            self.rewrite();
        }
    }

    /// The newest lines that fit.
    fn newest(&self, most: usize) -> String {
        let mut size = 0;
        let count = self
            .lines
            .iter()
            .rev()
            .take_while(|line| {
                size += line.len() + 1;
                size <= most
            })
            .count();
        let lines: Vec<_> = self.lines.range(self.lines.len() - count..).collect();
        lines
            .iter()
            .map(|line| line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Adds a line. Never pass on who or what was looked up.
pub fn note(line: impl AsRef<str>) {
    // A failed test shows what led to it.
    if cfg!(test) {
        println!("{}", line.as_ref());
    }
    if let Some(log) = lock(&LOG).as_mut() {
        log.add(line.as_ref());
    }
}

/// The site of an address, without the rest of it.
pub fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "an empty page".into())
}

fn computer() -> String {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    format!(
        "Vidocq {}, {} ({}), {} processor cores, {} memory ({} free)",
        env!("CARGO_PKG_VERSION"),
        sysinfo::System::long_os_version().unwrap_or_else(|| std::env::consts::OS.into()),
        std::env::consts::ARCH,
        thread::available_parallelism().map_or(0, |count| count.get()),
        activity::size(system.total_memory()),
        activity::size(system.available_memory()),
    )
}

pub fn start(folder: Option<&Path>) {
    if let Some(folder) = folder {
        let _ = fs::create_dir_all(folder);
    }
    let home = std::env::var("USERPROFILE")
        .ok()
        .filter(|home| home.len() > 3);
    *lock(&LOG) = Some(Log::open(folder, home));
    note(format!("==== Started. {}", computer()));
    activity::on_note(|line| note(line));
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let place = info.location().map_or_else(String::new, |place| {
            format!(" at {}:{}", place.file(), place.line())
        });
        // Its message can quote what was being read, so only the place is written down.
        note(format!("CRASH in a part of Vidocq{place}"));
        before(info);
    }));
    thread::spawn(watch);
}

/// Writes down what takes suspiciously long, while it happens. If Vidocq has to be closed
/// by force, the log still says what it was doing.
fn watch() {
    // When to speak of a file again.
    let mut again: HashMap<u64, Duration> = HashMap::new();
    let mut told = None;
    loop {
        thread::sleep(Duration::from_secs(1));
        let busy = activity::now();
        again.retain(|id, _| busy.iter().any(|now| now.id == *id));
        for now in &busy {
            let next = again.entry(now.id).or_insert(Duration::from_secs(10));
            if now.time >= *next {
                *next = now.time * 2;
                note(format!("Still busy. {}", describe(now)));
            }
        }
        let drawing = *lock(&DRAWING);
        if let Some((page, since)) = drawing
            && since.elapsed() > FROZEN
            && told != Some(since)
        {
            told = Some(since);
            note(format!(
                "The window doesn't react (page {page}), or a window to choose a file is open"
            ));
        }
    }
}

/// One line about a file that is being worked on.
pub fn describe(now: &activity::Now) -> String {
    let mut line = format!(
        "{}: {} ({}), {} seconds so far",
        now.what,
        now.name,
        activity::size(now.size),
        now.time.as_secs()
    );
    if now.read > 0 && now.size > 0 {
        line += &format!(", {}% done", (now.read * 100 / now.size).min(100));
    }
    line
}

/// Notices when drawing the window takes too long. Keep it until the window is drawn.
pub struct Drawing(&'static str, Instant);

pub fn drawing(page: &'static str) -> Drawing {
    let now = Instant::now();
    *lock(&DRAWING) = Some((page, now));
    Drawing(page, now)
}

impl Drop for Drawing {
    fn drop(&mut self) {
        *lock(&DRAWING) = None;
        if self.1.elapsed() > FROZEN {
            note(format!(
                "The window reacts again after {} s (page {})",
                self.1.elapsed().as_secs(),
                self.0
            ));
        }
    }
}

/// Everything to paste.
fn report() -> String {
    let mut text = format!("Vidocq log, copied {}\n{}\n", clock::now(), computer());
    for now in activity::now() {
        text += &format!("Busy right now. {}\n", describe(&now));
    }
    if let Some(log) = lock(&LOG).as_ref() {
        text += "\n";
        text += &log.newest(COPIED);
    }
    text
}

/// The button, and what to do with it.
pub fn show(ui: &mut egui::Ui) {
    let id = egui::Id::new("log_copied");
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Copy log")
            .on_hover_text("Copies what Vidocq did, so you can paste it where you ask for help.")
            .clicked()
        {
            ui.ctx().copy_text(report());
            let now = ui.input(|input| input.time);
            ui.data_mut(|data| data.insert_temp(id, now));
        }
        let copied = ui.data(|data| data.get_temp::<f64>(id));
        if copied.is_some_and(|at| ui.input(|input| input.time) - at < 20.0) {
            ui.label("Copied. Now paste it into your message with Ctrl + V.");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_survives_a_restart_and_hides_the_users_folder() {
        let folder = tempfile::tempdir().unwrap();
        let home = Some(r"C:\Users\fixture".to_owned());
        let mut log = Log::open(Some(folder.path()), home.clone());
        log.add("Before a crash\nin C:\\Users\\fixture\\Pictures");
        drop(log);
        let mut log = Log::open(Some(folder.path()), home);
        log.add("After it");
        let text = log.newest(COPIED);
        assert!(text.contains(r"Before a crash in ~\Pictures"), "{text}");
        assert!(
            text.ends_with("After it") && !text.contains("fixture"),
            "{text}"
        );
        let file = fs::read_to_string(folder.path().join("log.txt")).unwrap();
        assert_eq!(file.trim_end(), text);
        // Only the newest lines are copied when there are too many.
        assert!(log.newest(40).ends_with("After it") && !log.newest(40).contains("Before"));
    }

    #[test]
    fn the_file_does_not_grow_forever() {
        let folder = tempfile::tempdir().unwrap();
        let mut log = Log::open(Some(folder.path()), None);
        let long = "x".repeat(4_000);
        for _ in 0..1_200 {
            log.add(&long);
        }
        log.add("The newest");
        assert!(fs::metadata(folder.path().join("log.txt")).unwrap().len() <= LARGEST + 5_000);
        assert!(log.newest(100).contains("The newest"));
    }

    #[test]
    fn only_the_site_of_an_address_is_written_down() {
        assert_eq!(host("https://vsco.co/somebody/gallery"), "vsco.co");
        assert_eq!(host("about:blank"), "an empty page");
    }
}
