//! Shows photos and videos inside the app window.
//!
//! The page can't read files from disk, so a small web server on this PC (127.0.0.1 only) hands it the files it asks
//! for. Only files the app registered are served, under a random key made at start-up, so no other program or page can
//! use it to read anything. Videos support seeking (range requests). Formats the window can't show (HEIC, TIFF, RAW)
//! are converted to JPEG.

use crate::{decode, meta};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};

const PLAYABLE: [&str; 5] = ["mp4", "m4v", "mov", "webm", "mkv"]; // the window can play most of these
const CONVERT_SIDE: usize = 4096;

fn content_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "mp4" | "m4v" | "mov" => "video/mp4",
        "webm" | "mkv" => "video/webm",
        _ => return None,
    })
}

pub fn playable(p: &Path) -> bool {
    PLAYABLE.contains(&meta::ext(p).as_str())
}

fn random_id(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    let r = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            b.as_mut_ptr(),
            bytes as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    assert_eq!(r, 0, "Windows gave no random numbers");
    b.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Default)]
struct Files {
    by_id: HashMap<String, PathBuf>,
    ids: HashMap<PathBuf, String>,
    converted: VecDeque<(PathBuf, Arc<Vec<u8>>)>,
}

pub struct MediaServer {
    key: String,
    port: u16,
    files: Mutex<Files>,
}

impl MediaServer {
    pub fn start() -> std::io::Result<Arc<MediaServer>> {
        let l = TcpListener::bind(("127.0.0.1", 0))?;
        let me = Arc::new(MediaServer {
            key: random_id(24),
            port: l.local_addr()?.port(),
            files: Mutex::default(),
        });
        let s = me.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let s = s.clone();
                std::thread::spawn(move || s.answer(c)); // an error here means the page moved on mid-transfer
            }
        });
        Ok(me)
    }

    /// The address the page can load `path` from.
    pub fn url(&self, path: &Path) -> String {
        let mut f = self.files.lock().unwrap();
        let id = f.ids.get(path).cloned().unwrap_or_else(|| {
            let id = random_id(9);
            f.ids.insert(path.into(), id.clone());
            f.by_id.insert(id.clone(), path.into());
            id
        });
        let name: String = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    (b as char).into()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        format!("http://127.0.0.1:{}/{}/{id}/{name}", self.port, self.key)
    }

    /// A new scan: earlier files are no longer served.
    pub fn forget_all(&self) {
        *self.files.lock().unwrap() = Files::default();
    }

    fn answer(&self, mut c: TcpStream) -> std::io::Result<()> {
        c.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut r = BufReader::new((&c).take(16 * 1024)); // far more than any real request's headers
        let mut line = String::new();
        r.read_line(&mut line)?;
        let mut words = line.split_whitespace();
        let (method, target) = (
            words.next().unwrap_or("").to_string(),
            words.next().unwrap_or("").to_string(),
        );
        let mut range = None;
        loop {
            let mut h = String::new();
            if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.eq_ignore_ascii_case("range") {
                    range = Some(v.trim().to_string());
                }
            }
        }
        drop(r);
        let refuse = |c: &mut TcpStream, code: &str| {
            write!(
                c,
                "HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
        };
        let body = match method.as_str() {
            "GET" => true,
            "HEAD" => false,
            _ => return refuse(&mut c, "405 Method Not Allowed"),
        };
        let parts: Vec<&str> = target.split('?').next().unwrap_or("").split('/').collect();
        let path = (parts.len() >= 3 && parts[1] == self.key)
            .then(|| self.files.lock().unwrap().by_id.get(parts[2]).cloned())
            .flatten()
            .filter(|p| p.is_file());
        let Some(path) = path else {
            return refuse(&mut c, "404 Not Found");
        };
        let e = meta::ext(&path);
        match content_type(&e) {
            Some(t) => send_file(&mut c, &path, t, range.as_deref(), body),
            None if meta::is_video(&path) => send_file(
                &mut c,
                &path,
                "application/octet-stream",
                range.as_deref(),
                body,
            ),
            None => {
                let Some(data) = self.converted(&path) else {
                    return refuse(&mut c, "415 Unsupported Media Type");
                };
                write!(c, "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
                           Connection: close\r\n\r\n", data.len())?;
                if body {
                    c.write_all(&data)?;
                }
                Ok(())
            }
        }
    }

    fn converted(&self, path: &Path) -> Option<Arc<Vec<u8>>> {
        if let Some((_, d)) = self
            .files
            .lock()
            .unwrap()
            .converted
            .iter()
            .find(|(p, _)| p == path)
        {
            return Some(d.clone());
        }
        let img = decode::photo(
            path,
            Some(CONVERT_SIDE),
            meta::read(path).ok()?.orientation,
            true,
        )?;
        let data = Arc::new(decode::jpeg(&img.thumbnail(CONVERT_SIDE), 90)?);
        let mut f = self.files.lock().unwrap();
        if f.converted.len() > 8 {
            f.converted.pop_front();
        }
        f.converted.push_back((path.into(), data.clone()));
        Some(data)
    }
}

/// The bytes a "Range: bytes=..." header asks for, first and last. Err when there are none to give.
fn wanted_range(h: &str, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = h.strip_prefix("bytes=") else {
        return Ok(None);
    };
    let (a, b) = spec
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .split_once('-')
        .ok_or(())?;
    let n = |s: &str| s.trim().parse::<u64>().map_err(|_| ());
    let last = size.checked_sub(1).ok_or(())?;
    let (start, end) = if a.is_empty() {
        (size.saturating_sub(n(b)?), last)
    } else {
        (n(a)?, if b.is_empty() { last } else { n(b)?.min(last) })
    };
    if start > end {
        return Err(());
    }
    Ok(Some((start, end)))
}

fn send_file(
    c: &mut TcpStream,
    path: &Path,
    kind: &str,
    range: Option<&str>,
    body: bool,
) -> std::io::Result<()> {
    let mut f = std::fs::File::open(path)?;
    let size = f.metadata()?.len();
    let common = format!("Content-Type: {kind}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\n");
    let (start, len) = match range.map_or(Ok(None), |r| wanted_range(r, size)) {
        Err(()) => {
            return write!(c, "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\n\
                              Connection: close\r\n\r\n")
        }
        Ok(None) => {
            write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n{common}\r\n")?;
            (0, size)
        }
        Ok(Some((a, b))) => {
            write!(c, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{b}/{size}\r\nContent-Length: {}\r\n{common}\r\n", b - a + 1)?;
            (a, b - a + 1)
        }
    };
    if body {
        f.seek(SeekFrom::Start(start))?;
        std::io::copy(&mut f.take(len), c)?;
    }
    Ok(())
}
