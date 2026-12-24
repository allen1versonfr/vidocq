//! What a file says about itself: size, dates, camera, resolution and length.

use crate::decode;
use chrono::{Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const IMAGE_EXTS: [&str; 15] = [
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "heic", "heif", "tif", "tiff", "raw", "cr2", "nef",
    "arw", "dng",
];
pub const VIDEO_EXTS: [&str; 10] = [
    "mp4", "mov", "avi", "mkv", "wmv", "m4v", "3gp", "webm", "mts", "m2ts",
];
const MP4_LIKE: [&str; 4] = ["mp4", "mov", "m4v", "3gp"];

/// The same fields, names and meaning as the Python version's, so its saved entries (cache.rs) can be reused.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    pub size: u64,
    pub mtime: f64,
    /// "image", "video" or "other".
    pub kind: String,
    /// When it was shot, from EXIF or the MP4 header.
    pub taken: Option<f64>,
    pub camera: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration: Option<f64>,
    #[serde(default = "one")]
    pub orientation: u32,
    /// Pixels inside any black bars or frame, once fingerprinted.
    #[serde(skip)]
    pub picture_pixels: Option<u64>,
    /// A crop: pixels of the original's picture it still shows.
    #[serde(skip)]
    pub shown: Option<u64>,
}

fn one() -> u32 {
    1
}

impl Meta {
    pub fn full_pixels(&self) -> u64 {
        self.width.unwrap_or(0) as u64 * self.height.unwrap_or(0) as u64
    }
    /// How much picture there is: black bars and frames don't count, and a crop counts only the part of the
    /// original it shows, even if it was enlarged afterwards.
    pub fn pixels(&self) -> u64 {
        let own = self
            .picture_pixels
            .filter(|p| *p > 0)
            .unwrap_or_else(|| self.full_pixels());
        self.shown.map_or(own, |s| own.min(s))
    }
    /// Best guess at when this was made: date taken if known, else the file's modified time.
    pub fn content_date(&self) -> f64 {
        self.taken.unwrap_or(self.mtime)
    }
}

pub fn ext(p: &Path) -> String {
    p.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

pub fn is_image(p: &Path) -> bool {
    IMAGE_EXTS.contains(&ext(p).as_str())
}
pub fn is_video(p: &Path) -> bool {
    VIDEO_EXTS.contains(&ext(p).as_str())
}

pub fn seconds(t: SystemTime) -> f64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    }
}

/// "2019:07:04 15:30:00", as cameras write it, in this PC's time zone.
pub fn exif_date(s: &str) -> Option<f64> {
    let s: String = s
        .trim_matches(|c| c == '\0' || c == ' ')
        .chars()
        .take(19)
        .collect();
    let t = NaiveDateTime::parse_from_str(&s, "%Y:%m:%d %H:%M:%S").ok()?;
    let ts = Local.from_local_datetime(&t).earliest()?.timestamp();
    (ts > 0).then_some(ts as f64)
}

fn image_meta(path: &Path, m: &mut Meta) -> Option<()> {
    let (w, h) = decode::dimensions(path)?;
    (m.width, m.height) = (Some(w), Some(h));
    let mut f = std::io::BufReader::new(File::open(path).ok()?);
    let exif = exif::Reader::new().read_from_container(&mut f).ok()?;
    let text = |tag: exif::Tag| -> Option<String> {
        match &exif.get_field(tag, exif::In::PRIMARY)?.value {
            exif::Value::Ascii(v) => Some(
                String::from_utf8_lossy(v.first()?)
                    .trim_matches(|c| c == '\0' || c == ' ')
                    .into(),
            ),
            _ => None,
        }
    };
    // HEIC pictures are already turned upright by the decoder.
    if !decode::is_heif(path) {
        let o = exif
            .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
            .and_then(|f| f.value.get_uint(0));
        m.orientation = o.filter(|o| *o > 0).unwrap_or(1);
        if (5..=8).contains(&m.orientation) {
            std::mem::swap(&mut m.width, &mut m.height);
        }
    }
    m.taken = [
        exif::Tag::DateTimeOriginal,
        exif::Tag::DateTimeDigitized,
        exif::Tag::DateTime,
    ]
    .into_iter()
    .filter_map(text)
    .find(|s| !s.is_empty())
    .and_then(|s| exif_date(&s));
    let make = text(exif::Tag::Make).unwrap_or_default();
    let model = text(exif::Tag::Model).unwrap_or_default();
    let camera = if model.to_lowercase().starts_with(&make.to_lowercase()) {
        model
    } else {
        format!("{make} {model}")
    };
    let camera = camera.trim().to_string();
    m.camera = (!camera.is_empty()).then_some(camera);
    Some(())
}

/// (type, payload start, payload end) of each MP4 box in [start, end).
fn boxes(f: &mut File, start: u64, end: u64) -> Vec<([u8; 4], u64, u64)> {
    let mut out = vec![];
    let mut pos = start;
    while pos + 8 <= end {
        let mut head = [0u8; 8];
        if f.seek(SeekFrom::Start(pos)).is_err() || f.read_exact(&mut head).is_err() {
            break;
        }
        let mut size = u32::from_be_bytes(head[..4].try_into().unwrap()) as u64;
        let mut hdr = 8;
        if size == 1 {
            let mut big = [0u8; 8];
            if f.read_exact(&mut big).is_err() {
                break;
            }
            size = u64::from_be_bytes(big);
            hdr = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < hdr {
            break;
        }
        let Some(next) = pos.checked_add(size) else {
            break;
        };
        out.push((head[4..].try_into().unwrap(), pos + hdr, next.min(end)));
        pos = next;
    }
    out
}

/// Creation date, duration and size from an MP4/MOV header.
fn video_meta(path: &Path, m: &mut Meta) -> Option<()> {
    if !MP4_LIKE.contains(&ext(path).as_str()) {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let (_, s, e) = boxes(&mut f, 0, m.size)
        .into_iter()
        .find(|b| &b.0 == b"moov")?;
    for (kind, s, e) in boxes(&mut f, s, e) {
        if &kind == b"mvhd" {
            let mut b = [0u8; 32];
            f.seek(SeekFrom::Start(s)).ok()?;
            f.read_exact(&mut b).ok()?;
            let u4 = |i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as u64;
            let u8_ = |i: usize| u64::from_be_bytes(b[i..i + 8].try_into().unwrap());
            let (created, scale, dur) = if b[0] == 1 {
                (u8_(4), u4(20), u8_(24))
            } else {
                (u4(4), u4(12), u4(16))
            };
            if created > 2_082_844_800 {
                m.taken = Some((created - 2_082_844_800) as f64); // counted from 1904; 0 means "not set"
            }
            if scale > 0 {
                m.duration = Some(dur as f64 / scale as f64);
            }
        } else if &kind == b"trak" && m.width.is_none() {
            for (k, s, e) in boxes(&mut f, s, e) {
                if &k == b"tkhd" && e - s >= 84 {
                    let mut b = [0u8; 8];
                    f.seek(SeekFrom::Start(e - 8)).ok()?;
                    f.read_exact(&mut b).ok()?;
                    let w = u32::from_be_bytes(b[..4].try_into().unwrap()) >> 16;
                    let h = u32::from_be_bytes(b[4..].try_into().unwrap()) >> 16;
                    if w > 0 && h > 0 {
                        (m.width, m.height) = (Some(w), Some(h));
                    }
                }
            }
        }
    }
    Some(())
}

pub fn read(path: &Path) -> std::io::Result<Meta> {
    let _work = crate::activity::working("Reading size and dates", path);
    let st = std::fs::metadata(path)?;
    let kind = if is_image(path) {
        "image"
    } else if is_video(path) {
        "video"
    } else {
        "other"
    };
    let mut m = Meta {
        size: st.len(),
        mtime: seconds(st.modified()?),
        kind: kind.into(),
        taken: None,
        camera: None,
        width: None,
        height: None,
        duration: None,
        orientation: 1,
        picture_pixels: None,
        shown: None,
    };
    // An unreadable or unusual header is fine: size and dates from the file system are still there.
    match kind {
        "image" => image_meta(path, &mut m),
        "video" => video_meta(path, &mut m),
        _ => None,
    };
    Ok(m)
}
