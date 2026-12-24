//! What the engine is busy with right now, and notes about it for the program's log.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

type Sink = Box<dyn Fn(&str) + Send + Sync>;

static SINK: OnceLock<Sink> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);
static BUSY: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// Work on a file that took longer than this is worth a note.
const LONG: Duration = Duration::from_secs(10);

struct Entry {
    id: u64,
    what: &'static str,
    name: String,
    size: u64,
    read: Arc<AtomicU64>,
    since: Instant,
}

/// Work on one file that isn't done yet.
pub struct Now {
    pub id: u64,
    pub what: &'static str,
    pub name: String,
    pub size: u64,
    /// Bytes read so far, or 0 when that isn't known.
    pub read: u64,
    pub time: Duration,
}

/// Where notes go. Only the first call counts.
pub fn on_note(sink: impl Fn(&str) + Send + Sync + 'static) {
    let _ = SINK.set(Box::new(sink));
}

pub fn note(line: &str) {
    if let Some(sink) = SINK.get() {
        sink(line);
    }
}

fn busy() -> MutexGuard<'static, Vec<Entry>> {
    BUSY.lock().unwrap_or_else(|broken| broken.into_inner())
}

/// Counts as work on this file until it is dropped.
pub struct Working {
    id: u64,
    read: Arc<AtomicU64>,
}

pub fn working(what: &'static str, path: &Path) -> Working {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let read = Arc::new(AtomicU64::new(0));
    let entry = Entry {
        id,
        what,
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        size: std::fs::metadata(path).map_or(0, |m| m.len()),
        read: read.clone(),
        since: Instant::now(),
    };
    busy().push(entry);
    Working { id, read }
}

impl Working {
    pub fn read(&self, bytes: u64) {
        self.read.store(bytes, Ordering::Relaxed);
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        let mut all = busy();
        let Some(at) = all.iter().position(|e| e.id == self.id) else {
            return;
        };
        let e = all.swap_remove(at);
        drop(all);
        let time = e.since.elapsed();
        if time > LONG {
            note(&format!(
                "Slow file: {} took {} s: {} ({})",
                e.what,
                time.as_secs(),
                e.name,
                size(e.size)
            ));
        }
    }
}

/// Everything under way, the longest first.
pub fn now() -> Vec<Now> {
    let mut all: Vec<Now> = busy()
        .iter()
        .map(|e| Now {
            id: e.id,
            what: e.what,
            name: e.name.clone(),
            size: e.size,
            read: e.read.load(Ordering::Relaxed),
            time: e.since.elapsed(),
        })
        .collect();
    all.sort_by_key(|n| std::cmp::Reverse(n.time));
    all
}

pub fn size(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.1} MB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_is_listed_until_it_is_done() {
        let dir = std::env::temp_dir().join("vidocq-activity-fixture.bin");
        std::fs::write(&dir, [0; 3000]).unwrap();
        let mine = |n: &Now| n.name == "vidocq-activity-fixture.bin";
        let work = working("Testing", &dir);
        work.read(1000);
        let seen = now().into_iter().find(mine).unwrap();
        assert_eq!((seen.what, seen.size, seen.read), ("Testing", 3000, 1000));
        drop(work);
        assert!(!now().iter().any(mine));
        std::fs::remove_file(dir).unwrap();
        assert_eq!(size(5 * 1024 * 1024 * 1024), "5.0 GB");
        assert_eq!(size(1024 * 1024 / 2), "0.5 MB");
    }
}
