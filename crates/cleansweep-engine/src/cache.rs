//! Remembers each file's metadata, hashes and fingerprints between scans, so a repeat scan only reads new or changed
//! files. The table is the Python version's: metadata and checksums saved by either are used by both. Fingerprints
//! have their own names here ("rs-..."). An entry only counts while the file's path, size and modified time are
//! unchanged. When how a value is computed changes, bump the number in its name.

use crate::cv::Points;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Instant, UNIX_EPOCH};

struct Inner {
    db: Connection,
    pending: usize,
    saved: Instant,
    stats: HashMap<PathBuf, Option<(i64, i64)>>,
}

pub struct Cache {
    inner: Mutex<Inner>,
    pub hits: AtomicUsize,
    pub misses: AtomicUsize,
}

const TABLE: &str = "CREATE TABLE IF NOT EXISTS entries (path TEXT, kind TEXT, size INTEGER, mtime INTEGER, value BLOB, \
                     PRIMARY KEY (path, kind))";

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.execute(TABLE, [])?;
    db.execute_batch("BEGIN")?;
    Ok(db)
}

impl Cache {
    pub fn open(path: &Path) -> Option<Cache> {
        std::fs::create_dir_all(path.parent()?).ok()?;
        let db = match open(path) {
            Ok(db) => db,
            // Not a database any more: start again. Anything else (say, in use) means no cache this time.
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
                ) =>
            {
                std::fs::remove_file(path).ok()?;
                open(path).ok()?
            }
            Err(_) => return None,
        };
        let inner = Inner {
            db,
            pending: 0,
            saved: Instant::now(),
            stats: HashMap::new(),
        };
        Some(Cache {
            inner: Mutex::new(inner),
            hits: 0.into(),
            misses: 0.into(),
        })
    }

    fn key(inner: &mut Inner, p: &Path) -> Option<(i64, i64)> {
        if let Some(s) = inner.stats.get(p) {
            return *s;
        }
        let s = std::fs::metadata(p).ok().and_then(|m| {
            let t = m.modified().ok()?;
            let ns = match t.duration_since(UNIX_EPOCH) {
                Ok(d) => d.as_nanos() as i64,
                Err(e) => -(e.duration().as_nanos() as i64),
            };
            Some((m.len() as i64, ns))
        });
        inner.stats.insert(p.into(), s);
        s
    }

    pub fn get(&self, p: &Path, kind: &str) -> Option<Vec<u8>> {
        let mut i = self.inner.lock().unwrap();
        let (size, mtime) = Self::key(&mut i, p)?;
        let got =
            i.db.prepare_cached(
                "SELECT value FROM entries WHERE path=? AND kind=? AND size=? AND mtime=?",
            )
            .and_then(|mut s| {
                s.query_row(params![p.to_string_lossy(), kind, size, mtime], |r| {
                    r.get(0)
                })
                .optional()
            })
            .ok()
            .flatten();
        (if got.is_some() {
            &self.hits
        } else {
            &self.misses
        })
        .fetch_add(1, Relaxed);
        got
    }

    pub fn put(&self, p: &Path, kind: &str, value: &[u8]) {
        // Removed meanwhile: what could still be read of it says nothing about the file.
        if !p.exists() {
            return;
        }
        let mut i = self.inner.lock().unwrap();
        let Some((size, mtime)) = Self::key(&mut i, p) else {
            return;
        };
        let ok =
            i.db.prepare_cached("INSERT OR REPLACE INTO entries VALUES (?, ?, ?, ?, ?)")
                .and_then(|mut s| s.execute(params![p.to_string_lossy(), kind, size, mtime, value]))
                .is_ok();
        i.pending += ok as usize;
        // Big files take long, so a scan that is cut off must not lose many of them.
        if i.pending >= 200 || i.saved.elapsed().as_secs() >= 5 {
            i.pending = 0;
            i.saved = Instant::now();
            let _ = i.db.execute_batch("COMMIT; BEGIN");
        }
    }

    pub fn get_json<T: DeserializeOwned>(&self, p: &Path, kind: &str) -> Option<T> {
        serde_json::from_slice(&self.get(p, kind)?).ok()
    }
    pub fn put_json<T: Serialize>(&self, p: &Path, kind: &str, v: &T) {
        if let Ok(b) = serde_json::to_vec(v) {
            self.put(p, kind, &b);
        }
    }

    pub fn get_points(&self, p: &Path, kind: &str) -> Option<Vec<Points>> {
        read_points(&mut &self.get(p, kind)?[..])
    }
    pub fn put_points(&self, p: &Path, kind: &str, v: &[Points]) {
        let mut b = vec![];
        write_points(&mut b, v);
        self.put(p, kind, &b);
    }

    /// Drop entries for files under `root` that this scan didn't find.
    pub fn forget_missing(&self, root: &Path, seen: &HashSet<String>) {
        let i = self.inner.lock().unwrap();
        let prefix = format!("{}\\", root.to_string_lossy().trim_end_matches(['\\', '/']));
        let _ = (|| -> rusqlite::Result<()> {
            let mut s =
                i.db.prepare("SELECT DISTINCT path FROM entries WHERE substr(path, 1, ?) = ?")?;
            let all: Vec<String> = s
                .query_map(params![prefix.chars().count() as i64, prefix], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for p in all.iter().filter(|p| !seen.contains(*p)) {
                i.db.execute("DELETE FROM entries WHERE path=?", [p])?;
            }
            Ok(())
        })();
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        if let Ok(i) = self.inner.get_mut() {
            let _ = i.db.execute_batch("COMMIT");
        }
    }
}

pub fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, rest) = b.split_at_checked(n)?;
    *b = rest;
    Some(a)
}
pub fn take_u32(b: &mut &[u8]) -> Option<usize> {
    Some(u32::from_le_bytes(take(b, 4)?.try_into().ok()?) as usize)
}
pub fn take_f32(b: &mut &[u8]) -> Option<f32> {
    Some(f32::from_le_bytes(take(b, 4)?.try_into().ok()?))
}

pub fn write_points(b: &mut Vec<u8>, v: &[Points]) {
    let mut n = |x: usize| b.extend((x as u32).to_le_bytes());
    n(v.len());
    for p in v {
        for x in [p.size.0, p.size.1, p.pts.len()] {
            b.extend((x as u32).to_le_bytes());
        }
        p.pts
            .iter()
            .flatten()
            .for_each(|f| b.extend(f.to_le_bytes()));
        p.des.iter().for_each(|d| b.extend(d));
    }
}

pub fn read_points(b: &mut &[u8]) -> Option<Vec<Points>> {
    (0..take_u32(b)?)
        .map(|_| {
            let size = (take_u32(b)?, take_u32(b)?);
            let n = take_u32(b)?;
            let pts = (0..n)
                .map(|_| Some([take_f32(b)?, take_f32(b)?]))
                .collect::<Option<_>>()?;
            let des = (0..n)
                .map(|_| take(b, 32)?.try_into().ok())
                .collect::<Option<_>>()?;
            Some(Points { pts, des, size })
        })
        .collect()
}
