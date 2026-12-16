use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    path::Path,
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

fn check(installed: [u32; 3]) -> Result<Option<Release>, String> {
    let client = client()?;
    let mut data = Vec::new();
    get(
        &client,
        &format!("https://api.github.com/repos/{REPOSITORY}/releases/latest"),
    )?
    .take(128 * 1024)
    .read_to_end(&mut data)
    .map_err(|error| error.to_string())?;
    let release: Value = serde_json::from_slice(&data).map_err(|error| error.to_string())?;
    let tag = release["tag_name"]
        .as_str()
        .ok_or("GitHub did not return a release tag.")?;
    let latest = version(tag).ok_or("The release has an unsupported version tag.")?;
    if latest <= installed {
        return Ok(None);
    }
    if release["draft"] != false || release["prerelease"] != false {
        return Err("GitHub did not return a stable release.".into());
    }
    let assets = release["assets"]
        .as_array()
        .ok_or("The release has no downloadable assets.")?;
    let size = assets
        .iter()
        .find(|asset| asset["name"] == "Vidocq.exe")
        .and_then(|asset| asset["size"].as_u64())
        .filter(|size| (2..=MAX_EXE).contains(size))
        .ok_or("The release is missing a supported Windows executable.")?;
    if !assets
        .iter()
        .any(|asset| asset["name"] == "Vidocq.exe.sha256")
    {
        return Err("The release is missing its Windows checksum.".into());
    }
    Ok(Some(Release {
        tag: format!("v{}.{}.{}", latest[0], latest[1], latest[2]),
        size,
    }))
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

fn verify(path: &Path, expected: &str) -> Result<(), String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut signature = [0; 2];
    file.read_exact(&mut signature)
        .map_err(|error| error.to_string())?;
    if &signature != b"MZ" {
        return Err("The update is missing the Windows executable signature.".into());
    }
    let mut digest = Sha256::new();
    digest.update(signature);
    io::copy(&mut file, &mut digest).map_err(|error| error.to_string())?;
    if format!("{:x}", digest.finalize()) != expected {
        return Err("The update's SHA-256 checksum did not match.".into());
    }
    Ok(())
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
    Ok(expected)
}

fn prepare(release: &Release) -> Result<(), String> {
    let target = std::env::current_exe().map_err(|error| error.to_string())?;
    let parent = target
        .parent()
        .ok_or("Can't find the Vidocq install folder.")?;
    let staging = tempfile::Builder::new()
        .prefix("Vidocq-rollback-")
        .tempdir_in(parent)
        .map_err(|error| format!("Can't write next to Vidocq.exe. {error}"))?;
    let candidate = staging.path().join("candidate.exe");
    let expected = download(release, &candidate)?;
    let backup = staging.path().join("Vidocq-previous.exe");
    fs::copy(&target, &backup).map_err(|error| error.to_string())?;
    Command::new(&backup)
        .arg("--apply-github-update")
        .arg(&target)
        .arg(&candidate)
        .arg(&expected)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let _ = staging.keep();
    Ok(())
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

pub fn apply(target: &OsStr, candidate: &OsStr, expected: &OsStr) {
    let target = Path::new(target);
    let candidate = Path::new(candidate);
    let Some(staging) = candidate.parent() else {
        return;
    };
    let outcome = (|| -> Result<(), String> {
        let backup = std::env::current_exe().map_err(|error| error.to_string())?;
        if backup.parent() != Some(staging)
            || staging.parent() != target.parent()
            || candidate.file_name() != Some(OsStr::new("candidate.exe"))
            || !target.is_file()
        {
            return Err("Update files are outside the expected installation folder.".into());
        }
        verify(
            candidate,
            expected.to_str().ok_or("Invalid expected checksum.")?,
        )?;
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
        let _ = fs::write(staging.join("update-error.txt"), error);
        let _ = Command::new(target).spawn();
    }
}

enum Outcome {
    Checked(Result<Option<Release>, String>),
    Prepared(Result<(), String>),
}

#[derive(Default)]
pub struct UpdatePanel {
    release: Option<Release>,
    pending: Option<mpsc::Receiver<Outcome>>,
    status: String,
}

impl UpdatePanel {
    fn start(&mut self, ctx: &egui::Context, release: Option<Release>) {
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        thread::spawn(move || {
            let reply = match release {
                Some(release) => Outcome::Prepared(prepare(&release)),
                None => Outcome::Checked(check(version(env!("CARGO_PKG_VERSION")).unwrap())),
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
            Outcome::Checked(Ok(release)) => {
                self.status = release.as_ref().map_or_else(
                    || "Vidocq is up to date.".into(),
                    |release| format!("{} is available.", release.tag),
                );
                self.release = release;
            }
            Outcome::Checked(Err(error)) | Outcome::Prepared(Err(error)) => self.status = error,
            Outcome::Prepared(Ok(())) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, search_running: bool) {
        ui.separator();
        ui.heading("Updates");
        ui.label(concat!("Installed version v", env!("CARGO_PKG_VERSION")));
        let available = self.pending.is_none() && !search_running;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(available, egui::Button::new("Check for updates"))
                .clicked()
            {
                self.release = None;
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
                self.status = "Downloading and verifying the update. Vidocq will restart.".into();
                self.start(ui.ctx(), self.release.clone());
            }
        });
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "downloads the public GitHub release executable"]
    fn github_release_check_and_verified_download() {
        let release = check([0, 0, 0]).unwrap().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let candidate = directory.path().join("candidate.exe");
        let expected = download(&release, &candidate).unwrap();
        verify(&candidate, &expected).unwrap();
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
