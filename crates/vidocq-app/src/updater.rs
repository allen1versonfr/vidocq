use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use eframe::egui;
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::Value;
use sha2::{Digest, Sha256};

const REPOSITORY: &str = "allen1versonfr/vidocq";
const MAX_EXE: u64 = 128 * 1024 * 1024;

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
        .timeout(Duration::from_secs(120))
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
        .map_err(|error| error.to_string())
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
    // GitHub's explicitly designated latest release avoids treating the old
    // pre-rebuild v2.x release history as a Vidocq update.
    let latest = parse_release(&read_json(
        &client,
        &format!("https://api.github.com/repos/{REPOSITORY}/releases/latest"),
    )?)
    .ok_or("The latest stable release is missing its Windows assets.")?;
    let list = read_json(
        &client,
        &format!("https://api.github.com/repos/{REPOSITORY}/releases?per_page=30"),
    )?;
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
            ("update-error.txt", "Last update failed"),
            ("update-result.txt", "Last update completed"),
        ] {
            let path = entry.path().join(filename);
            let Ok(modified) = fs::metadata(path).and_then(|metadata| metadata.modified()) else {
                continue;
            };
            if latest.as_ref().is_none_or(|(date, _)| modified > *date) {
                latest = Some((
                    modified,
                    format!(
                        "{summary}. Recovery folder: {}",
                        entry.file_name().to_string_lossy()
                    ),
                ));
            }
        }
    }
    latest.map(|(_, result)| result)
}

fn download(release: &Release, candidate: &Path) -> Result<String, String> {
    let client = client()?;
    let base = format!(
        "https://github.com/{REPOSITORY}/releases/download/{}",
        release.tag
    );
    let mut expected = String::new();
    get(&client, &format!("{base}/Vidocq.exe.sha256"))?
        .take(1024)
        .read_to_string(&mut expected)
        .map_err(|error| error.to_string())?;
    let expected = checksum(&expected).ok_or("The release checksum file is malformed.")?;
    let mut file = File::create(candidate).map_err(|error| error.to_string())?;
    let size = io::copy(
        &mut get(&client, &format!("{base}/Vidocq.exe"))?.take(release.size + 1),
        &mut file,
    )
    .map_err(|error| error.to_string())?;
    if size != release.size {
        return Err("The downloaded executable size does not match the GitHub asset.".into());
    }
    file.sync_all().map_err(|error| error.to_string())?;
    drop(file);
    verify(candidate, &expected)?;
    validate_windows_exe(candidate)?;
    Ok(expected)
}

enum InstallSource {
    Online(Release),
    Offline(Backup),
}

fn prepare(source: &InstallSource) -> Result<(), String> {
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
        InstallSource::Online(release) => download(release, &candidate)?,
        InstallSource::Offline(backup) => {
            verify(&backup.path, &backup.digest)?;
            fs::copy(&backup.path, &candidate).map_err(|error| error.to_string())?;
            verify(&candidate, &backup.digest)?;
            validate_windows_exe(&candidate)?;
            backup.digest.clone()
        }
    };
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
    Prepared(Result<(), String>),
}

#[derive(Default)]
pub struct UpdatePanel {
    release: Option<Release>,
    published: Option<Release>,
    previous: Option<Release>,
    offline: Vec<Backup>,
    pending: Option<mpsc::Receiver<Outcome>>,
    status: String,
    notes_open: bool,
    scanned_backups: bool,
    last_result: Option<String>,
    confirm: Option<InstallSource>,
}

impl UpdatePanel {
    fn start(&mut self, ctx: &egui::Context, install: Option<InstallSource>) {
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        thread::spawn(move || {
            let reply = match install {
                Some(source) => Outcome::Prepared(prepare(&source)),
                None => Outcome::Checked(releases(version(env!("CARGO_PKG_VERSION")).unwrap())),
            };
            let _ = sender.send(reply);
            repaint.request_repaint();
        });
        self.pending = Some(receiver);
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Outcome::Checked(Err("The update task stopped.".into()))
            }
        };
        self.pending = None;
        match result {
            Outcome::Checked(Ok(releases)) => {
                let installed = version(env!("CARGO_PKG_VERSION")).unwrap();
                let latest = version(&releases.latest.tag).unwrap();
                self.status = if latest > installed {
                    format!("{} is available.", releases.latest.tag)
                } else if latest < installed {
                    format!(
                        "Installed version is ahead of published {}.",
                        releases.latest.tag
                    )
                } else {
                    "Vidocq is up to date.".into()
                };
                self.published = Some(releases.latest.clone());
                self.release = (latest > installed).then_some(releases.latest);
                self.previous = releases.previous;
            }
            Outcome::Checked(Err(error)) | Outcome::Prepared(Err(error)) => self.status = error,
            Outcome::Prepared(Ok(())) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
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
        if let Some(result) = &self.last_result {
            ui.label(result);
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(available, egui::Button::new("Check for updates"))
                .clicked()
            {
                self.release = None;
                self.published = None;
                self.previous = None;
                self.status = "Checking GitHub…".into();
                self.start(ui.ctx(), None);
            }
            if ui
                .add_enabled(
                    available && self.release.is_some(),
                    egui::Button::new("Install update"),
                )
                .clicked()
            {
                self.confirm = self.release.clone().map(InstallSource::Online);
            }
            if self.pending.is_some() {
                ui.spinner();
            }
        });
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
        if let Some(release) = &self.published {
            ui.checkbox(
                &mut self.notes_open,
                format!("Show {} release notes", release.tag),
            );
            if self.notes_open {
                egui::ScrollArea::vertical()
                    .id_salt("release_notes")
                    .max_height(135.0)
                    .show(ui, |ui| {
                        ui.label(&release.notes);
                    });
            }
        }
        ui.separator();
        ui.heading("Go back to an older version");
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
        ui.weak("Vidocq checks that every download is genuine and keeps a copy of your current version.");
        if let Some(candidate) = &self.confirm {
            let tag = match candidate {
                InstallSource::Online(release) => &release.tag,
                InstallSource::Offline(backup) => &backup.tag,
            };
            ui.label(format!("Install {tag} and restart Vidocq?"));
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(available, egui::Button::new("Confirm restart"))
                    .clicked()
                {
                    let source = self.confirm.take();
                    self.status =
                        "Verifying and preparing the executable. Vidocq will restart.".into();
                    self.start(ui.ctx(), source);
                }
                if ui.button("Cancel").clicked() {
                    self.confirm = None;
                }
            });
        }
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
        let expected = download(&release, &candidate).unwrap();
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
