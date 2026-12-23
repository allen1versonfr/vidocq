//! Keeping the best dates on a merge, so none is lost with the copies that go.

use crate::decode;
use crate::meta::{self, ext, Meta};
use crate::scan::TMP_MARK;
use chrono::{DateTime, Local, TimeZone};
use std::fs::{File, FileTimes};
use std::io;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

/// What a merge carries over to the kept copy.
#[derive(Default, Debug, PartialEq)]
pub struct Plan {
    /// The new modified time: the earliest of all the copies'.
    pub mtime: Option<f64>,
    /// A date taken to add, and the copy it comes from, when the kept one has none.
    pub taken: Option<(f64, usize)>,
}

pub fn plan(keep: usize, others: &[usize], meta: &[Meta]) -> Plan {
    let mut p = Plan::default();
    if meta[keep].taken.is_none() {
        p.taken = others
            .iter()
            .filter_map(|o| Some((meta[*o].taken?, *o)))
            .min_by(|a, b| a.0.total_cmp(&b.0));
    }
    let times = others
        .iter()
        .map(|o| meta[*o].mtime)
        .chain(p.taken.map(|t| t.0));
    let earliest = times.fold(meta[keep].mtime, f64::min);
    p.mtime = (earliest < meta[keep].mtime - 1.0).then_some(earliest);
    p
}

fn local(ts: f64) -> DateTime<Local> {
    Local
        .timestamp_opt(ts.floor() as i64, 0)
        .earliest()
        .unwrap_or_default()
}

pub fn when(ts: f64) -> String {
    local(ts).format("%Y-%m-%d %H:%M").to_string()
}

/// A minimal EXIF block holding one date, as DateTime, DateTimeOriginal and DateTimeDigitized.
fn exif_block(stamp: &str) -> Vec<u8> {
    let mut b = b"Exif\0\0II*\0\x08\0\0\0".to_vec();
    let entry = |b: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32| {
        b.extend(tag.to_le_bytes());
        b.extend(kind.to_le_bytes());
        b.extend(count.to_le_bytes());
        b.extend(value.to_le_bytes());
    };
    // Offsets count from "II": two entries end at 38, the date takes 20, then the Exif part and its two dates.
    let (ifd, sub) = (38, 58);
    let dates = sub + 2 + 2 * 12 + 4;
    b.extend(2u16.to_le_bytes());
    entry(&mut b, 0x0132, 2, 20, ifd);
    entry(&mut b, 0x8769, 4, 1, sub);
    b.extend([0; 4]);
    let text = |b: &mut Vec<u8>| {
        b.extend(stamp.as_bytes());
        b.push(0);
    };
    text(&mut b);
    b.extend(2u16.to_le_bytes());
    entry(&mut b, 0x9003, 2, 20, dates);
    entry(&mut b, 0x9004, 2, 20, dates + 20);
    b.extend([0; 4]);
    text(&mut b);
    text(&mut b);
    b
}

/// Write a date taken into a JPEG that has no EXIF block at all (typical of copies sent through chat apps), without
/// re-encoding it: a small segment is inserted and the picture data is left byte for byte as it was. Checked on a
/// temporary copy before that replaces the file. False if not possible; the file is then unchanged.
pub fn add_date_taken(path: &Path, ts: f64) -> bool {
    if !["jpg", "jpeg"].contains(&ext(path).as_str()) {
        return false;
    }
    let Ok(data) = std::fs::read(path) else {
        return false;
    };
    if !data.starts_with(&[0xff, 0xd8]) {
        return false;
    }
    let (mut pos, mut at) = (2, 2);
    while pos + 4 <= data.len() && data[pos] == 0xff {
        let marker = data[pos + 1];
        if marker == 0xda {
            break; // start of the picture data: no more header segments
        }
        if marker == 1 || (0xd0..=0xd7).contains(&marker) {
            pos += 2;
            continue;
        }
        let len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if marker == 0xe1 && data[pos + 4..].starts_with(b"Exif\0\0") {
            return false; // has EXIF already: leave it alone rather than rewrite camera data
        }
        if marker == 0xe0 {
            at = pos + 2 + len; // after the JFIF header, where EXIF belongs
        }
        pos += 2 + len;
    }
    if at > data.len() {
        return false;
    }
    let block = exif_block(&local(ts).format("%Y:%m:%d %H:%M:%S").to_string());
    let mut new = data[..at].to_vec();
    new.extend([0xff, 0xe1]);
    new.extend((block.len() as u16 + 2).to_be_bytes());
    new.extend(&block);
    new.extend(&data[at..]);
    let name = |p: Option<&std::ffi::OsStr>| p.unwrap_or_default().to_string_lossy().into_owned();
    let tmp = path.with_file_name(format!(
        "{}{TMP_MARK}.{}",
        name(path.file_stem()),
        name(path.extension())
    ));
    let ok = std::fs::write(&tmp, &new).is_ok()
        && decode::photo(&tmp, None, 1, true).is_some()
        && decode::photo(&tmp, None, 1, true) == decode::photo(path, None, 1, true)
        && meta::read(&tmp)
            .ok()
            .and_then(|m| m.taken)
            .is_some_and(|t| (t - ts.floor()).abs() <= 1.0)
        && std::fs::rename(&tmp, path).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
    }
    ok
}

/// Carry out the plan on the kept file. Returns whether the date taken was written into it.
pub fn apply(path: &Path, plan: &Plan, m: &mut Meta) -> io::Result<bool> {
    let written = plan.taken.is_some_and(|(t, _)| add_date_taken(path, t));
    if written {
        m.taken = plan.taken.map(|t| t.0);
    }
    if plan.mtime.is_some() || written {
        let t = plan.mtime.unwrap_or(m.mtime);
        let at = if t >= 0.0 {
            UNIX_EPOCH + Duration::from_secs_f64(t)
        } else {
            UNIX_EPOCH - Duration::from_secs_f64(-t)
        };
        File::options()
            .write(true)
            .open(path)?
            .set_times(FileTimes::new().set_modified(at))?;
        m.mtime = t;
        m.size = std::fs::metadata(path)?.len();
    }
    Ok(written)
}
