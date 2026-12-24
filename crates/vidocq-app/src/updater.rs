use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::Value;
use sha2::{Digest, Sha256};

const REPOSITORY: &str = "allen1versonfr/vidocq";
const MAX_EXE: u64 = 128 * 1024 * 1024;
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// Where releases come from: the API and the download pages. Debug builds can
/// point both at a local test server; released builds always use GitHub.
fn servers() -> (String, String) {
    #[cfg(debug_assertions)]
    if let Ok(server) = std::env::var("VIDOCQ_TEST_UPDATE_SERVER") {
        return (server.clone(), server);
    }
    (
        format!("https://api.github.com/repos/{REPOSITORY}"),
        format!("https://github.com/{REPOSITORY}"),
    )
}

/// Says what went wrong in words that tell the reader what to do next.
fn explain(error: &reqwest::Error) -> String {
    match error.status().map(|status| status.as_u16()) {
        Some(403 | 429) => "GitHub is busy. Try again in an hour.".into(),
        Some(404) => "GitHub has no such file. Try again later.".into(),
        Some(code) => format!("GitHub answered with error {code}. Try again later."),
        None => "GitHub could not be reached. Check your internet connection and try again.".into(),
    }
}

/// Counts what passes through, as a percentage of the expected size.
struct Counted<'a, R> {
    inner: R,
    read: u64,
    size: u64,
    percent: &'a AtomicU8,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count as u64;
        let percent = (self.read * 100 / self.size.max(1)).min(100) as u8;
        self.percent.store(percent, Ordering::Relaxed);
        Ok(count)
    }
}

#[derive(Clone)]
struct Release {
    tag: String,
    size: u64,
    notes: String,
}

fn version(tag: &str) -> Option<[u32; 3]> {
    let mut fields = tag.strip_prefix('v').unwrap_or(tag).split('.');
    let result = [
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
    ];
    fields.next().is_none().then_some(result)
}

fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(concat!("Vidocq/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15 * 60))
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() < 5
                && attempt.url().scheme() == "https"
                && matches!(
                    attempt.url().host_str(),
                    Some(
                        "github.com"
                            | "api.github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
            {
                attempt.follow()
            } else {
                attempt.error("Unexpected GitHub download redirect")
            }
        }))
        .build()
        .map_err(|error| error.to_string())
}

fn get(client: &Client, url: &str) -> Result<impl Read, String> {
    client
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| explain(&error))
}

fn read_json(client: &Client, url: &str) -> Result<Value, String> {
    let mut data = Vec::new();
    get(client, url)?
        .take(2 * 1024 * 1024)
        .read_to_end(&mut data)
        .map_err(|error| error.to_string())?;
    serde_json::from_slice(&data).map_err(|error| error.to_string())
}

fn parse_release(release: &Value) -> Option<Release> {
    if release["draft"] != false || release["prerelease"] != false {
        return None;
    }
    let tag = release["tag_name"].as_str()?;
    let v = version(tag)?;
    if tag != format!("v{}.{}.{}", v[0], v[1], v[2]) {
        return None;
    }
    let assets = release["assets"].as_array()?;
    let size = assets.iter().find(|asset| asset["name"] == "Vidocq.exe")?["size"]
        .as_u64()
        .filter(|size| (2..=MAX_EXE).contains(size))?;
    if !assets
        .iter()
        .any(|asset| asset["name"] == "Vidocq.exe.sha256")
    {
        return None;
    }
    Some(Release {
        tag: tag.to_owned(),
        size,
        notes: release["body"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(3500)
            .collect(),
    })
}

struct Releases {
    latest: Release,
    previous: Option<Release>,
}

fn releases(installed: [u32; 3]) -> Result<Releases, String> {
    let client = client()?;
    let (api, _) = servers();
    // GitHub's explicitly designated latest release avoids treating the old
    // pre-rebuild v2.x release history as a Vidocq update.
    let latest = parse_release(&read_json(&client, &format!("{api}/releases/latest"))?)
        .ok_or("The newest version on GitHub is missing its files. Try again later.")?;
    let list = read_json(&client, &format!("{api}/releases?per_page=30"))?;
    let previous = list
        .as_array()
        .ok_or("GitHub did not return release history.")?
        .iter()
        .filter_map(parse_release)
        .filter(|release| version(&release.tag).is_some_and(|v| v < installed))
        .max_by_key(|release| version(&release.tag));
    Ok(Releases { latest, previous })
}

fn checksum(text: &str) -> Option<String> {
    let mut fields = text.split_whitespace();
    let hex = fields.next()?;
    let file = fields.next()?;
    (hex.len() == 64
        && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        && matches!(file, "Vidocq.exe" | "*Vidocq.exe")
        && fields.next().is_none())
    .then(|| hex.to_ascii_lowercase())
}

fn fingerprint(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let length = file.metadata().map_err(|error| error.to_string())?.len();
    if length > MAX_EXE {
        return Err("Executable exceeds the supported size.".into());
    }
    let mut signature = [0; 2];
    file.read_exact(&mut signature)
        .map_err(|error| error.to_string())?;
    if &signature != b"MZ" {
        return Err("The file is missing the Windows executable signature.".into());
    }
    let mut digest = Sha256::new();
    digest.update(signature);
    io::copy(&mut file, &mut digest).map_err(|error| error.to_string())?;
    Ok(format!("{:x}", digest.finalize()))
}

fn verify(path: &Path, expected: &str) -> Result<(), String> {
    if fingerprint(path)? != expected {
        return Err("The executable SHA-256 checksum did not match.".into());
    }
    Ok(())
}

fn validate_windows_exe(path: &Path) -> Result<(), String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut dos = [0u8; 64];
    file.read_exact(&mut dos)
        .map_err(|_| "Executable DOS header is truncated.")?;
    if &dos[..2] != b"MZ" {
        return Err("Missing executable DOS header.".into());
    }
    let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap()) as u64;
    let length = file.metadata().map_err(|error| error.to_string())?.len();
    if offset < 64 || offset.saturating_add(26) > length {
        return Err("Invalid Windows executable header offset.".into());
    }
    let mut header = [0u8; 26];
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(&mut header))
        .map_err(|error| error.to_string())?;
    if &header[..4] != b"PE\0\0"
        || u16::from_le_bytes(header[4..6].try_into().unwrap()) != 0x8664
        || u16::from_le_bytes(header[22..24].try_into().unwrap()) & 0x0002 == 0
        || u16::from_le_bytes(header[24..26].try_into().unwrap()) != 0x020b
    {
        return Err("The update is not a Windows x64 executable.".into());
    }
    Ok(())
}

#[derive(Clone)]
struct Backup {
    path: PathBuf,
    tag: String,
    digest: String,
}

fn local_backups(target: &Path, installed: [u32; 3]) -> Vec<Backup> {
    let Some(parent) = target.parent() else {
        return Vec::new();
    };
    let Some(target_name) = target.file_name().and_then(OsStr::to_str) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut backups = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir())
            || !entry
                .file_name()
                .to_string_lossy()
                .starts_with("Vidocq-rollback-")
        {
            continue;
        }
        let manifest = entry.path().join("backup.json");
        let Ok(file) = File::open(manifest) else {
            continue;
        };
        let Ok(data) = serde_json::from_reader::<_, Value>(file.take(4096)) else {
            continue;
        };
        let (Some(tag), Some(digest)) = (data["version"].as_str(), data["sha256"].as_str()) else {
            continue;
        };
        if data["target"] != target_name
            || version(tag).is_none_or(|v| v >= installed)
            || checksum(&format!("{digest} Vidocq.exe")).is_none()
        {
            continue;
        }
        let path = entry.path().join("Vidocq-previous.exe");
        if !path.is_file() {
            continue;
        }
        backups.push(Backup {
            path,
            tag: tag.to_owned(),
            digest: digest.to_ascii_lowercase(),
        });
    }
    backups.sort_by_key(|backup| std::cmp::Reverse(version(&backup.tag)));
    backups
}

fn latest_update_result(target: &Path) -> Option<String> {
    let parent = target.parent()?;
    let target_name = target.file_name()?.to_str()?;
    let mut latest = None;
    for entry in fs::read_dir(parent).ok()?.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir())
            || !entry
                .file_name()
                .to_string_lossy()
                .starts_with("Vidocq-rollback-")
        {
            continue;
        }
        let Ok(manifest) = File::open(entry.path().join("backup.json")) else {
            continue;
        };
        let Ok(data) = serde_json::from_reader::<_, Value>(manifest.take(4096)) else {
            continue;
        };
        if data["target"] != target_name {
            continue;
        }
        for (filename, summary) in [
            (
                "update-error.txt",
                "The last update did not work, so your old version was kept",
            ),
            ("update-result.txt", "The last update worked"),
        ] {
            let path = entry.path().join(filename);
            let Ok(modified) = fs::metadata(path).and_then(|metadata| metadata.modified()) else {
                continue;
            };
            if latest.as_ref().is_none_or(|(date, _)| modified > *date) {
                latest = Some((
                    modified,
                    format!(
                        "{summary}. Your previous version is in the folder {}",
                        entry.file_name().to_string_lossy()
                    ),
                ));
            }
        }
    }
    latest.map(|(_, result)| result)
}

fn download(release: &Release, candidate: &Path, percent: &AtomicU8) -> Result<String, String> {
    let client = client()?;
    let (_, site) = servers();
    let base = format!("{site}/releases/download/{}", release.tag);
    let mut expected = String::new();
    get(&client, &format!("{base}/Vidocq.exe.sha256"))?
        .take(1024)
        .read_to_string(&mut expected)
        .map_err(|error| error.to_string())?;
    let expected = checksum(&expected).ok_or("The release checksum file is malformed.")?;
    let mut file = File::create(candidate).map_err(|error| error.to_string())?;
    let size = io::copy(
        &mut Counted {
            inner: get(&client, &format!("{base}/Vidocq.exe"))?.take(release.size + 1),
            read: 0,
            size: release.size,
            percent,
        },
        &mut file,
    )
    .map_err(|error| format!("The download stopped. Try again. ({error})"))?;
    if size != release.size {
        return Err("The downloaded executable size does not match the GitHub asset.".into());
    }
    file.sync_all().map_err(|error| error.to_string())?;
    drop(file);
    verify(candidate, &expected)?;
    validate_windows_exe(candidate)?;
    Ok(expected)
}

#[derive(Clone)]
enum InstallSource {
    Online(Release),
    Offline(Backup),
}

impl InstallSource {
    fn tag(&self) -> &str {
        match self {
            Self::Online(release) => &release.tag,
            Self::Offline(backup) => &backup.tag,
        }
    }

    fn older(&self) -> bool {
        version(self.tag()) < version(env!("CARGO_PKG_VERSION"))
    }
}

/// Downloads and checks the other version, keeps this one and a copy of the
/// saved searches, then starts the helper that swaps the files after closing.
fn prepare(source: &InstallSource, data: Option<&Path>, percent: &AtomicU8) -> Result<(), String> {
    let target = std::env::current_exe().map_err(|error| error.to_string())?;
    let parent = target
        .parent()
        .ok_or("Can't find the Vidocq install folder.")?;
    let staging = tempfile::Builder::new()
        .prefix("Vidocq-rollback-")
        .tempdir_in(parent)
        .map_err(|error| format!("Can't write next to Vidocq.exe. {error}"))?;
    let candidate = staging.path().join("candidate.exe");
    let expected = match source {
        InstallSource::Online(release) => download(release, &candidate, percent)?,
        InstallSource::Offline(backup) => {
            verify(&backup.path, &backup.digest)?;
            fs::copy(&backup.path, &candidate).map_err(|error| error.to_string())?;
            verify(&candidate, &backup.digest)?;
            validate_windows_exe(&candidate)?;
            backup.digest.clone()
        }
    };
    if let Some(history) = data
        .map(|folder| folder.join("history.sqlite"))
        .filter(|path| path.is_file())
    {
        rusqlite::Connection::open_with_flags(&history, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| error.to_string())
            .and_then(|database| {
                super::history::backup(&database, &staging.path().join("history.sqlite"))
            })
            .map_err(|error| {
                format!("Your saved searches could not be copied, so nothing was changed. {error}")
            })?;
    }
    let backup = staging.path().join("Vidocq-previous.exe");
    fs::copy(&target, &backup).map_err(|error| error.to_string())?;
    fs::write(staging.path().join("backup.json"), serde_json::json!({
        "version":format!("v{}", env!("CARGO_PKG_VERSION")), "sha256":fingerprint(&backup)?,
        "target":target.file_name().and_then(OsStr::to_str).ok_or("Invalid installation filename.")?
    }).to_string()).map_err(|error| error.to_string())?;
    Command::new(&backup)
        .arg("--apply-github-update")
        .arg(&target)
        .arg(&candidate)
        .arg(&expected)
        .arg(std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let _ = staging.keep();
    Ok(())
}

fn wait_for_parent(pid: u32, limit: Duration) -> bool {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    let deadline = Instant::now() + limit;
    loop {
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[pid]),
            true,
            sysinfo::ProcessRefreshKind::nothing(),
        );
        if system.process(pid).is_none() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn replace(candidate: &Path, target: &Path, limit: Duration) -> io::Result<()> {
    let deadline = Instant::now() + limit;
    loop {
        match fs::rename(candidate, target) {
            Ok(()) => return Ok(()),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

pub fn apply(target: &OsStr, candidate: &OsStr, expected: &OsStr, parent_pid: Option<u32>) {
    let target = Path::new(target);
    let candidate = Path::new(candidate);
    let Some(staging) = candidate.parent() else {
        return;
    };
    let Ok(backup) = std::env::current_exe() else {
        return;
    };
    if backup.parent() != Some(staging)
        || staging.parent() != target.parent()
        || candidate.file_name() != Some(OsStr::new("candidate.exe"))
        || !target.is_file()
    {
        return;
    }
    let log = staging.join("update-error.txt");
    if parent_pid.is_some_and(|pid| !wait_for_parent(pid, Duration::from_secs(45))) {
        let _ = fs::write(
            &log,
            "The previous application did not exit; installation cancelled.",
        );
        return;
    }
    let outcome = (|| -> Result<(), String> {
        verify(
            candidate,
            expected.to_str().ok_or("Invalid expected checksum.")?,
        )?;
        validate_windows_exe(candidate)?;
        replace(candidate, target, Duration::from_secs(45)).map_err(|error| error.to_string())?;
        let launched = (|| -> io::Result<()> {
            let mut child = Command::new(target).spawn()?;
            thread::sleep(Duration::from_secs(2));
            if child.try_wait()?.is_some_and(|status| !status.success()) {
                return Err(io::Error::other(
                    "The updated application exited during startup.",
                ));
            }
            Ok(())
        })();
        if let Err(error) = launched {
            let restore = staging.join("restore.exe");
            fs::copy(&backup, &restore).map_err(|restore_error| restore_error.to_string())?;
            replace(&restore, target, Duration::from_secs(10))
                .map_err(|restore_error| restore_error.to_string())?;
            return Err(format!(
                "Restored the previous version after a startup failure. {error}"
            ));
        }
        Ok(())
    })();
    if let Err(error) = outcome {
        let _ = fs::write(&log, error);
        let _ = Command::new(target).spawn();
    } else {
        let _ = fs::write(
            staging.join("update-result.txt"),
            "Executable verified, installed, and restarted.",
        );
    }
}

enum Outcome {
    Checked(Result<Releases, String>),
    Prepared(Result<(), String>, bool),
}

#[derive(Clone, Copy, PartialEq)]
enum Work {
    Checking { quiet: bool },
    Installing,
}

pub struct UpdatePanel {
    /// Folder with the saved searches and the update choice.
    data: Option<PathBuf>,
    /// Look for new versions without being asked.
    auto: bool,
    next_check: Instant,
    release: Option<Release>,
    previous: Option<Release>,
    offline: Vec<Backup>,
    pending: Option<(Work, mpsc::Receiver<Outcome>)>,
    percent: Arc<AtomicU8>,
    status: String,
    /// Why the last install did not happen.
    failed: Option<String>,
    /// The version the user does not want to hear about until the next start.
    later: Option<String>,
    scanned_backups: bool,
    last_result: Option<String>,
    confirm: Option<InstallSource>,
}

fn choice_file(data: &Path) -> PathBuf {
    data.join("updates.json")
}

fn load_auto(data: Option<&Path>) -> bool {
    data.and_then(|folder| fs::read(choice_file(folder)).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|choice| choice["auto"].as_bool())
        .unwrap_or(true)
}

impl UpdatePanel {
    pub fn new(data: Option<PathBuf>) -> Self {
        Self {
            auto: load_auto(data.as_deref()),
            data,
            next_check: Instant::now(),
            release: None,
            previous: None,
            offline: Vec::new(),
            pending: None,
            percent: Arc::default(),
            status: String::new(),
            failed: None,
            later: None,
            scanned_backups: false,
            last_result: None,
            confirm: None,
        }
    }

    pub fn installing(&self) -> bool {
        matches!(self.pending, Some((Work::Installing, _)))
    }

    fn set_auto(&mut self, auto: bool) {
        self.auto = auto;
        if auto {
            self.next_check = Instant::now();
        }
        let saved = self.data.as_ref().map(|folder| {
            fs::write(
                choice_file(folder),
                serde_json::json!({ "auto": auto }).to_string(),
            )
        });
        if let Some(Err(error)) = saved {
            self.status = format!("This choice could not be saved. {error}");
        }
    }

    fn spawn(
        &mut self,
        ctx: &egui::Context,
        work: Work,
        job: impl FnOnce() -> Outcome + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        thread::spawn(move || {
            let _ = sender.send(job());
            repaint.request_repaint();
        });
        self.pending = Some((work, receiver));
    }

    fn check(&mut self, ctx: &egui::Context, quiet: bool) {
        self.next_check = Instant::now() + CHECK_EVERY;
        if !quiet {
            self.status.clear();
            self.later = None;
        }
        self.spawn(ctx, Work::Checking { quiet }, || {
            Outcome::Checked(releases(version(env!("CARGO_PKG_VERSION")).unwrap()))
        });
    }

    fn install(&mut self, ctx: &egui::Context, source: InstallSource) {
        self.failed = None;
        self.confirm = None;
        self.percent = Arc::default();
        let percent = self.percent.clone();
        let data = self.data.clone();
        self.spawn(ctx, Work::Installing, move || {
            let older = source.older();
            Outcome::Prepared(prepare(&source, data.as_deref(), &percent), older)
        });
    }

    /// Handles finished work and looks for a new version when it is time.
    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some((work, receiver)) = &self.pending {
            let work = *work;
            let outcome = match receiver.try_recv() {
                Ok(outcome) => outcome,
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(200));
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    let error = "The updater stopped. Try again.".to_owned();
                    match work {
                        Work::Installing => Outcome::Prepared(Err(error), false),
                        Work::Checking { .. } => Outcome::Checked(Err(error)),
                    }
                }
            };
            self.pending = None;
            self.finish(ctx, work, outcome);
        }
        if self.auto {
            let now = Instant::now();
            if now >= self.next_check {
                self.check(ctx, true);
            } else {
                ctx.request_repaint_after(self.next_check - now);
            }
        }
    }

    fn finish(&mut self, ctx: &egui::Context, work: Work, outcome: Outcome) {
        match outcome {
            Outcome::Checked(Ok(releases)) => {
                let installed = version(env!("CARGO_PKG_VERSION")).unwrap();
                let newer = version(&releases.latest.tag).unwrap() > installed;
                self.status = if newer {
                    format!("{} is available.", releases.latest.tag)
                } else {
                    "You have the newest version.".into()
                };
                self.release = newer.then_some(releases.latest);
                self.previous = releases.previous;
            }
            // Being offline at startup is normal and needs no message.
            Outcome::Checked(Err(error)) => {
                crate::app_log::note(format!("Looking for an update failed: {error}"));
                if work != (Work::Checking { quiet: true }) {
                    self.status = error;
                }
            }
            Outcome::Prepared(Err(error), _) => {
                crate::app_log::note(format!("The update failed: {error}"));
                self.failed = Some(error);
            }
            Outcome::Prepared(Ok(()), older) => {
                if older {
                    // Otherwise the next start would offer the version just left.
                    self.set_auto(false);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn show_progress(&self, ui: &mut egui::Ui) {
        let percent = self.percent.load(Ordering::Relaxed);
        ui.add(
            egui::ProgressBar::new(f32::from(percent) / 100.0)
                .desired_width(260.0)
                .show_percentage(),
        );
        ui.label("Downloading. Vidocq closes and opens again by itself.");
    }

    /// The line about a new version, shown on every page but Settings.
    /// Returns true when the user wants to read more there.
    pub fn notice(&mut self, ctx: &egui::Context, search_running: bool) -> bool {
        let Some(release) = self.release.clone() else {
            return false;
        };
        if self.later.as_ref() == Some(&release.tag) && !self.installing() {
            return false;
        }
        let mut more = false;
        egui::TopBottomPanel::top("update").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if self.installing() {
                    self.show_progress(ui);
                    return;
                }
                ui.strong(format!("Vidocq {} is available.", release.tag));
                if ui
                    .add_enabled(
                        self.pending.is_none() && !search_running,
                        egui::Button::new("Update now"),
                    )
                    .on_hover_text(
                        "Vidocq closes and opens again by itself. Your searches and notes stay.",
                    )
                    .on_disabled_hover_text("Wait until the search is done.")
                    .clicked()
                {
                    self.install(ctx, InstallSource::Online(release.clone()));
                }
                more = ui.button("What's new").clicked();
                if ui.button("Later").clicked() {
                    self.later = Some(release.tag.clone());
                }
            });
            if let Some(error) = &self.failed {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("The update did not work. {error}"),
                );
            }
            ui.add_space(4.0);
        });
        more
    }

    pub fn show(&mut self, ui: &mut egui::Ui, search_running: bool) {
        ui.separator();
        ui.heading("Updates");
        ui.label(concat!("You have version ", env!("CARGO_PKG_VERSION")));
        let available = self.pending.is_none() && !search_running;
        if !self.scanned_backups {
            self.scanned_backups = true;
            if let Ok(target) = std::env::current_exe() {
                self.offline = local_backups(&target, version(env!("CARGO_PKG_VERSION")).unwrap());
                self.last_result = latest_update_result(&target);
            }
        }
        if self.installing() {
            self.show_progress(ui);
        } else {
            ui.horizontal(|ui| {
                if let Some(release) = self.release.clone()
                    && ui
                        .add_enabled(available, egui::Button::new("Update now"))
                        .clicked()
                {
                    self.install(ui.ctx(), InstallSource::Online(release));
                }
                if ui
                    .add_enabled(available, egui::Button::new("Check for updates"))
                    .clicked()
                {
                    self.check(ui.ctx(), false);
                }
                if self.pending.is_some() {
                    ui.spinner();
                } else {
                    ui.label(&self.status);
                }
            });
        }
        if let Some(error) = &self.failed {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("The update did not work. {error}"),
            );
        }
        if search_running {
            ui.label("Updating is possible when the search is done.");
        }
        let mut auto = self.auto;
        if ui
            .checkbox(&mut auto, "Check for updates automatically")
            .changed()
        {
            self.set_auto(auto);
        }
        if let Some(release) = &self.release {
            ui.add_space(6.0);
            ui.strong(format!("What's new in {}", release.tag));
            egui::ScrollArea::vertical()
                .id_salt("release_notes")
                .max_height(180.0)
                .show(ui, |ui| ui.label(&release.notes));
        }
        ui.separator();
        ui.heading("Go back to an older version");
        ui.label("Only needed if an update broke something. This also turns automatic checks off.");
        if let Some(backup) = self.offline.first()
            && ui
                .add_enabled(
                    available,
                    egui::Button::new(format!(
                        "Go back to {} (already on this computer)",
                        backup.tag
                    )),
                )
                .clicked()
        {
            self.confirm = Some(InstallSource::Offline(backup.clone()));
        }
        if let Some(release) = &self.previous
            && ui
                .add_enabled(
                    available,
                    egui::Button::new(format!("Download and go back to {}", release.tag)),
                )
                .clicked()
        {
            self.confirm = Some(InstallSource::Online(release.clone()));
        }
        if self.offline.is_empty() && self.previous.is_none() {
            ui.weak("Press Check for updates to see which older version you can go back to.");
        }
        if let Some(source) = self.confirm.clone() {
            ui.label(format!(
                "Go back to {}? Vidocq closes and opens again by itself.",
                source.tag()
            ));
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(available, egui::Button::new("Yes, go back"))
                    .clicked()
                {
                    self.install(ui.ctx(), source);
                }
                if ui.button("Cancel").clicked() {
                    self.confirm = None;
                }
            });
        }
        ui.add_space(6.0);
        if let Some(result) = &self.last_result {
            ui.weak(result);
        }
        ui.weak("Vidocq checks that every download is genuine and keeps a copy of your current version and saved searches.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "downloads the public GitHub release executable"]
    fn github_release_check_and_verified_download() {
        let release = releases([0, 0, 0]).unwrap().latest;
        let directory = tempfile::tempdir().unwrap();
        let candidate = directory.path().join("candidate.exe");
        let expected = download(&release, &candidate, &AtomicU8::new(0)).unwrap();
        verify(&candidate, &expected).unwrap();
    }

    #[test]
    fn rollback_catalog_requires_same_installation_and_older_version() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Vidocq.exe");
        let folder = dir.path().join("Vidocq-rollback-fixture");
        fs::create_dir(&folder).unwrap();
        let backup = folder.join("Vidocq-previous.exe");
        fs::write(&backup, b"MZold").unwrap();
        let digest = fingerprint(&backup).unwrap();
        fs::write(
            folder.join("backup.json"),
            serde_json::json!({
                "target":"Vidocq.exe","version":"v0.7.0","sha256":digest
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(local_backups(&target, [0, 8, 0]).len(), 1);
        assert!(local_backups(&target, [0, 7, 0]).is_empty());
        assert!(local_backups(&dir.path().join("other.exe"), [0, 8, 0]).is_empty());
        fs::write(&backup, b"MZmodified").unwrap();
        assert!(verify(&backup, &digest).is_err());
    }

    #[test]
    fn rejects_malformed_windows_executable_before_replacement() {
        let folder = tempfile::tempdir().unwrap();
        let fake = folder.path().join("fake.exe");
        fs::write(&fake, b"MZnot a Windows executable").unwrap();
        assert!(validate_windows_exe(&fake).is_err());
        assert!(validate_windows_exe(&std::env::current_exe().unwrap()).is_ok());
    }

    #[test]
    fn automatic_checks_are_on_until_switched_off_and_the_choice_is_kept() {
        let folder = tempfile::tempdir().unwrap();
        let data = Some(folder.path().to_owned());
        let mut panel = UpdatePanel::new(data.clone());
        assert!(panel.auto);
        panel.set_auto(false);
        assert!(!UpdatePanel::new(data.clone()).auto);
        fs::write(choice_file(folder.path()), b"damaged").unwrap();
        assert!(UpdatePanel::new(data).auto);
    }

    #[test]
    fn only_a_requested_check_reports_being_offline() {
        let ctx = egui::Context::default();
        let mut panel = UpdatePanel::new(None);
        let offline = || Outcome::Checked(Err("offline".into()));
        panel.finish(&ctx, Work::Checking { quiet: true }, offline());
        assert!(panel.status.is_empty());
        panel.finish(&ctx, Work::Checking { quiet: false }, offline());
        assert_eq!(panel.status, "offline");
    }

    #[test]
    fn going_back_turns_automatic_checks_off() {
        let folder = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut panel = UpdatePanel::new(Some(folder.path().to_owned()));
        panel.finish(&ctx, Work::Installing, Outcome::Prepared(Ok(()), false));
        assert!(panel.auto);
        panel.finish(&ctx, Work::Installing, Outcome::Prepared(Ok(()), true));
        assert!(!load_auto(Some(folder.path())));
    }

    #[test]
    fn versions_and_checksums_are_strictly_checked() {
        assert!(version("v0.4.10") > version("v0.4.9"));
        assert_eq!(version("v0.4.1-beta"), None);
        assert!(checksum(&format!("{}  Vidocq.exe\r\n", "A".repeat(64))).is_some());
        assert!(checksum(&format!("{}  other.exe", "a".repeat(64))).is_none());
    }

    #[test]
    fn verified_candidate_replaces_executable_with_backup_available() {
        let folder = tempfile::tempdir().unwrap();
        let target = folder.path().join("Vidocq.exe");
        let candidate = folder.path().join("new.exe");
        let backup = folder.path().join("old.exe");
        fs::write(&target, b"MZold").unwrap();
        fs::copy(&target, &backup).unwrap();
        fs::write(&candidate, b"MZnew").unwrap();
        assert!(verify(&candidate, &"0".repeat(64)).is_err());
        verify(&candidate, &format!("{:x}", Sha256::digest(b"MZnew"))).unwrap();
        replace(&candidate, &target, Duration::from_secs(1)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"MZnew");
        assert_eq!(fs::read(&backup).unwrap(), b"MZold");
    }
}
